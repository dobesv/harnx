// Folding through the real thread renderer: ThreadMessages -> MyMessage ->
// ChatMessage -> MessageContent -> FoldableToolCallCard, on an assistant-ui
// external-store runtime, so the message-level rules in ChatMessage (hide a
// fully folded message, move a folded call's sub-agent rows into its run) are
// exercised as the app runs them.
import { describe, it, expect } from 'vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import '@testing-library/jest-dom';
import { useEffect, useState, type ReactNode } from 'react';
import {
  AssistantRuntimeProvider,
  useExternalStoreRuntime,
  type ThreadMessageLike,
} from '@assistant-ui/react';

import { ThreadMessages } from '../App';
import { SubAgentNotesContext } from '../SubAgentNotesContext';
import { UsageContext } from '../UsageContext';
import type { ToolCoalesceKeys } from '../toolCoalescing';
import type { SubAgentNote } from '../subAgentNotes';

const KEY = 'pytheas_session_wait:child-1';

function waitCall(id: string) {
  return {
    type: 'tool-call' as const,
    toolCallId: id,
    toolName: 'pytheas_session_wait',
    args: { session_id: 'child-1' },
    argsText: '{"session_id":"child-1"}',
    result: `result of ${id}`,
  };
}

function assistant(id: string, ...content: any[]): ThreadMessageLike {
  return { id, role: 'assistant', content, status: { type: 'complete', reason: 'stop' } };
}

const user: ThreadMessageLike = { id: 'u1', role: 'user', content: [{ type: 'text', text: 'Wait for it' }] };

function keysFor(ids: string[]): ToolCoalesceKeys {
  return {
    live: new Map(ids.map((id) => [id, KEY])),
    history: new Map(),
    historyResultIds: new Set(),
  };
}

function note(toolCallId: string, parentMessageId: string, agent: string): SubAgentNote {
  return {
    id: `note-${toolCallId}`,
    toolCallId,
    agent,
    sessionId: `session-${toolCallId}`,
    parentMessageId,
    status: 'done',
    elapsedMs: 0,
    inputTokens: 0,
    outputTokens: 0,
    cachedTokens: 0,
    toolCallCount: 1,
    updatedAtMs: 0,
  };
}

const threadControl: { set: (messages: ThreadMessageLike[]) => void } = { set: () => {} };
const setThread = (messages: ThreadMessageLike[]) => threadControl.set(messages);

const Runtime = ({ initial, children }: { initial: ThreadMessageLike[]; children: ReactNode }) => {
  const [messages, setMessages] = useState(initial);
  useEffect(() => {
    threadControl.set = setMessages;
  }, []);
  const runtime = useExternalStoreRuntime<ThreadMessageLike>({
    messages,
    convertMessage: (message) => message,
    onNew: async () => {},
  });
  return <AssistantRuntimeProvider runtime={runtime}>{children}</AssistantRuntimeProvider>;
};

function renderThread(
  messages: ThreadMessageLike[],
  { keyed, notes = [] }: { keyed: string[]; notes?: SubAgentNote[] },
) {
  return render(
    <UsageContext.Provider
      value={{ usage: null, toolSummaries: new Map(), toolUpdates: new Map(), coalesceKeys: keysFor(keyed) }}
    >
      <SubAgentNotesContext.Provider value={{ notes, openSession: () => {}, dispatch: () => {} }}>
        <Runtime initial={messages}>
          <ThreadMessages />
        </Runtime>
      </SubAgentNotesContext.Provider>
    </UsageContext.Provider>,
  );
}

const groupHeader = () =>
  document.querySelector('.aui-tool-call-count')!.closest('.aui-tool-call')!
    .querySelector('.aui-tool-call-header') as HTMLElement;

describe('ChatMessage with folded tool calls', () => {
  const thread = [
    user,
    assistant('m1', waitCall('w1')),
    assistant('m2', waitCall('w2')),
    assistant('m3', waitCall('w3')),
  ];

  it('renders no message for fully folded calls and moves their sub-agent rows into the run', () => {
    renderThread(thread, {
      keyed: ['w1', 'w2', 'w3'],
      notes: [note('w1', 'm1', 'pantheon/first'), note('w3', 'm3', 'pantheon/latest')],
    });

    // Only m3 renders; m1 and m2 hold nothing but folded calls.
    expect(document.querySelectorAll('.aui-assistant-message')).toHaveLength(1);
    expect(document.querySelectorAll('.aui-tool-call')).toHaveLength(1);
    expect(screen.getByText('×3')).toBeInTheDocument();
    expect(screen.getByText(', 3 consecutive calls')).toHaveClass('aui-visually-hidden');

    // The latest call's row stays under its message; the hidden call's row
    // shows only inside the expanded run.
    expect(screen.getByText(/pantheon\/latest/)).toBeInTheDocument();
    expect(screen.queryByText(/pantheon\/first/)).toBeNull();

    fireEvent.click(groupHeader());
    const group = document.querySelector('.aui-tool-call-group') as HTMLElement;
    expect(group).toHaveTextContent('pantheon/first');
    expect(group).not.toHaveTextContent('pantheon/latest');
  });

  it('renders every message when nothing is keyed', () => {
    renderThread(thread, { keyed: [], notes: [note('w1', 'm1', 'pantheon/first')] });

    expect(document.querySelectorAll('.aui-assistant-message')).toHaveLength(3);
    expect(document.querySelectorAll('.aui-tool-call')).toHaveLength(3);
    expect(screen.getByText(/pantheon\/first/)).toBeInTheDocument();
  });

  it('keeps a message whose think-only text is its thinking display', () => {
    renderThread(
      [
        user,
        assistant('m1', { type: 'text', text: '<think>Checking the child</think>' }, waitCall('w1')),
        assistant('m2', waitCall('w2')),
      ],
      { keyed: ['w1', 'w2'] },
    );

    expect(document.querySelectorAll('.aui-assistant-message')).toHaveLength(2);
    expect(document.querySelector('.aui-thinking-block')).toBeInTheDocument();
    expect(document.querySelectorAll('.aui-tool-call')).toHaveLength(1);
  });

  it('starts a run collapsed even when its latest call would open by default', () => {
    const prompt = (id: string) => ({
      ...waitCall(id),
      toolName: 'pytheas_session_prompt',
      args: { message: `prompt ${id}` },
      argsText: JSON.stringify({ message: `prompt ${id}` }),
    });
    const prompts = [user, assistant('m1', prompt('p1')), assistant('m2', prompt('p2'))];

    // Sub-agent prompts open by default on their own.
    const { unmount } = renderThread(prompts, { keyed: [] });
    const headers = [...document.querySelectorAll('.aui-tool-call-header')];
    expect(headers).toHaveLength(2);
    headers.forEach((header) => expect(header).toHaveAttribute('aria-expanded', 'true'));
    unmount();

    renderThread(prompts, { keyed: ['p1', 'p2'] });
    expect(screen.getByText('×2')).toBeInTheDocument();
    expect(groupHeader()).toHaveAttribute('aria-expanded', 'false');
    expect(document.querySelector('.aui-tool-call-group')).toBeNull();
    fireEvent.click(groupHeader());
    expect(document.querySelectorAll('.aui-tool-call-group [role="listitem"]')).toHaveLength(2);
  });

  it('keeps a run expanded when a new call joins it', () => {
    renderThread(thread.slice(0, 3), { keyed: ['w1', 'w2', 'w3', 'w4'] });
    fireEvent.click(groupHeader());
    expect(groupHeader()).toHaveAttribute('aria-expanded', 'true');

    act(() => setThread([...thread, assistant('m4', waitCall('w4'))].filter((m) => m.id !== 'm3')));
    expect(screen.getByText('×3')).toBeInTheDocument();
    expect(groupHeader()).toHaveAttribute('aria-expanded', 'true');

    act(() => setThread([...thread, assistant('m4', waitCall('w4'))]));
    expect(screen.getByText('×4')).toBeInTheDocument();
    expect(groupHeader()).toHaveAttribute('aria-expanded', 'true');
    expect(document.querySelectorAll('.aui-tool-call-group [role="listitem"]')).toHaveLength(4);
  });
});
