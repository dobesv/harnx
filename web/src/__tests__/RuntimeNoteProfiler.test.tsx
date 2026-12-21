import { Profiler, type ProfilerOnRenderCallback } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import '@testing-library/jest-dom';

const counters = vi.hoisted(() => ({
  runtimeNoteByWireId: new Map<string, number>(),
  messageTextPartCount: 0,
  markdownPrimitiveCount: 0,
  reactMarkdownTexts: [] as string[],
}));

vi.mock('../components/RuntimeNoteBlock', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../components/RuntimeNoteBlock')>();
  return {
    ...actual,
    RuntimeNoteBlock: (props: Parameters<typeof actual.RuntimeNoteBlock>[0]) => {
      const key = props.wireId ?? props.label;
      counters.runtimeNoteByWireId.set(key, (counters.runtimeNoteByWireId.get(key) ?? 0) + 1);
      return actual.RuntimeNoteBlock(props);
    },
  };
});

vi.mock('../components/MessageTextPart', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../components/MessageTextPart')>();
  return {
    ...actual,
    MessageTextPart: (props: Parameters<typeof actual.MessageTextPart>[0]) => {
      counters.messageTextPartCount += 1;
      return actual.MessageTextPart(props);
    },
  };
});

vi.mock('@assistant-ui/react-markdown', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@assistant-ui/react-markdown')>();
  const RealMarkdownTextPrimitive = actual.MarkdownTextPrimitive;
  return {
    ...actual,
    MarkdownTextPrimitive: (props: Parameters<typeof RealMarkdownTextPrimitive>[0]) => {
      counters.markdownPrimitiveCount += 1;
      return <RealMarkdownTextPrimitive {...props} />;
    },
  };
});

vi.mock('react-markdown', async (importOriginal) => {
  const actual = await importOriginal<typeof import('react-markdown')>();
  const RealMarkdown = actual.default;
  return {
    ...actual,
    default: (props: Parameters<typeof RealMarkdown>[0]) => {
      counters.reactMarkdownTexts.push(String(props.children ?? ''));
      return <RealMarkdown {...props} />;
    },
  };
});

import { ChatProvider } from '../ChatProvider';
import { ThreadMessages } from '../App';
import { ArchivedHistoryViewer } from '../ArchivedHistoryViewer';

class MockEventSource {
  static instances: MockEventSource[] = [];
  close = vi.fn();
  addEventListener = vi.fn();
  removeEventListener = vi.fn();
  constructor(_url: string) {
    MockEventSource.instances.push(this);
  }
}

describe('Runtime note test-only React.Profiler & Markdown reparse isolation', () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;

  beforeEach(() => {
    MockEventSource.instances = [];
    (globalThis as unknown as { EventSource: typeof MockEventSource }).EventSource = MockEventSource;
    counters.runtimeNoteByWireId.clear();
    counters.messageTextPartCount = 0;
    counters.markdownPrimitiveCount = 0;
    counters.reactMarkdownTexts.length = 0;
  });

  afterEach(() => {
    cleanup();
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('produces zero React commits, zero unaffected-note renders, and zero Markdown reparses on main-transcript disclosure toggle', async () => {
    const encoder = new TextEncoder();
    globalThis.fetch = vi.fn(async () => {
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          const send = (ev: Record<string, unknown>) =>
            controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
          send({ type: 'RUN_STARTED', threadId: 't-prof', runId: 'r-prof-1' });
          send({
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
          send({
            type: 'MESSAGES_SNAPSHOT',
            messages: [
              {
                id: 'runtime-note-v1-a',
                role: 'user',
                content: '[Runtime note] Note A **not markdown** https://example.com/a',
              },
              {
                id: 'runtime-note-v1-b',
                role: 'user',
                content: '[Runtime note] Note B **not markdown** https://example.com/b',
              },
              {
                id: 'user-msg-1',
                role: 'user',
                content: 'Ordinary user message with **markdown**',
              },
              {
                id: 'assistant-msg-1',
                role: 'assistant',
                content: 'Assistant reply with **bold** and `inline`.',
              },
              {
                id: 'runtime-note-v1-c',
                role: 'user',
                content: '[Runtime note] Note C **not markdown** https://example.com/c',
              },
            ],
          });
          send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
          send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
          send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: {} });
          send({
            type: 'CUSTOM',
            name: 'history_runtime_notes',
            value: {
              'runtime-note-v1-a': 'Timing: 0.4s',
              'runtime-note-v1-b': "Sub-agent 'coder' started (session child-1)",
              'runtime-note-v1-c': 'Context ~190,000 tokens · 1× notice threshold',
            },
          });
          send({ type: 'RUN_FINISHED', threadId: 't-prof', runId: 'r-prof-1' });
          controller.close();
        },
      });
      return new Response(stream, {
        status: 200,
        headers: { 'content-type': 'text/event-stream' },
      });
    }) as unknown as typeof fetch;

    const profilerCommits: Array<{ id: string; phase: string; actualDuration: number }> = [];
    const onRender: ProfilerOnRenderCallback = (id, phase, actualDuration) => {
      profilerCommits.push({ id, phase, actualDuration });
    };

    render(
      <ChatProvider
        agentName="coding/coder"
        sessionId="s-prof"
        isFreshSession={false}
        onOpenSubAgent={() => {}}
      >
        <Profiler id="thread-messages" onRender={onRender}>
          <ThreadMessages />
        </Profiler>
      </ChatProvider>,
    );

    const noteRows = await screen.findAllByTestId('runtime-note-row');
    expect(noteRows).toHaveLength(3);
    await waitFor(() => {
      expect(screen.getByText('Assistant reply with', { exact: false })).toBeInTheDocument();
    });

    // Runtime note bodies must never pass through MessageTextPart or ReactMarkdown on initial mount.
    expect(counters.reactMarkdownTexts.some((t) => t.includes('[Runtime note]'))).toBe(false);
    expect(counters.messageTextPartCount).toBeGreaterThanOrEqual(2);
    expect(counters.markdownPrimitiveCount).toBeGreaterThanOrEqual(2);

    const commitsBeforeToggle = profilerCommits.length;
    const messageTextBeforeToggle = counters.messageTextPartCount;
    const markdownPrimBeforeToggle = counters.markdownPrimitiveCount;
    const reactMarkdownBeforeToggle = counters.reactMarkdownTexts.length;
    const noteCountsBeforeToggle = new Map(counters.runtimeNoteByWireId);

    // Toggle Note A open and Note B open/closed.
    const summaryA = noteRows[0].querySelector('summary.aui-runtime-note-summary') as HTMLElement;
    const summaryB = noteRows[1].querySelector('summary.aui-runtime-note-summary') as HTMLElement;
    await act(async () => {
      fireEvent.click(summaryA);
      fireEvent.click(summaryB);
      fireEvent.click(summaryB);
    });

    expect((noteRows[0].querySelector('details') as HTMLDetailsElement).open).toBe(true);
    expect((noteRows[1].querySelector('details') as HTMLDetailsElement).open).toBe(false);
    expect((noteRows[2].querySelector('details') as HTMLDetailsElement).open).toBe(false);

    // Native <details> toggle causes zero React commits, zero sibling/target RuntimeNoteBlock renders,
    // and zero Markdown reparses.
    expect(profilerCommits.length - commitsBeforeToggle).toBe(0);
    expect(counters.messageTextPartCount - messageTextBeforeToggle).toBe(0);
    expect(counters.markdownPrimitiveCount - markdownPrimBeforeToggle).toBe(0);
    expect(counters.reactMarkdownTexts.length - reactMarkdownBeforeToggle).toBe(0);
    expect(counters.runtimeNoteByWireId.get('runtime-note-v1-a')).toBe(
      noteCountsBeforeToggle.get('runtime-note-v1-a'),
    );
    expect(counters.runtimeNoteByWireId.get('runtime-note-v1-b')).toBe(
      noteCountsBeforeToggle.get('runtime-note-v1-b'),
    );
    expect(counters.runtimeNoteByWireId.get('runtime-note-v1-c')).toBe(
      noteCountsBeforeToggle.get('runtime-note-v1-c'),
    );
  });

  it('produces zero React commits, zero unaffected-note renders, and zero Markdown reparses on archived-history disclosure toggle', async () => {
    globalThis.fetch = vi.fn(async () => {
      return new Response(
        JSON.stringify({
          jsonrpc: '2.0',
          id: 1,
          result: {
            history_snapshot: [
              {
                id: 'arch-rn-1',
                role: 'user',
                content: '[Runtime note] Archived note 1 <script>nope</script>',
              },
              {
                id: 'arch-assistant-1',
                role: 'assistant',
                content: 'Archived **assistant** markdown.',
              },
              {
                id: 'arch-rn-2',
                role: 'user',
                content: '[Runtime note] Archived note 2 unaffected',
              },
            ],
            history_runtime_notes: {
              'arch-rn-1': 'Timing: 0.9s',
              'arch-rn-2': 'Turn interrupted; incomplete tool calls cancelled',
            },
            history_reasoning: {},
            next_cursor: null,
            prev_cursor: null,
            earlier_compaction: null,
          },
        }),
        { status: 200, headers: { 'content-type': 'application/json' } },
      );
    }) as unknown as typeof fetch;

    const archiveCommits: Array<{ id: string; phase: string; actualDuration: number }> = [];
    const onRender: ProfilerOnRenderCallback = (id, phase, actualDuration) => {
      archiveCommits.push({ id, phase, actualDuration });
    };

    render(
      <Profiler id="archive-viewer" onRender={onRender}>
        <ArchivedHistoryViewer
          initialTarget={{
            agent: 'coding/coder',
            session: 's-arch-prof',
            title: 'Archived Profiler',
            beforeCompaction: 1,
          }}
          onClose={() => {}}
        />
      </Profiler>,
    );

    const archNotes = await screen.findAllByTestId('archived-runtime-note');
    expect(archNotes).toHaveLength(2);
    expect(screen.getByText('markdown.', { exact: false })).toBeInTheDocument();

    expect(counters.reactMarkdownTexts.some((t) => t.includes('[Runtime note]'))).toBe(false);
    expect(counters.reactMarkdownTexts.some((t) => t.includes('Archived **assistant** markdown.'))).toBe(true);

    const commitsBefore = archiveCommits.length;
    const mdBefore = counters.reactMarkdownTexts.length;
    const note1Before = counters.runtimeNoteByWireId.get('arch-rn-1');
    const note2Before = counters.runtimeNoteByWireId.get('arch-rn-2');

    const summary1 = archNotes[0].querySelector('summary.aui-runtime-note-summary') as HTMLElement;
    await act(async () => {
      fireEvent.click(summary1);
    });

    expect((archNotes[0].querySelector('details') as HTMLDetailsElement).open).toBe(true);
    expect((archNotes[1].querySelector('details') as HTMLDetailsElement).open).toBe(false);
    expect(archiveCommits.length - commitsBefore).toBe(0);
    expect(counters.reactMarkdownTexts.length - mdBefore).toBe(0);
    expect(counters.runtimeNoteByWireId.get('arch-rn-1')).toBe(note1Before);
    expect(counters.runtimeNoteByWireId.get('arch-rn-2')).toBe(note2Before);
  });
});
