import React, { useContext, useLayoutEffect } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react';
import '@testing-library/jest-dom';
import {
  MessagePrimitive,
  ThreadPrimitive,
  useAui,
  useAuiState,
} from '@assistant-ui/react';
import { useAgUiDisplayExtras } from '@assistant-ui/react-ag-ui';
import { ChatProvider } from '../ChatProvider';
import { CompactionMetadataContext } from '../CompactionMetadataContext';
import type { CompactionMetadata } from '../compactionMetadata';
import { PendingContext } from '../PendingContext';
import { UsageContext } from '../UsageContext';
import { useHistoryReasoningSupport } from '../historyReasoningSupport';
import { useThreadToolFold } from '../ToolFoldContext';
import { getMessageRuntimeNoteLabel, type HarnxDisplaySidecar } from '../runtimeNoteDisplay';
import { SendErrorIndicator } from '../App';
import { MessageTextPart } from '../components/MessageTextPart';
import { AgUiThreadController } from '../../node_modules/@assistant-ui/react-ag-ui/dist/runtime/AgUiThreadController.js';
import { RunAggregator } from '../../node_modules/@assistant-ui/react-ag-ui/dist/runtime/adapter/run-aggregator.js';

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
  body: Record<string, unknown>;
  headers: Record<string, string>;
  signal: AbortSignal | undefined;
  send: (event: Record<string, unknown>) => void;
  close: () => void;
  error: (err: unknown) => void;
};

function makeCompaction(
  seq: number,
  messageId = 'a1',
  summary = `Summary ${seq}`,
): CompactionMetadata {
  return {
    compaction_seq: seq,
    message_id: messageId,
    summary,
    from_seq: 0,
    to_seq: seq + 1,
    kept_count: 1,
  };
}

function createSseMockFetch(
  handler: (callIndex: number, req: SseController) => void | Promise<void>,
) {
  const encoder = new TextEncoder();
  const requests: Array<{
    url: string;
    body: Record<string, unknown>;
    rawBody: string;
    headers: Record<string, string>;
    signal: AbortSignal | undefined;
  }> = [];

  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
    const rawBody = typeof init?.body === 'string' ? init.body : '';
    const body = rawBody ? (JSON.parse(rawBody) as Record<string, unknown>) : {};
    const headersObj: Record<string, string> = {};
    if (init?.headers) {
      if (init.headers instanceof Headers) {
        init.headers.forEach((v, k) => {
          headersObj[k.toLowerCase()] = v;
        });
      } else if (Array.isArray(init.headers)) {
        for (const [k, v] of init.headers) {
          headersObj[k.toLowerCase()] = v;
        }
      } else {
        for (const [k, v] of Object.entries(init.headers)) {
          headersObj[k.toLowerCase()] = String(v);
        }
      }
    }

    const idx = requests.length;
    requests.push({ url, body, rawBody, headers: headersObj, signal: init?.signal ?? undefined });

    let streamController!: ReadableStreamDefaultController<Uint8Array>;
    let closed = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        streamController = controller;
        if (init?.signal) {
          if (init.signal.aborted) {
            closed = true;
            try {
              controller.error(init.signal.reason ?? new DOMException('Aborted', 'AbortError'));
            } catch {
              // ignore
            }
          } else {
            init.signal.addEventListener(
              'abort',
              () => {
                if (closed) return;
                closed = true;
                try {
                  controller.error(init.signal?.reason ?? new DOMException('Aborted', 'AbortError'));
                } catch {
                  // ignore
                }
              },
              { once: true },
            );
          }
        }
      },
    });

    const sseCtrl: SseController = {
      body,
      headers: headersObj,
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
      error: (err) => {
        if (closed) return;
        closed = true;
        try {
          streamController.error(err);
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

type ProbeState = {
  aui: ReturnType<typeof useAui>;
  messages: readonly any[];
  isRunning: boolean;
  displayExtras: HarnxDisplaySidecar | undefined;
  compactionMetadata: CompactionMetadata | null | undefined;
  hasHistoryReasoning: boolean;
  coalesceKeys: unknown;
  errorText: string | null;
  foldKeys: ReadonlyMap<string, string>;
  foldResultIds: ReadonlySet<string>;
};

const RenderedMessage = () => (
  <MessagePrimitive.Root data-testid="rendered-message">
    <MessagePrimitive.Parts
      components={{
        Text: MessageTextPart,
        Reasoning: ({ text }: { text: string }) => <div data-testid="reasoning-part">{text}</div>,
      }}
    />
  </MessagePrimitive.Root>
);

function HarnessProbe({
  probeRef,
  renderMessages = false,
}: {
  probeRef: React.MutableRefObject<ProbeState | null>;
  renderMessages?: boolean;
}) {
  const aui = useAui();
  const messages = useAuiState((s) => s.thread.messages);
  const isRunning = useAuiState((s) => s.thread.isRunning);
  const displayExtras = useAgUiDisplayExtras<HarnxDisplaySidecar>();
  const compactionCtx = useContext(CompactionMetadataContext);
  const hasHistoryReasoning = useHistoryReasoningSupport();
  const usageCtx = useContext(UsageContext);
  const pendingCtx = useContext(PendingContext);
  const fold = useThreadToolFold(messages as any);

  const effectiveCompaction =
    displayExtras !== undefined
      ? displayExtras.compactionMetadata
      : compactionCtx && 'metadata' in compactionCtx
        ? compactionCtx.metadata
        : compactionCtx;
  const effectiveReasoningSupport =
    displayExtras !== undefined ? displayExtras.hasHistoryReasoning : hasHistoryReasoning;
  const effectiveHistoryCoalesce =
    displayExtras !== undefined
      ? displayExtras.historyCoalesceKeys
      : usageCtx.coalesceKeys?.history ?? new Map<string, string>();
  const effectiveHistoryResultIds =
    displayExtras !== undefined
      ? displayExtras.historyCoalesceResultIds
      : usageCtx.coalesceKeys?.historyResultIds ?? new Set<string>();

  useLayoutEffect(() => {
    probeRef.current = {
      aui,
      messages,
      isRunning,
      displayExtras,
      compactionMetadata: effectiveCompaction,
      hasHistoryReasoning: effectiveReasoningSupport,
      coalesceKeys: usageCtx.coalesceKeys,
      errorText: pendingCtx?.errorText ?? null,
      foldKeys: effectiveHistoryCoalesce,
      foldResultIds: effectiveHistoryResultIds,
    };
  });

  return (
    <div>
      <div data-testid="message-count">{messages.length}</div>
      <div data-testid="compaction-seq">
        {effectiveCompaction ? String(effectiveCompaction.compaction_seq) : 'none'}
      </div>
      <div data-testid="reasoning-support">{String(effectiveReasoningSupport)}</div>
      <div data-testid="coalesce-size">{effectiveHistoryCoalesce.size}</div>
      <div data-testid="coalesce-results">{Array.from(effectiveHistoryResultIds).sort().join(',')}</div>
      <div data-testid="fold-groups">{fold.groupsByLatest.size}</div>
      <div data-testid="messages-json">
        {messages
          .map((m) => {
            const label = getMessageRuntimeNoteLabel(m) ?? '';
            const reasoningCount = Array.isArray(m.content)
              ? m.content.filter((p: any) => p.type === 'reasoning').length
              : 0;
            const textParts = Array.isArray(m.content)
              ? m.content.filter((p: any) => p.type === 'text').map((p: any) => p.text).join('')
              : '';
            return `${m.id}:${m.role}:note=${label}:r=${reasoningCount}:t=${textParts}`;
          })
          .join('|')}
      </div>
      {renderMessages ? (
        <ThreadPrimitive.Root>
          <ThreadPrimitive.Messages
            components={{
              UserMessage: RenderedMessage,
              AssistantMessage: RenderedMessage,
            }}
          />
        </ThreadPrimitive.Root>
      ) : null}
      <SendErrorIndicator />
    </div>
  );
}

describe('T3: Atomic runtime snapshot publication & bounded recovery', () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;
  let capturedControllers: any[] = [];

  const captureController = () => {
    const origUpdateOptions = AgUiThreadController.prototype.updateOptions;
    vi.spyOn(AgUiThreadController.prototype, 'updateOptions').mockImplementation(function (
      this: any,
      opts: any,
    ) {
      if (!capturedControllers.includes(this)) {
        capturedControllers.push(this);
      }
      return origUpdateOptions.call(this, opts);
    });
  };

  const getMountedController = (index = -1) =>
    capturedControllers.at(index);

  beforeEach(() => {
    capturedControllers = [];
    ControllableMockEventSource.instances = [];
    (globalThis as any).EventSource = ControllableMockEventSource;
    captureController();
  });

  afterEach(() => {
    vi.useRealTimers();
    cleanup();
    globalThis.fetch = originalFetch;
    (globalThis as any).EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('holds snapshot publication until the final companion arrives (>50ms), publishes atomically, and never leaks __harnx_display on subsequent POSTs', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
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
            { id: 'u1', role: 'user', content: 'hi' },
            {
              id: 'a1',
              role: 'assistant',
              content: '',
              toolCalls: [{ id: 'tc1', type: 'function', function: { name: 'read', arguments: '{}' } }],
            },
            { id: 't1', role: 'tool', toolCallId: 'tc1', content: 'ok' },
            { id: 'rn1', role: 'user', content: '[Runtime note] context 80%' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(11, 'a1', 'Summary 11') },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_reasoning',
          value: { a1: ['hydrated thought'] },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_tool_coalesce',
          value: { tc1: 'group-alpha' },
        });
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(requests.length).toBe(1));
    expect(requests[0].headers['x-harnx-snapshot-features']).toBe(
      'history-reasoning, tool-coalesce, runtime-notes',
    );

    // Wait > 50ms (past legacy fallback window) BEFORE final companion arrives.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 90));
    });

    // Nothing from the snapshot has committed yet! (startRun may hold an empty running placeholder)
    const preCommitJson = screen.getByTestId('messages-json').textContent ?? '';
    expect(preCommitJson).not.toContain('u1:');
    expect(preCommitJson).not.toContain('a1:');
    expect(preCommitJson).not.toContain('rn1:');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');
    expect(screen.getByTestId('reasoning-support').textContent).toBe('false');
    expect(screen.getByTestId('coalesce-size').textContent).toBe('0');

    // RuntimeSessionSubscriber must stay suppressed while transaction is open.
    await act(async () => {
      ControllableMockEventSource.instances[0]?.emit('session-updated');
      await new Promise((r) => setTimeout(r, 300));
    });
    expect(requests.length).toBe(1);

    // Now deliver final companion + RUN_FINISHED.
    await act(async () => {
      controllers[0].send({
        type: 'CUSTOM',
        name: 'history_runtime_notes',
        value: { rn1: 'Runtime note' },
      });
      controllers[0].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
      controllers[0].close();
    });

    await waitFor(() => expect(screen.getByTestId('message-count').textContent).toBe('3'));
    // Note: tool message t1 merges into assistant a1 in assistant-ui ThreadMessage
    expect(screen.getByTestId('compaction-seq').textContent).toBe('11');
    expect(screen.getByTestId('reasoning-support').textContent).toBe('true');
    expect(screen.getByTestId('coalesce-size').textContent).toBe('1');
    expect(screen.getByTestId('coalesce-results').textContent).toBe('tc1');
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Runtime note');
    expect(screen.getByTestId('messages-json').textContent).toContain('a1:assistant:note=:r=1');

    // Now start another run; outbound POST body must NOT leak __harnx_display.
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(2));
    expect(requests[1].rawBody).not.toContain('__harnx_display');

    await act(async () => {
      controllers[1].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
      controllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
      controllers[1].close();
    });
    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
  });

  it('rolls back completely on strict controller import failure BEFORE recovery release, runs complete sterile 1-shot recovery, and preserves prior transcript on recovery exhaustion', async () => {
    const controllers: SseController[] = [];
    let releaseRecovery!: () => void;
    const recoveryGate = new Promise<void>((resolve) => {
      releaseRecovery = resolve;
    });
    const { fetchMock, requests } = createSseMockFetch(async (idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Run 0: valid committed baseline unit
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: {
            companions: ['session_compaction', 'history_reasoning', 'history_tool_coalesce', 'history_runtime_notes'],
          },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'baseline user' },
            { id: 'a1', role: 'assistant', content: 'baseline reply' },
            { id: 'rn1', role: 'user', content: '[Runtime note] baseline' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(5, 'a1', 'base') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
        ctrl.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: { tc_base: 'k_base' } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: { rn1: 'Base note' } });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        // Run 1: explicit unit with an invalid message shape that causes strict importMessagesSnapshot to throw & roll back!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: {
            companions: ['session_compaction', 'history_reasoning', 'history_tool_coalesce', 'history_runtime_notes'],
          },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u2_fail', role: 'user', content: 'should roll back' },
            { id: 'a2_fail', role: 'assistant', content: 'bad reply' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(99, 'a2_fail', 'bad') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
        ctrl.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: { tc_bad: 'k_bad' } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: { u2_fail: 'Bad note' } });
        // Leave stream open until recovery aborts it
      } else if (idx === 2) {
        // Pause sterile 1-shot recovery POST before sending events so test verifies pre-recovery rollback!
        await recoveryGate;
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: null }, // Unexpected CUSTOM instead of MESSAGES_SNAPSHOT!
        });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('message-count').textContent).toBe('3'));
    expect(screen.getByTestId('compaction-seq').textContent).toBe('5');
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Base note');

    // Inject a strict controller import failure AFTER applyExternalMessages mutates session,
    // proving full rollback of session, displayExtras, and agent.messages.
    const origApply = AgUiThreadController.prototype.applyExternalMessages;
    vi.spyOn(AgUiThreadController.prototype, 'applyExternalMessages').mockImplementationOnce(function (
      this: unknown,
      msgs: Parameters<typeof origApply>[0],
    ) {
      origApply.call(this, msgs);
      throw new Error('Injected controller import failure');
    });

    // Trigger Run 1 (strict rollback -> pauses on sterile recovery POST)
    await act(async () => {
      void Promise.resolve(probeRef.current!.aui.thread().startRun({ parentId: null })).catch(() => {});
    });

    // Wait for recovery POST (requests[2]) while recovery stream is still paused!
    await waitFor(() => expect(requests.length).toBe(3));

    // Complete sterile recovery POST body assertions BEFORE releasing recovery!
    expect(requests[2].body.messages).toEqual([]);
    expect(requests[2].body.state).toEqual({});
    expect(requests[2].body.tools).toEqual([]);
    expect(requests[2].body.context).toEqual([]);
    expect(requests[2].body.forwardedProps).toEqual({});
    expect('resume' in requests[2].body).toBe(false);

    // Verify private session, private displayExtras, public getSnapshot(), and SDK agent.messages
    // ALL rolled back BEFORE recovery release!
    const mountedController = getMountedController();
    expect(mountedController).toBeDefined();
    const nonOptimisticSessionIds = mountedController.session
      .export()
      .messages.filter((item: { message: { metadata?: { isOptimistic?: boolean } } }) => !item.message.metadata?.isOptimistic)
      .map((item: { message: { id: string } }) => item.message.id);
    expect(nonOptimisticSessionIds).toEqual(['u1', 'a1', 'rn1']);
    const allSessionIds = mountedController.session
      .export()
      .messages.map((item: { message: { id: string } }) => item.message.id);
    expect(allSessionIds).not.toContain('u2_fail');
    expect(allSessionIds).not.toContain('a2_fail');
    expect(mountedController.displayExtras).toMatchObject({
      compactionMetadata: expect.objectContaining({ compaction_seq: 5 }),
      hasHistoryReasoning: true,
      runtimeNotes: { rn1: 'Base note' },
    });
    expect(mountedController.displayExtras.historyCoalesceKeys.get('tc_base')).toBe('k_base');
    expect(mountedController.displayExtras.historyCoalesceKeys.has('tc_bad')).toBe(false);
    const preRecoverySnap = mountedController.getSnapshot();
    const preRecoveryNonOptimisticIds = preRecoverySnap.messageRepository.messages
      .filter((item: { message: { metadata?: { isOptimistic?: boolean } } }) => !item.message.metadata?.isOptimistic)
      .map((item: { message: { id: string } }) => item.message.id);
    expect(preRecoveryNonOptimisticIds).toEqual(['u1', 'a1', 'rn1']);
    expect(preRecoverySnap.displayExtras).toMatchObject({
      compactionMetadata: expect.objectContaining({ compaction_seq: 5 }),
      runtimeNotes: { rn1: 'Base note' },
    });
    const sdkMessages = ((mountedController as any).agent?.messages ?? []) as Array<{ id: string }>;
    expect(sdkMessages.map((m) => m.id)).toEqual(['u1', 'a1', 'rn1']);
    expect(JSON.stringify(sdkMessages)).not.toContain('__harnx_display');

    // Now release recovery -> fails -> recovery exhaustion
    await act(async () => {
      releaseRecovery();
    });

    // Wait for recovery exhaustion error in UI
    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    // Must send at most 1 sterile recovery POST (idx 0 initial, idx 1 failed primary, idx 2 1-shot recovery; NEVER a 4th POST!)
    expect(requests.length).toBe(3);

    // Baseline tuple MUST remain completely rolled back & intact (zero u2_fail/a2_fail)!
    const rolledBackJson = screen.getByTestId('messages-json').textContent ?? '';
    expect(rolledBackJson).not.toContain('u2_fail');
    expect(rolledBackJson).not.toContain('a2_fail');
    expect(rolledBackJson).toContain('u1:user');
    expect(rolledBackJson).toContain('a1:assistant');
    expect(rolledBackJson).toContain('rn1:user:note=Base note');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('5');
    expect(screen.getByTestId('reasoning-support').textContent).toBe('true');
    expect(screen.getByTestId('coalesce-size').textContent).toBe('1');

    // RuntimeSessionSubscriber must stay suppressed after recovery exhaustion
    await act(async () => {
      ControllableMockEventSource.instances[0]?.emit('session-updated');
      await new Promise((r) => setTimeout(r, 300));
    });
    expect(requests.length).toBe(3);

    // Next manual POST still carries the intact baseline transcript and zero __harnx_display!
    await act(async () => {
      void Promise.resolve(probeRef.current!.aui.thread().startRun({ parentId: null })).catch(() => {});
    });
    await waitFor(() => expect(requests.length).toBe(4));
    const sentIds = (requests[3].body.messages as Array<{ id: string }>).map((m) => m.id);
    expect(sentIds.slice(0, 3)).toEqual(['u1', 'a1', 'rn1']);
    expect(sentIds).not.toContain('u2_fail');
    expect(sentIds).not.toContain('a2_fail');
    expect(requests[3].rawBody).not.toContain('__harnx_display');

    await act(async () => {
      controllers[3].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r3' });
      controllers[3].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r3' });
      controllers[3].close();
    });
    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
  });

  it('authoritative history_reasoning: {} clears historical reasoning while preserving live reasoning and never resurrecting it', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_reasoning', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'q1' },
            { id: 'a1', role: 'assistant', content: '<think>\nsecret\n</think>\n\nanswer 1' },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_reasoning',
          value: { a1: ['stale historical thought'] },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} renderMessages />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('a1:assistant:note=:r=1'));
    // <think> must render literally verbatim (no legacy segmentation) when history_reasoning is supported
    expect(within(screen.getAllByTestId('rendered-message')[1]).getByText(/<think>/)).toBeInTheDocument();
    expect(screen.getByTestId('reasoning-part').textContent).toBe('stale historical thought');

    // Start run 1: emit live reasoning, then authoritative empty history_reasoning: {} unit
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(2));

    await act(async () => {
      controllers[1].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
      controllers[1].send({ type: 'REASONING_START', messageId: 'live_msg' });
      controllers[1].send({ type: 'REASONING_MESSAGE_START', messageId: 'live_msg', role: 'reasoning' });
      controllers[1].send({ type: 'REASONING_MESSAGE_CONTENT', messageId: 'live_msg', delta: 'live thinking' });
      controllers[1].send({ type: 'REASONING_MESSAGE_END', messageId: 'live_msg' });
      controllers[1].send({ type: 'REASONING_END', messageId: 'live_msg' });
      controllers[1].send({ type: 'TEXT_MESSAGE_START', messageId: 'live_msg', role: 'assistant' });
      controllers[1].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'live_msg', delta: 'live answer' });
      await new Promise((r) => setTimeout(r, 20));
    });

    await act(async () => {
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_reasoning', 'history_runtime_notes'] },
      });
      controllers[1].send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          { id: 'u1', role: 'user', content: 'q1' },
          { id: 'a1', role: 'assistant', content: '<think>\nsecret\n</think>\n\nanswer 1' },
        ],
      });
      controllers[1].send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      controllers[1].send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
      controllers[1].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      controllers[1].send({ type: 'TEXT_MESSAGE_END', messageId: 'live_msg' });
      controllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
      controllers[1].close();
    });

    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    const summary = screen.getByTestId('messages-json').textContent ?? '';
    // Historical reasoning on a1 cleared (r=0)
    expect(summary).toContain('a1:assistant:note=:r=0');
    // Live reasoning survived (r=1 on live_msg)
    expect(summary).toContain('r=1:t=live answer');
    const reasoningParts = screen.getAllByTestId('reasoning-part').map((el) => el.textContent);
    expect(reasoningParts).toEqual(['live thinking']);
    // Support stays true
    expect(screen.getByTestId('reasoning-support').textContent).toBe('true');
    expect(within(screen.getAllByTestId('rendered-message')[1]).getByText(/<think>/)).toBeInTheDocument();

    // Run 2: subsequent streaming turn without history_reasoning companion must NOT resurrect stale historical thought
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(3));
    await act(async () => {
      controllers[2].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
      controllers[2].send({ type: 'TEXT_MESSAGE_START', messageId: 'turn2', role: 'assistant' });
      controllers[2].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'turn2', delta: 'turn 2 reply' });
      controllers[2].send({ type: 'TEXT_MESSAGE_END', messageId: 'turn2' });
      controllers[2].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
      controllers[2].close();
    });
    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    const afterTurn2 = screen.getByTestId('messages-json').textContent ?? '';
    expect(afterTurn2).toContain('a1:assistant:note=:r=0');
    expect(afterTurn2).toContain('t=turn 2 reply');
    expect(screen.queryByText('stale historical thought')).not.toBeInTheDocument();
  });

  it('handles compaction A -> B -> null, preserves A when an update aborts, and preserves optional missing/invalid companions without rebinding', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Commit A + reasoning + coalesce(tc1 -> k1, resultIds=[tc1])
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: {
            companions: ['session_compaction', 'history_reasoning', 'history_tool_coalesce', 'history_runtime_notes'],
          },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'hi' },
            { id: 'a1', role: 'assistant', content: 'ok', toolCalls: [{ id: 'tc1', type: 'function', function: { name: 'r', arguments: '{}' } }] },
            { id: 't1', role: 'tool', toolCallId: 'tc1', content: 'done' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(10, 'a1', 'A') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_reasoning', value: { a1: ['thought A'] } });
        ctrl.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: { tc1: 'k1' } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        // Aborted update: receives session_compaction 999, then RUN_ERROR before final companion -> triggers recovery (idx 2)
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u1', role: 'user', content: 'hi' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(999, 'u1', 'Aborted') },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'boom before final companion' });
        ctrl.close();
      } else if (idx === 2) {
        // Recovery succeeds with unit B (seq 20) and INVALID optional companions -> keeps prior reasoning + coalesce (tc1, not tc2)!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_reasoning', 'history_tool_coalesce', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'hi' },
            { id: 'a1', role: 'assistant', content: 'ok', toolCalls: [{ id: 'tc2', type: 'function', function: { name: 'r', arguments: '{}' } }] },
            { id: 't2', role: 'tool', toolCallId: 'tc2', content: 'done2' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(20, 'a1', 'B') },
        });
        // Malformed optional companions must preserve prior support/pair without rebinding to tc2!
        ctrl.send({ type: 'CUSTOM', name: 'history_reasoning', value: 'invalid-string' });
        ctrl.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: 42 });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
        ctrl.close();
      } else if (idx === 3) {
        // Unit clearing compaction to null
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r3' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u1', role: 'user', content: 'hi' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r3' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('10'));
    expect(screen.getByTestId('coalesce-results').textContent).toBe('tc1');

    // Run 1 aborts mid-unit with seq 999, recovers cleanly via Run 2 to seq 20
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('20'));
    expect(requests.length).toBe(3);
    expect(probeRef.current?.errorText).toBeNull();
    // Optional invalid companions preserved reasoning support and old (tc1 -> k1, [tc1]) WITHOUT rebinding to tc2!
    expect(screen.getByTestId('reasoning-support').textContent).toBe('true');
    expect(screen.getByTestId('coalesce-size').textContent).toBe('1');
    expect(screen.getByTestId('coalesce-results').textContent).toBe('tc1');

    // Run 3 clears compaction -> null
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('none'));
  });

  it('triggers sterile recovery after 10s unit watchdog timeout and surfaces non-abort failure on recovery timeout', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u1', role: 'user', content: 'hi' }],
        });
        // Stall before companions finish!
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    // Advance 250ms for RuntimeSessionSubscriber debounce -> triggers Run 0
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(1);

    // Advance 10_000ms -> primary unit watchdog fires -> triggers sterile recovery POST (requests[1])
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_050);
    });
    expect(requests.length).toBe(2);
    expect(requests[1].body.messages).toEqual([]);
    expect(requests[1].body.state).toEqual({});

    // Advance another 10_000ms -> recovery deadline fires -> must surface non-abort error & never issue 3rd POST!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_050);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByRole('alert')).toBeInTheDocument();
  });

  it('supports legacy 50ms path and clears stale explicit extras when transitioning explicit -> legacy', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Explicit unit first
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'rn1', role: 'user', content: '[Runtime note] explicit' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(7, 'rn1', 'exp') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: { rn1: 'Explicit label' } });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        // Legacy snapshot (no history_snapshot_start) + history_reasoning within 50ms
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'rn1', role: 'user', content: '[Runtime note] explicit' },
            { id: 'a2', role: 'assistant', content: 'legacy reply' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_reasoning',
          value: { a2: ['legacy thought'] },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Explicit label'));
    expect(screen.getByTestId('compaction-seq').textContent).toBe('7');

    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(2));
    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('a2:assistant:note=:r=1'));
    // Legacy snapshot clears stale explicit runtime-note marker & explicit displayExtras!
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=:r=0');
  });

  it('aborts active runs and fences stale session callbacks when switching sessions', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 's1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 's2', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 's2_m1', role: 'assistant', content: 'session 2 clean' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 's2', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    const { rerender } = render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(requests.length).toBe(1));

    // Switch session while s1 has an open explicit snapshot unit
    rerender(
      <ChatProvider
        agentName="alpha"
        sessionId="s2"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    // Old run's AbortSignal must be aborted by ChatProvider cleanup!
    expect(requests[0].signal?.aborted).toBe(true);

    // Late events arriving on s1 controller must not affect s2
    await act(async () => {
      controllers[0].send({
        type: 'CUSTOM',
        name: 'session_compaction',
        value: { compaction: makeCompaction(999, 'x', 'stale') },
      });
    });

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('s2_m1:assistant'));
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');
    expect(probeRef.current?.errorText).toBeNull();
  });

  it('re-publishes rolled-back baseline to React listeners if an error occurs after publishUpdate() during snapshot commit', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'base1', role: 'assistant', content: 'clean baseline' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(3, 'base1', 'base') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        // Explicit unit whose staged persist throws AFTER txPublished = true; publishUpdate()!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u2', role: 'user', content: 'q' },
            { id: 'a2', role: 'assistant', content: 'post-publish fail' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(88, 'a2', 'bad') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.close();
      } else if (idx === 2) {
        // Recovery fails cleanly to surface error and verify UI reverted to baseline
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({ type: 'RUN_ERROR', message: 'recovery aborted' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('3'));

    // Let publishUpdate() actually publish the new snapshot once (txPublished = true),
    // then throw right after listeners ran so catch() must re-publish the rolled-back baseline!
    const origPublishUpdate = (AgUiThreadController.prototype as any).publishUpdate;
    let sawBadPublish = false;
    const publishSpy = vi.spyOn(AgUiThreadController.prototype as any, 'publishUpdate').mockImplementation(function (this: any) {
      origPublishUpdate.call(this);
      const msgs = this.session?.getMessages?.() ?? [];
      if (!sawBadPublish && msgs.some((m: { id: string }) => m.id === 'a2')) {
        sawBadPublish = true;
        throw new Error('Post-publish failure after txPublished');
      }
    });

    await act(async () => {
      void Promise.resolve(probeRef.current!.aui.thread().startRun({ parentId: null })).catch(() => {});
    });

    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    publishSpy.mockRestore();
    expect(sawBadPublish).toBe(true);
    expect(requests.length).toBe(3);
    // React UI must have received the rollback publishUpdate() and reverted back to baseline!
    expect(screen.getByTestId('compaction-seq').textContent).toBe('3');
    const finalJson = screen.getByTestId('messages-json').textContent ?? '';
    expect(finalJson).toContain('base1:assistant');
    expect(finalJson).not.toContain('post-publish fail');
  });

  it('notifies controller.subscribe exactly once for an explicit unit and preserves pinned getSnapshot() mid-reconciliation across head movement, nested tool completion, and announceRetained', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u1', role: 'user', content: 'start' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('message-count').textContent).toBe('1'));
    const mountedController = getMountedController();
    expect(mountedController).toBeDefined();

    // Start Run 1 with live streaming + subagent nested tool call + retained message
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(2));

    await act(async () => {
      controllers[1].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
      controllers[1].send({ type: 'TEXT_MESSAGE_START', messageId: 'a_live', role: 'assistant' });
      controllers[1].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a_live', delta: 'calling nested tool' });
      controllers[1].send({
        type: 'TOOL_CALL_START',
        toolCallId: 'tc_outer',
        toolCallName: 'subagent',
        parentMessageId: 'a_live',
      });
      controllers[1].send({
        type: 'TOOL_CALL_ARGS',
        toolCallId: 'tc_outer',
        delta: '{}',
      });
      controllers[1].send({ type: 'TOOL_CALL_END', toolCallId: 'tc_outer' });
      controllers[1].send({ type: 'TEXT_MESSAGE_END', messageId: 'a_live' });
      await new Promise((r) => setTimeout(r, 30));
    });

    await waitFor(() =>
      expect(
        mountedController
          .getSnapshot()
          .messageRepository.messages.some(
            (item: { message: { role?: string; content?: Array<{ type?: string; text?: string }> } }) =>
              item.message.role === 'assistant' &&
              Array.isArray(item.message.content) &&
              item.message.content.some((p) => p.type === 'text' && p.text?.includes('calling nested tool')),
          ),
      ).toBe(true),
    );

    const pinnedBeforeTx = mountedController.getSnapshot();
    const midReconcileSnapshots: Array<{ phase: string; snap: unknown }> = [];

    let notifyCount = 0;
    const unsubscribe = mountedController.subscribe(() => {
      notifyCount += 1;
    });

    const origApplyExternal = AgUiThreadController.prototype.applyExternalMessages;
    const applySpy = vi
      .spyOn(AgUiThreadController.prototype, 'applyExternalMessages')
      .mockImplementation(function (this: any, msgs: any) {
        const res = origApplyExternal.call(this, msgs);
        midReconcileSnapshots.push({ phase: 'afterApplyExternalMessages', snap: this.getSnapshot() });
        return res;
      });

    const origAnnounceRetained = RunAggregator.prototype.announceRetained;
    const announceSpy = vi
      .spyOn(RunAggregator.prototype, 'announceRetained')
      .mockImplementation(function (this: any) {
        const res = origAnnounceRetained.call(this);
        midReconcileSnapshots.push({ phase: 'insideAnnounceRetained', snap: mountedController.getSnapshot() });
        return res;
      });

    // Deliver explicit snapshot unit moving head (a_live -> a_head2) and completing tc_outer
    await act(async () => {
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_tool_coalesce', 'history_runtime_notes'] },
      });
      controllers[1].send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          { id: 'u1', role: 'user', content: 'start' },
          {
            id: 'a_live',
            role: 'assistant',
            content: 'calling nested tool',
            toolCalls: [{ id: 'tc_outer', type: 'function', function: { name: 'subagent', arguments: '{}' } }],
          },
          { id: 't_outer', role: 'tool', toolCallId: 'tc_outer', content: 'nested done' },
          { id: 'a_head2', role: 'assistant', content: 'head moved answer' },
        ],
      });
      controllers[1].send({
        type: 'CUSTOM',
        name: 'session_compaction',
        value: { compaction: makeCompaction(14, 'a_head2', 'reconciled') },
      });
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_tool_coalesce',
        value: { tc_outer: 'grp_outer' },
      });
      await new Promise((r) => setTimeout(r, 20));
    });

    // Zero notifications before final companion
    expect(notifyCount).toBe(0);
    expect(mountedController.getSnapshot()).toBe(pinnedBeforeTx);

    await act(async () => {
      controllers[1].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
    });

    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('14'));
    // Strictly 1 subscribe notification for the entire explicit snapshot unit!
    expect(notifyCount).toBe(1);
    unsubscribe();
    applySpy.mockRestore();
    announceSpy.mockRestore();

    await act(async () => {
      controllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
      controllers[1].close();
    });
    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    // Mid-reconciliation getSnapshot() across head movement, tool completion, and announceRetained
    // MUST remain equal to the pinned pre-transaction snapshot!
    expect(midReconcileSnapshots.some((e) => e.phase === 'afterApplyExternalMessages')).toBe(true);
    expect(midReconcileSnapshots.some((e) => e.phase === 'insideAnnounceRetained')).toBe(true);
    for (const entry of midReconcileSnapshots) {
      expect(entry.snap).toBe(pinnedBeforeTx);
    }

    const committedSnap = mountedController.getSnapshot();
    expect(committedSnap).not.toBe(pinnedBeforeTx);
    expect(
      committedSnap.messageRepository.messages.map((item: { message: { id: string } }) => item.message.id),
    ).toContain('a_head2');
    expect(committedSnap.displayExtras).toMatchObject({
      compactionMetadata: expect.objectContaining({ compaction_seq: 14 }),
    });
  });

  it('clears same-ID runtime note across explicit -> explicit snapshots, preserves unrelated metadata, and keeps SDK agent.messages & resume POST clean of __harnx_display', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            {
              id: 'rn1',
              role: 'user',
              content: '[Runtime note] N1',
              metadata: { customTag: 'keep-me', priority: 42 },
            },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: { rn1: 'Note Alpha' } });
        // Stream assistant message & interrupt outcome so submitInterruptResponses emits a real resume POST
        ctrl.send({ type: 'TEXT_MESSAGE_START', messageId: 'a_int', role: 'assistant' });
        ctrl.send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a_int', delta: 'Need approval' });
        ctrl.send({ type: 'TEXT_MESSAGE_END', messageId: 'a_int' });
        ctrl.send({
          type: 'RUN_FINISHED',
          threadId: 't1',
          runId: 'r0',
          outcome: {
            type: 'interrupt',
            interrupts: [{ id: 'int_meta', reason: 'human_approval', message: 'Approve?' }],
          },
        });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            {
              id: 'rn1',
              role: 'user',
              content: '[Runtime note] N1',
              metadata: { customTag: 'keep-me', priority: 42 },
            },
            { id: 'a_int', role: 'assistant', content: 'Approved!' },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        // Same ID rn1 is now OMITTED from history_runtime_notes -> must clear rn1's label!
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Note Alpha'));
    const mountedController = getMountedController();
    expect(mountedController).toBeDefined();
    await waitFor(() => expect(mountedController.getPendingInterrupts()?.interrupts[0]?.id).toBe('int_meta'));

    // Direct SDK agent.messages must be clean of __harnx_display AND unrelated metadata preserved
    const sdkMsgs0 = (mountedController as any).agent?.messages ?? [];
    expect(JSON.stringify(sdkMsgs0)).not.toContain('__harnx_display');
    const uiRn1 = mountedController
      .getSnapshot()
      .messageRepository.messages.find((item: { message: { id: string } }) => item.message.id === 'rn1')?.message;
    expect(uiRn1?.metadata?.custom).toMatchObject({ customTag: 'keep-me', priority: 42 });

    // Submit interrupt response -> issues a real resume HTTP POST
    await act(async () => {
      await mountedController.submitInterruptResponses([
        { interruptId: 'int_meta', status: 'resolved', payload: { approved: true } },
      ]);
    });

    await waitFor(() => expect(requests.length).toBe(2));
    // Verify serialized resume HTTP POST has resume, zero __harnx_display, and preserved unrelated metadata!
    expect(requests[1].body.resume).toBeDefined();
    expect(requests[1].rawBody).not.toContain('__harnx_display');
    const sentRn1 = (requests[1].body.messages as Array<{ id: string; metadata?: Record<string, unknown> }>).find(
      (m) => m.id === 'rn1',
    );
    expect(sentRn1?.metadata).toMatchObject({ customTag: 'keep-me', priority: 42 });

    // After explicit -> explicit with rn1 omitted, rn1's note label cleared while unrelated metadata remained intact!
    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note='));
    expect(screen.getByTestId('messages-json').textContent).not.toContain('Note Alpha');
    const uiRn1After = mountedController
      .getSnapshot()
      .messageRepository.messages.find((item: { message: { id: string } }) => item.message.id === 'rn1')?.message;
    expect(uiRn1After?.metadata?.custom).toMatchObject({ customTag: 'keep-me', priority: 42 });
    expect(JSON.stringify((mountedController as any).agent?.messages ?? [])).not.toContain('__harnx_display');
  });

  it('keeps pending interrupt intact on snapshot/recovery exhaustion with observeOnly and zero 3rd POST, and keeps resume recovery sterile', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Primary run delivers Snapshot #1 with pending interrupt int_pending, then Snapshot #2 fails mid-unit!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'run tool' },
            {
              id: 'a_tool',
              role: 'assistant',
              content: 'awaiting approval',
              metadata: {
                custom: {
                  agui: {
                    interrupts: [{ id: 'int_pending', reason: 'human_approval', message: 'Approve action' }],
                  },
                },
              },
            },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'bad_interrupt', role: 'assistant', content: 'corrupt' }],
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'snapshot aborted while interrupt pending' });
        ctrl.close();
      } else if (idx === 1) {
        // Sterile recovery ALSO fails -> exhausted!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({ type: 'RUN_ERROR', message: 'recovery unavailable' });
        ctrl.close();
      } else if (idx === 2) {
        // Deliberate resume (submitInterruptResponses) sends resume payload and fails mid-snapshot -> triggers sterile recovery (idx 3)
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'bad_resume', role: 'assistant', content: 'corrupt resume' }],
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'resume snapshot aborted' });
        ctrl.close();
      } else if (idx === 3) {
        // Sterile recovery for resume run succeeds cleanly with NO resume field!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r3' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'run tool' },
            { id: 'a_tool', role: 'assistant', content: 'approved cleanly' },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r3' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    expect(requests.length).toBe(2);

    // Sterile recovery POST must have NO resume & completely sterile fields
    expect(requests[1].body.messages).toEqual([]);
    expect(requests[1].body.state).toEqual({});
    expect(requests[1].body.tools).toEqual([]);
    expect(requests[1].body.context).toEqual([]);
    expect(requests[1].body.forwardedProps).toEqual({});
    expect('resume' in requests[1].body).toBe(false);

    // Pending interrupt remains intact (no synthetic approval/cancellation)!
    const mountedController = getMountedController();
    expect(mountedController.getPendingInterrupts()?.interrupts.map((i: { id: string }) => i.id)).toEqual([
      'int_pending',
    ]);
    expect(screen.getByTestId('messages-json').textContent).not.toContain('bad_interrupt');

    // Even if RuntimeSessionSubscriber emits session-updated after exhaustion, NO extra POST is emitted!
    await act(async () => {
      ControllableMockEventSource.instances[0]?.emit('session-updated');
      await new Promise((r) => setTimeout(r, 300));
    });
    expect(requests.length).toBe(2);

    // Later deliberate resume (submitInterruptResponses) sends resume on idx 2, fails mid-unit,
    // and sterile recovery (idx 3) omits resume and recovers cleanly!
    await act(async () => {
      await mountedController.submitInterruptResponses([
        { interruptId: 'int_pending', status: 'resolved', payload: { approved: true } },
      ]);
    });
    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('approved cleanly'));
    expect(requests.length).toBe(4);
    expect(requests[2].body.resume).toBeDefined();
    expect(requests[3].body.messages).toEqual([]);
    expect(requests[3].body.state).toEqual({});
    expect(requests[3].body.tools).toEqual([]);
    expect(requests[3].body.context).toEqual([]);
    expect(requests[3].body.forwardedProps).toEqual({});
    expect('resume' in requests[3].body).toBe(false);
    expect(screen.getByTestId('messages-json').textContent).not.toContain('bad_resume');
  });

  it('keeps unresolved tool calls intact on snapshot/recovery exhaustion with observeOnly and zero 3rd POST', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Primary run commits Snapshot #1 with unresolved tc_local, then Snapshot #2 fails mid-unit!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'run tool' },
            {
              id: 'a_tool',
              role: 'assistant',
              content: 'calling local tool',
              toolCalls: [{ id: 'tc_local', type: 'function', function: { name: 'local_tool', arguments: '{}' } }],
            },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'bad_tool', role: 'assistant', content: 'bad' }],
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'snapshot failed' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({ type: 'RUN_ERROR', message: 'recovery exhausted' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    expect(requests.length).toBe(2);
    expect(requests[1].body.messages).toEqual([]);
    expect(requests[1].body.state).toEqual({});
    expect(requests[1].body.tools).toEqual([]);
    expect(requests[1].body.context).toEqual([]);
    expect(requests[1].body.forwardedProps).toEqual({});
    expect('resume' in requests[1].body).toBe(false);

    // Unresolved tool call stays intact (not auto-cancelled) and no extra POST fires!
    const mountedController = getMountedController();
    expect(mountedController.getPendingToolCalls()?.toolCallIds).toEqual(['tc_local']);
    expect(screen.getByTestId('messages-json').textContent).not.toContain('bad_tool');
    await act(async () => {
      ControllableMockEventSource.instances[0]?.emit('session-updated');
      await new Promise((r) => setTimeout(r, 300));
    });
    expect(requests.length).toBe(2);
  });

  it('recovers cleanly with user-tail and unresolved tool call, and suppresses maybeResumeAfterToolResults on observeOnly primary failure without emitting a 3rd POST', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Baseline ending with unresolved tool call on a_tmp
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u_tail', role: 'user', content: 'pending user prompt' },
            {
              id: 'a_tmp',
              role: 'assistant',
              content: 'calling tool',
              toolCalls: [{ id: 'tc_tmp', type: 'function', function: { name: 'local', arguments: '{}' } }],
            },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        // Run 1 stays open while addToolResult lands, then fails snapshot unit!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
      } else if (idx === 2) {
        // Sterile recovery succeeds with user-tail intact
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u_tail', role: 'user', content: 'pending user prompt' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('u_tail:user'));
    const mountedController = getMountedController();
    expect(mountedController.getPendingToolCalls()?.toolCallIds).toEqual(['tc_tmp']);

    await act(async () => {
      void Promise.resolve(probeRef.current!.aui.thread().startRun({ parentId: null })).catch(() => {});
    });
    await waitFor(() => expect(requests.length).toBe(2));

    // Resolve tc_tmp locally while Run 1 is running (queuing deferred pendingResume on Run 1's abortController)
    await act(async () => {
      await mountedController.addToolResult({
        messageId: 'a_tmp',
        toolCallId: 'tc_tmp',
        result: 'tool output',
      });
    });

    // Now fail snapshot unit on Run 1 -> marks observeOnly (clearing deferred pendingResume!) & triggers sterile recovery (idx 2)
    await act(async () => {
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      controllers[1].send({ type: 'RUN_ERROR', message: 'snapshot failed' });
      controllers[1].close();
    });

    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 300));
    });
    // Sterile recovery ran once (idx 2); deferred maybeResumeAfterToolResults MUST NOT emit a 3rd POST!
    expect(requests.length).toBe(3);
    expect(requests[2].body.messages).toEqual([]);
    expect(requests[2].body.tools).toEqual([]);
    expect(requests[2].body.context).toEqual([]);
    expect(requests[2].body.forwardedProps).toEqual({});
    expect('resume' in requests[2].body).toBe(false);
    expect(screen.getByTestId('messages-json').textContent).toBe('u_tail:user:note=:r=0:t=pending user prompt');
  });

  it('covers mixed old hydrated + live reasoning on same ID with pending tool (normal path), retained announce no-resurrection, empty snapshot, changed same-ID content, and omitted optional companions', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: {
            companions: ['session_compaction', 'history_reasoning', 'history_tool_coalesce', 'history_runtime_notes'],
          },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'v1' },
            {
              id: 'a0',
              role: 'assistant',
              content: 'v0 reply',
              toolCalls: [
                { id: 'tc_res', type: 'function', function: { name: 'toolResume', arguments: '{}' } },
              ],
            },
            { id: 't_res', role: 'tool', toolCallId: 'tc_res', content: 'resumed' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(2, 'a0', 'C2') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_reasoning', value: { a0: ['initial thought'] } });
        ctrl.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: { tc_res: 'grp1' } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} renderMessages />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('a0:assistant:note=:r=1'));
    expect(screen.getByTestId('reasoning-part').textContent).toBe('initial thought');

    // Start Run 1 -> streams live reasoning + open pending tool tc1 onto fresh Run 1 assistant 'a1'
    // (checkpointSnapshot() is false = normal path!), hydrates old reasoning onto the SAME ID 'a1'
    // via Snapshot #1 so BOTH coexist on 'a1', then delivers Snapshot #2 with history_reasoning: {}!
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(2));

    await act(async () => {
      controllers[1].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
      controllers[1].send({ type: 'REASONING_START', messageId: 'r_live' });
      controllers[1].send({ type: 'REASONING_MESSAGE_START', messageId: 'r_live', role: 'reasoning' });
      controllers[1].send({ type: 'REASONING_MESSAGE_CONTENT', messageId: 'r_live', delta: 'live stream thought' });
      controllers[1].send({ type: 'REASONING_MESSAGE_END', messageId: 'r_live' });
      controllers[1].send({ type: 'REASONING_END', messageId: 'r_live' });
      controllers[1].send({ type: 'TEXT_MESSAGE_START', messageId: 'a1', role: 'assistant' });
      controllers[1].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a1', delta: 'v1 reply' });
      controllers[1].send({ type: 'TEXT_MESSAGE_END', messageId: 'a1' });
      controllers[1].send({ type: 'TOOL_CALL_START', toolCallId: 'tc1', toolCallName: 'toolA', parentMessageId: 'a1' });
      controllers[1].send({ type: 'TOOL_CALL_ARGS', toolCallId: 'tc1', delta: '{}' });
      controllers[1].send({ type: 'TOOL_CALL_END', toolCallId: 'tc1' });
      await new Promise((r) => setTimeout(r, 20));
    });

    // Snapshot #1 on Run 1 (tc1 still open -> normal path!): adds 'old hydrated thought' to SAME ID 'a1' alongside live reasoning!
    await act(async () => {
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_reasoning', 'history_runtime_notes'] },
      });
      controllers[1].send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          { id: 'u1', role: 'user', content: 'v1' },
          { id: 'a0', role: 'assistant', content: 'v0 reply', toolCalls: [{ id: 'tc_res', type: 'function', function: { name: 'toolResume', arguments: '{}' } }] },
          { id: 't_res', role: 'tool', toolCallId: 'tc_res', content: 'resumed' },
          { id: 'a1', role: 'assistant', content: 'v1 reply', toolCalls: [{ id: 'tc1', type: 'function', function: { name: 'toolA', arguments: '{}' } }] },
        ],
      });
      controllers[1].send({
        type: 'CUSTOM',
        name: 'session_compaction',
        value: { compaction: makeCompaction(2, 'a1', 'C2') },
      });
      controllers[1].send({ type: 'CUSTOM', name: 'history_reasoning', value: { a1: ['old hydrated thought'] } });
      controllers[1].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      await new Promise((r) => setTimeout(r, 20));
    });

    // Both old hydrated and live stream reasoning coexist on 'a1' before Snapshot #2!
    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain(':assistant:note=:r=2:t=v1 reply'));
    expect(screen.getByText('old hydrated thought')).toBeInTheDocument();
    expect(screen.getByText('live stream thought')).toBeInTheDocument();

    // Snapshot #2 on Run 1 (tc1 still open -> normal path!) with authoritative history_reasoning: {} and changed same-ID content!
    await act(async () => {
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_reasoning', 'history_runtime_notes'] },
      });
      controllers[1].send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          { id: 'u1', role: 'user', content: 'v2' },
          { id: 'a0', role: 'assistant', content: 'v0 reply', toolCalls: [{ id: 'tc_res', type: 'function', function: { name: 'toolResume', arguments: '{}' } }] },
          { id: 't_res', role: 'tool', toolCallId: 'tc_res', content: 'resumed' },
          { id: 'a1', role: 'assistant', content: 'v2 reply', toolCalls: [{ id: 'tc1', type: 'function', function: { name: 'toolA', arguments: '{}' } }] },
        ],
      });
      controllers[1].send({
        type: 'CUSTOM',
        name: 'session_compaction',
        value: { compaction: makeCompaction(3, 'a1', 'C3') },
      });
      controllers[1].send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
      controllers[1].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      controllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
      controllers[1].close();
    });

    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    // Changed same-ID content updated cleanly, old hydrated thought cleared, live stream thought preserved!
    expect(screen.getByTestId('messages-json').textContent).toContain('u1:user:note=:r=0:t=v2');
    const reasoningTexts = screen.getAllByTestId('reasoning-part').map((el) => el.textContent);
    expect(reasoningTexts).toEqual(['live stream thought']);
    expect(screen.queryByText('old hydrated thought')).not.toBeInTheDocument();
    // Omitted history_tool_coalesce preserved prior coalesce state!
    expect(screen.getByTestId('coalesce-size').textContent).toBe('1');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('3');

    // Run 2: retained active assistant + announceRetained no-resurrection + omitted optional companions
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(3));
    await act(async () => {
      controllers[2].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
      controllers[2].send({ type: 'TEXT_MESSAGE_START', messageId: 'a_ret', role: 'assistant' });
      controllers[2].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a_ret', delta: 'retained body' });
      controllers[2].send({ type: 'TEXT_MESSAGE_END', messageId: 'a_ret' });
      await new Promise((r) => setTimeout(r, 20));
      controllers[2].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      controllers[2].send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          { id: 'u1', role: 'user', content: 'v2' },
          { id: 'a1', role: 'assistant', content: 'v2 reply' },
        ],
      });
      controllers[2].send({
        type: 'CUSTOM',
        name: 'session_compaction',
        value: { compaction: makeCompaction(4, 'a1', 'C4') },
      });
      controllers[2].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      controllers[2].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
      controllers[2].close();
    });

    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    expect(screen.queryByText('old hydrated thought')).not.toBeInTheDocument();
    // Omitted optional companions preserved support & coalesce!
    expect(screen.getByTestId('reasoning-support').textContent).toBe('true');
    expect(screen.getByTestId('coalesce-size').textContent).toBe('1');

    // Run 3: empty snapshot (messages: []) commits cleanly
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(requests.length).toBe(4));
    await act(async () => {
      controllers[3].send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r3' });
      controllers[3].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      controllers[3].send({ type: 'MESSAGES_SNAPSHOT', messages: [] });
      controllers[3].send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      controllers[3].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      controllers[3].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r3' });
      controllers[3].close();
    });
    await waitFor(() => expect(screen.getByTestId('message-count').textContent).toBe('0'));
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');
  });

  it('keeps unit watchdog armed through async commitExplicitUnit publication and prevents late stalled publish resolution from committing a stale tuple', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Primary run delivers full explicit unit, then stalls inside async subscriber.onMessagesSnapshotEvent!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'stale_primary', role: 'assistant', content: 'should never commit' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(50, 'stale_primary', 'stale primary') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      } else if (idx === 1) {
        // Recovery run ALSO delivers full explicit unit and stalls inside async subscriber.onMessagesSnapshotEvent!
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'stale_recovery', role: 'assistant', content: 'should never commit either' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(60, 'stale_recovery', 'stale recovery') },
        });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    const mountedController = getMountedController();
    expect(mountedController).toBeDefined();
    const agent = (mountedController as any).agent;
    const origRunAgent = agent.runAgent.bind(agent);
    let resolvePrimaryStall!: () => void;
    let resolveRecoveryStall!: () => void;
    let snapshotEventCall = 0;

    vi.spyOn(agent, 'runAgent').mockImplementation((params: any, subscriber: any, options: any) => {
      const wrappedSubscriber = subscriber
        ? {
            ...subscriber,
            onEvent: (payload: any) => {
              if (payload?.event?.type !== 'MESSAGES_SNAPSHOT') {
                return subscriber.onEvent?.(payload);
              }
              const callIdx = snapshotEventCall++;
              if (callIdx === 0) {
                return new Promise<void>((resolve) => {
                  resolvePrimaryStall = () => {
                    void Promise.resolve(subscriber.onEvent?.(payload)).then(() => resolve());
                  };
                });
              }
              return new Promise<void>((resolve) => {
                resolveRecoveryStall = () => {
                  void Promise.resolve(subscriber.onEvent?.(payload)).then(() => resolve());
                };
              });
            },
          }
        : subscriber;
      return origRunAgent(params, wrappedSubscriber, options);
    });

    // Advance 250ms -> primary run starts and stalls inside commitExplicitUnit's await subscriber.onMessagesSnapshotEvent
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(1);

    // At 9.9s primary watchdog has not fired yet
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9_800);
    });
    expect(requests.length).toBe(1);

    // Past 10s -> watchdog armed through commitExplicitUnit fires and launches sterile recovery (requests[1])!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('messages-json').textContent).not.toContain('stale_primary');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');

    // Late resolution of primary stall must NOT commit stale_primary!
    await act(async () => {
      resolvePrimaryStall();
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(screen.getByTestId('messages-json').textContent).not.toContain('stale_primary');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');

    // Advance past 10s recovery deadline -> recovery aborts stalled publication and surfaces timeout error!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_100);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByRole('alert')).toBeInTheDocument();
    expect(screen.getByTestId('messages-json').textContent).not.toContain('stale_');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');

    // Late resolution of recovery stall must NOT commit stale_recovery!
    await act(async () => {
      resolveRecoveryStall();
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('compaction-seq').textContent).toBe('none');
    expect(screen.getByTestId('messages-json').textContent).not.toContain('stale_');
  });

  it('enforces 10s recovery deadline when recovery stalls before HTTP response headers, aborting request with non-abort error and zero 3rd POST', async () => {
    vi.useFakeTimers();
    let stalledSignal: AbortSignal | undefined;
    let callCount = 0;
    const fetchMock = vi.fn((_input: RequestInfo | URL, init?: RequestInit) => {
      const idx = callCount++;
      if (idx === 0) {
        const encoder = new TextEncoder();
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
            send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
            send({
              type: 'CUSTOM',
              name: 'history_snapshot_start',
              value: { companions: ['session_compaction', 'history_runtime_notes'] },
            });
            send({
              type: 'MESSAGES_SNAPSHOT',
              messages: [{ id: 'u1', role: 'user', content: 'hi' }],
            });
            // Fail unit before companions finish
            send({ type: 'RUN_ERROR', message: 'primary unit failed' });
            controller.close();
          },
        });
        return Promise.resolve(new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } }));
      }
      // idx === 1 (sterile recovery): stall BEFORE resolving HTTP headers!
      stalledSignal = init?.signal ?? undefined;
      return new Promise<Response>((_resolve, reject) => {
        const onAbort = () => reject(init?.signal?.reason ?? new DOMException('Aborted', 'AbortError'));
        if (init?.signal?.aborted) {
          onAbort();
        } else {
          init?.signal?.addEventListener('abort', onAbort, { once: true });
        }
      });
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    // Trigger initial refresh -> primary fails -> recovery fetch starts and hangs before headers
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(callCount).toBe(2);
    expect(stalledSignal?.aborted).toBe(false);

    // Advance past 10s recovery deadline -> aborts pre-header fetch, surfaces non-abort alert, zero 3rd POST!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_100);
    });
    expect(stalledSignal?.aborted).toBe(true);
    expect(callCount).toBe(2);
    expect(screen.getByRole('alert')).toBeInTheDocument();
  });

  it('disarms initial 10s recovery deadline after first coherent publication so long-running attach delta + terminal succeed past 10s, while retaining per-unit 10s watchdog for later units', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u0', role: 'user', content: 'stale' }],
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary failed mid-unit' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-rec' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'hello' },
            { id: 'rn1', role: 'user', content: '[Runtime note] info' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(4, 'a0', 'Compacted 4') },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: { rn1: 'Runtime note · info' },
        });
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    // Trigger refresh -> primary fails -> recovery commits coherent unit 1 before 10s
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Runtime note · info');
    expect(screen.getByTestId('compaction-seq').textContent).toBe('4');

    // Keep recovery stream open past 10s (15s) -> initial deadline MUST be cleared (no abort, no alert, no 3rd POST)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(controllers[1].signal?.aborted).toBe(false);
    expect(requests.length).toBe(2);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Deliver live streaming delta + terminal past 10s on healthy recovery attach!
    await act(async () => {
      controllers[1].send({ type: 'TEXT_MESSAGE_START', messageId: 'a_live', role: 'assistant' });
      controllers[1].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a_live', delta: 'post-10s delta' });
      controllers[1].send({ type: 'TEXT_MESSAGE_END', messageId: 'a_live' });
      controllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r-rec' });
      controllers[1].close();
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(requests.length).toBe(2);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByTestId('messages-json').textContent).toContain(':assistant:note=:r=0:t=post-10s delta');
    expect(probeRef.current?.isRunning).toBe(false);
  });

  it('retains per-unit 10s watchdog for later snapshot units on a post-10s recovery stream and latches exhaustion when that later unit stalls', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary unit failed' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-rec' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u1', role: 'user', content: 'committed-first' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('messages-json').textContent).toContain('u1:user');

    // Past initial 10s (12s) -> still healthy
    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(controllers[1].signal?.aborted).toBe(false);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Now a 2nd explicit unit arrives on the recovery stream and stalls mid-unit!
    await act(async () => {
      controllers[1].send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      controllers[1].send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [{ id: 'u2_stalled', role: 'user', content: 'must-not-commit' }],
      });
      await vi.advanceTimersByTimeAsync(5_000);
    });
    expect(controllers[1].signal?.aborted).toBe(false);
    expect(screen.getByTestId('messages-json').textContent).not.toContain('u2_stalled');

    // Advance past the 2nd unit's 10s per-unit watchdog -> aborts, retains 1st tuple, shows alert, latches zero 3rd POST!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_200);
    });
    expect(controllers[1].signal?.aborted).toBe(true);
    expect(requests.length).toBe(2);
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    expect(screen.getByTestId('messages-json').textContent).toContain('u1:user');
    expect(screen.getByTestId('messages-json').textContent).not.toContain('u2_stalled');

    // Queued session-updated wakeups and extra timer ticks cannot trigger a 3rd POST
    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(requests.length).toBe(2);
  });

  it('retains last committed tuple, reports finite failure once, and latches exhaustion across wakeups/timers when post-publication RUN_ERROR occurs during recovery, clearing only on deliberate user action', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary unit failed' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-rec' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'committed-before-err' },
            { id: 'rn1', role: 'user', content: '[Runtime note] preserved' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(9, 'a0', 'Summary 9') },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: { rn1: 'Preserved note' },
        });
      } else if (idx === 2) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-user' });
        ctrl.send({ type: 'TEXT_MESSAGE_START', messageId: 'a_user', role: 'assistant' });
        ctrl.send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a_user', delta: 'user-recovered' });
        ctrl.send({ type: 'TEXT_MESSAGE_END', messageId: 'a_user' });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r-user' });
        ctrl.close();
      } else if (idx === 3) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-after-user' });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r-after-user' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    // Primary fails -> recovery commits tuple 1
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('compaction-seq').textContent).toBe('9');
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Preserved note');

    // Recovery now fails with post-first-publication RUN_ERROR (and closes cleanly as SDK swallows AbortError)
    await act(async () => {
      controllers[1].send({ type: 'RUN_ERROR', message: 'post-commit stream failure' });
      controllers[1].close();
      await vi.advanceTimersByTimeAsync(100);
    });

    // Must retain committed tuple, show finite alert ONCE, release running state, and NEVER issue 3rd POST!
    expect(requests.length).toBe(2);
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    expect(screen.getByTestId('compaction-seq').textContent).toBe('9');
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Preserved note');
    expect(probeRef.current?.isRunning).toBe(false);

    // Timers + queued session-updated wakeups + late callback after close must NOT trigger a 3rd POST or duplicate alert
    await act(async () => {
      controllers[1].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'late', delta: 'late' });
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(requests.length).toBe(2);
    expect(screen.getAllByRole('alert')).toHaveLength(1);

    // Deliberate user action clears exhaustion and completes cleanly, unblocking subsequent session-updated refreshes
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(requests.length).toBe(3);
    expect(probeRef.current?.isRunning).toBe(false);
    expect(screen.getByTestId('messages-json').textContent).toContain(':assistant:note=:r=0:t=user-recovered');

    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(4);
  });

  it('retains last committed tuple, reports finite failure once, and latches exhaustion when post-first-publication subsequent unit closes incomplete during recovery', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary unit failed' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-rec' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u1', role: 'user', content: 'first-committed' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(7, 'a0', 'Summary 7') },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: {},
        });
        // Subsequent unit starts then stream ends before completion (RUN_FINISHED/close without final companion)
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u_incomplete', role: 'user', content: 'incomplete-second' }],
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r-rec' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    expect(screen.getByTestId('compaction-seq').textContent).toBe('7');
    expect(screen.getByTestId('messages-json').textContent).toContain('u1:user');
    expect(screen.getByTestId('messages-json').textContent).not.toContain('u_incomplete');
    expect(probeRef.current?.isRunning).toBe(false);

    // Queued wakeups and timers cannot trigger a 3rd POST
    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(requests.length).toBe(2);
    expect(screen.getAllByRole('alert')).toHaveLength(1);
  });

  it('commits arrived malformed optional history_runtime_notes as empty replacement labels without aborting complete unit, and ignores stray final map', async () => {
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'hello' },
            { id: 'rn1', role: 'user', content: '[Runtime note] stale label' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(1, 'a0', 'Compaction 1') },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: { rn1: 'Initial label' },
        });
        // Stray final companion when NO unit is open must be ignored cleanly
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: { u1: 'Should never attach' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u1', role: 'user', content: 'hello' },
            { id: 'rn1', role: 'user', content: '[Runtime note] cleared label' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(2, 'a0', 'Compaction 2') },
        });
        // Arrived malformed optional history_runtime_notes -> MUST commit empty replacement labels (clearing stale rn1 label) without recovery!
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: ['malformed-array'],
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('1'));
    expect(requests.length).toBe(1);
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=Initial label');
    expect(screen.getByTestId('messages-json').textContent).toContain('u1:user:note=:');

    // Trigger next run whose complete unit delivers malformed history_runtime_notes
    await act(async () => {
      void probeRef.current!.aui.thread().startRun({ parentId: null });
    });
    await waitFor(() => expect(screen.getByTestId('compaction-seq').textContent).toBe('2'));
    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));

    // Committed cleanly with empty replacement labels and ZERO recovery POST!
    expect(requests.length).toBe(2);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByTestId('messages-json').textContent).toContain('rn1:user:note=:');
    expect(screen.getByTestId('messages-json').textContent).not.toContain('Initial label');
  });

  it.each([
    {
      name: 'duplicate history_snapshot_start',
      emitInvalid: (ctrl: SseController) => {
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'bad_dup', role: 'user', content: 'bad_dup' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
      },
    },
    {
      name: 'malformed history_snapshot_start',
      emitInvalid: (ctrl: SseController) => {
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['unknown_companion'] },
        });
      },
    },
    {
      name: 'malformed session_compaction',
      emitInvalid: (ctrl: SseController) => {
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'bad_comp', role: 'user', content: 'bad_comp' }],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: 'not-an-object' },
        });
      },
    },
  ])('triggers finite recovery and blocks bad publication on $name', async ({ emitInvalid }) => {
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        emitInvalid(ctrl);
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'good_rec', role: 'user', content: 'recovered' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByTestId('messages-json').textContent).toContain('good_rec:user'));
    await waitFor(() => expect(probeRef.current?.isRunning).toBe(false));
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('messages-json').textContent).not.toContain('bad_dup');
    expect(screen.getByTestId('messages-json').textContent).not.toContain('bad_comp');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('acks legacy no-prelude recovery commit, disarms 10s deadline past 10s, and rolls back full controller state if legacy recovery import fails', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Baseline explicit commit
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'u_base', role: 'user', content: 'base' },
            { id: 'rn_base', role: 'user', content: '[Runtime note] base' },
          ],
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compaction',
          value: { compaction: makeCompaction(3, 'a0', 'Summary 3') },
        });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: { rn_base: 'Base note' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        // Next run fails mid-unit to trigger recovery
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary unit failed' });
        ctrl.close();
      } else if (idx === 2) {
        // Legacy recovery (no history_snapshot_start) emits MESSAGES_SNAPSHOT
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u_legacy_fail', role: 'user', content: 'must-roll-back' }],
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(1);
    expect(screen.getByTestId('compaction-seq').textContent).toBe('3');
    expect(screen.getByTestId('messages-json').textContent).toContain('rn_base:user:note=Base note');

    // Inject controller import failure AFTER applyExternalMessages mutates session during legacy recovery
    const origApply = AgUiThreadController.prototype.applyExternalMessages;
    vi.spyOn(AgUiThreadController.prototype, 'applyExternalMessages').mockImplementationOnce(function (
      this: unknown,
      msgs: Parameters<typeof origApply>[0],
    ) {
      origApply.call(this, msgs);
      throw new Error('Legacy import boom');
    });

    await act(async () => {
      void Promise.resolve(probeRef.current!.aui.thread().startRun({ parentId: null })).catch(() => {});
      await vi.advanceTimersByTimeAsync(200);
    });

    // Legacy recovery failed import -> MUST roll back full controller state, report finite failure ONCE, and NOT issue 4th POST!
    expect(requests.length).toBe(3);
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    const mountedController = getMountedController();
    const nonOptimisticIds = mountedController.session
      .export()
      .messages.filter((item: { message: { metadata?: { isOptimistic?: boolean } } }) => !item.message.metadata?.isOptimistic)
      .map((item: { message: { id: string } }) => item.message.id);
    expect(nonOptimisticIds).toEqual(['u_base', 'rn_base']);
    expect(mountedController.displayExtras).toMatchObject({
      compactionMetadata: expect.objectContaining({ compaction_seq: 3 }),
      runtimeNotes: { rn_base: 'Base note' },
    });
    expect(screen.getByTestId('messages-json').textContent).not.toContain('u_legacy_fail');
  });

  it('disarms initial 10s recovery deadline after legacy no-prelude snapshot publication so live delta + terminal succeed past 10s', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary unit failed' });
        ctrl.close();
      } else if (idx === 1) {
        // Legacy no-prelude recovery: sends MESSAGES_SNAPSHOT and stays open past 10s before live delta + RUN_FINISHED
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-rec' });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'u_legacy', role: 'user', content: 'legacy committed' }],
        });
      }
    });
    globalThis.fetch = fetchMock as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    // Wait for legacy 50ms snapshot flush + recovery commit
    await act(async () => {
      await vi.advanceTimersByTimeAsync(400);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByTestId('messages-json').textContent).toContain('u_legacy:user');

    // Advance past 10s initial deadline -> must NOT abort!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(controllers[1].signal?.aborted).toBe(false);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    await act(async () => {
      controllers[1].send({ type: 'TEXT_MESSAGE_START', messageId: 'a_legacy', role: 'assistant' });
      controllers[1].send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a_legacy', delta: 'legacy-live' });
      controllers[1].send({ type: 'TEXT_MESSAGE_END', messageId: 'a_legacy' });
      controllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r-rec' });
      controllers[1].close();
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(requests.length).toBe(2);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByTestId('messages-json').textContent).toContain(':assistant:note=:r=0:t=legacy-live');
  });

  it('bounds recovery error diagnostics so HTTP error bodies and RUN_ERROR payloads never leak to alert UI or console', async () => {
    const consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const consoleWarnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

    // Case 1: HTTP 500 with sensitive response body during recovery
    const httpBodySentinel = 'SECRET_HTTP_BODY_SENTINEL_XYZ';
    const encoder = new TextEncoder();
    let callIdx = 0;
    globalThis.fetch = vi.fn(async () => {
      const idx = callIdx++;
      if (idx === 0) {
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
            send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
            send({
              type: 'CUSTOM',
              name: 'history_snapshot_start',
              value: { companions: ['session_compaction', 'history_runtime_notes'] },
            });
            send({ type: 'RUN_ERROR', message: 'primary unit failed' });
            controller.close();
          },
        });
        return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      return new Response(httpBodySentinel, { status: 500, statusText: 'Internal Server Error' });
    }) as any;

    const probeRef = React.createRef<ProbeState | null>() as React.MutableRefObject<ProbeState | null>;
    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s1"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    expect(screen.getByRole('alert').textContent).not.toContain(httpBodySentinel);
    expect(JSON.stringify(consoleErrorSpy.mock.calls)).not.toContain(httpBodySentinel);
    expect(JSON.stringify(consoleWarnSpy.mock.calls)).not.toContain(httpBodySentinel);

    cleanup();
    consoleErrorSpy.mockClear();
    consoleWarnSpy.mockClear();

    // Case 2: RUN_ERROR payload message during recovery
    const runErrorSentinel = 'SECRET_RUN_ERROR_SENTINEL_ABC';
    const { fetchMock } = createSseMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary unit failed' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r-rec' });
        ctrl.send({ type: 'RUN_ERROR', message: runErrorSentinel });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    render(
      <ChatProvider
        agentName="alpha"
        sessionId="s2"
        isFreshSession={false}
        onOpenSubAgent={vi.fn()}
      >
        <HarnessProbe probeRef={probeRef} />
      </ChatProvider>,
    );

    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    expect(screen.getByRole('alert').textContent).not.toContain(runErrorSentinel);
    expect(JSON.stringify(consoleErrorSpy.mock.calls)).not.toContain(runErrorSentinel);
    expect(JSON.stringify(consoleWarnSpy.mock.calls)).not.toContain(runErrorSentinel);
  });
});
