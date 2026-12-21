import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import '@testing-library/jest-dom';
import { useContext, type ReactNode } from 'react';
import type * as aui from '@assistant-ui/react';

let capturedAgent: any;

vi.mock('@assistant-ui/react-ag-ui', () => ({
  useAgUiRuntime: ({ agent }: { agent: unknown }) => {
    capturedAgent = agent;
    return {};
  },
  useAgUiDisplayExtras: () => undefined,
}));

vi.mock('@assistant-ui/react', async (importOriginal) => {
  const actual = await importOriginal<typeof aui>();
  return {
    ...actual,
    AssistantRuntimeProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  };
});

vi.mock('../RuntimeSessionSubscriber', () => ({ RuntimeSessionSubscriber: () => null }));

import { ChatProvider } from '../ChatProvider';
import { FoldableToolCallCard } from '../FoldableToolCallCard';
import { ToolFoldContext, useThreadToolFold } from '../ToolFoldContext';
import { SubAgentNotesContext } from '../SubAgentNotesContext';
import { UsageContext } from '../UsageContext';
import {
  EMPTY_TOOL_COALESCE_KEYS,
  foldThreadToolCalls,
  lookupCoalesceKey,
  type FoldMessage,
} from '../toolCoalescing';
import type { SubAgentNote } from '../subAgentNotes';

function waitCall(id: string, result: unknown = 'pending (wait expired)') {
  return {
    type: 'tool-call',
    toolCallId: id,
    toolName: 'pytheas_session_wait',
    args: { session_id: 's1' },
    argsText: '{"session_id":"s1"}',
    result,
  };
}

function assistant(id: string, ...content: any[]): any {
  return { id, role: 'assistant', content, status: { type: 'complete' }, metadata: {} };
}

/** Renders the thread's tool parts the way MessageContent does. */
const Transcript = ({ messages }: { messages: any[] }) => {
  const fold = useThreadToolFold(messages);
  return (
    <ToolFoldContext.Provider value={fold}>
      {messages.map((message) => (
        <div key={message.id} data-testid={`message-${message.id}`}>
          {message.content.map((part: any) => (
            <FoldableToolCallCard key={part.toolCallId} {...part} status={{ type: 'complete' }} />
          ))}
        </div>
      ))}
    </ToolFoldContext.Provider>
  );
};

async function startRun(agent: any): Promise<any> {
  const subscriber: any = {};
  const spy = vi
    .spyOn(Object.getPrototypeOf(Object.getPrototypeOf(agent)), 'runAgent')
    .mockImplementation((_params: any, sub: any) => {
      Object.assign(subscriber, sub);
      return Promise.resolve();
    });
  try {
    await agent.runAgent({});
  } finally {
    spy.mockRestore();
  }
  return subscriber;
}

describe('FoldableToolCallCard', () => {
  const messages: FoldMessage[] = [
    assistant('m1', waitCall('w1')),
    assistant('m2', waitCall('w2')),
    assistant('m3', waitCall('w3', undefined)),
  ];
  const keyed = (id: string) => (id.startsWith('w') ? 'wait:s1' : undefined);

  function renderFolded(notes: SubAgentNote[] = []) {
    const fold = foldThreadToolCalls(messages, keyed);
    return render(
      <SubAgentNotesContext.Provider value={{ notes, openSession: () => {}, dispatch: () => {} }}>
        <ToolFoldContext.Provider value={fold}>
          {messages.map((message) => (
            <div key={message.id} data-testid={`message-${message.id}`}>
              {message.content.map((part) => (
                <FoldableToolCallCard key={part.toolCallId} {...(part as any)} status={{ type: 'complete' }} />
              ))}
            </div>
          ))}
        </ToolFoldContext.Provider>
      </SubAgentNotesContext.Provider>,
    );
  }

  it('renders one card with ×3 in place of the latest call', () => {
    renderFolded();
    expect(screen.getByTestId('message-m1')).toBeEmptyDOMElement();
    expect(screen.getByTestId('message-m2')).toBeEmptyDOMElement();
    const latest = screen.getByTestId('message-m3');
    expect(latest.querySelectorAll('.aui-tool-call')).toHaveLength(1);
    expect(within(latest).getByText('×3')).toBeInTheDocument();
  });

  it('expands to one ordinary card per call, with earlier members’ sub-agent rows', () => {
    const note: SubAgentNote = {
      id: 'n1',
      toolCallId: 'w1',
      agent: 'pantheon/pytheas',
      sessionId: 'child-1',
      parentMessageId: 'm1',
      status: 'running',
      elapsedMs: 0,
      inputTokens: 0,
      outputTokens: 0,
      cachedTokens: 0,
      toolCallCount: 1,
      updatedAtMs: 0,
    };
    renderFolded([note]);
    const latest = screen.getByTestId('message-m3');
    const header = latest.querySelector('.aui-tool-call-header') as HTMLElement;
    expect(header).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(header);
    expect(header).toHaveAttribute('aria-expanded', 'true');
    const group = latest.querySelector('.aui-tool-call-group') as HTMLElement;
    expect(group).toBeInTheDocument();
    expect(within(group).getAllByRole('listitem')).toHaveLength(3);
    expect(group.querySelectorAll('.aui-tool-call')).toHaveLength(3);
    expect(within(group).queryByText('×3')).toBeNull();
    expect(within(group).getByText(/pantheon\/pytheas/)).toBeInTheDocument();
  });

  it('starts collapsed when the latest call requires action', () => {
    const fold = foldThreadToolCalls(messages, keyed);
    const action = { type: 'requires-action', reason: 'interrupt' };
    render(
      <ToolFoldContext.Provider value={fold}>
        <FoldableToolCallCard {...(messages[2].content[0] as any)} status={action} />
        <FoldableToolCallCard {...(messages[0].content[0] as any)} toolCallId="solo" status={action} />
      </ToolFoldContext.Provider>,
    );
    const [group, solo] = [...document.querySelectorAll('.aui-tool-call-header')];
    // The same call outside a run opens to show the pending action.
    expect(solo).toHaveAttribute('aria-expanded', 'true');
    expect(group).toHaveAttribute('aria-expanded', 'false');
    expect(within(group.closest('.aui-tool-call') as HTMLElement).getByText('×3')).toBeInTheDocument();
  });

  it('renders every call unchanged when nothing is keyed', () => {
    const fold = foldThreadToolCalls(messages, () => undefined);
    render(
      <ToolFoldContext.Provider value={fold}>
        {messages.map((message) =>
          message.content.map((part) => (
            <FoldableToolCallCard key={part.toolCallId} {...(part as any)} status={{ type: 'complete' }} />
          )),
        )}
      </ToolFoldContext.Provider>,
    );
    expect(document.querySelectorAll('.aui-tool-call')).toHaveLength(3);
    expect(screen.queryByText(/×\d/)).toBeNull();
  });
});

describe('ChatProvider coalesce keys', () => {
  beforeEach(() => {
    capturedAgent = undefined;
  });

  const messages = [assistant('m1', waitCall('c1')), assistant('m2', waitCall('c2'))];

  function renderProvider(sessionId: string) {
    return (
      <ChatProvider agentName="agent" sessionId={sessionId} isFreshSession={false} onOpenSubAgent={() => {}}>
        <KeysProbe />
        <Transcript messages={messages} />
      </ChatProvider>
    );
  }

  const KeysProbe = () => {
    const keys = useContext(UsageContext).coalesceKeys ?? EMPTY_TOOL_COALESCE_KEYS;
    return (
      <div data-testid="keys">
        {['c1', 'c2'].map((id) => `${id}=${lookupCoalesceKey(keys, id) ?? '-'}`).join(' ')}
      </div>
    );
  };

  it('folds on live keys, follows the history layer, and clears on session switch', async () => {
    const { rerender } = render(renderProvider('session-1'));
    const subscriber = await startRun(capturedAgent);
    const send = (event: any) => act(async () => {
      await subscriber.onEvent({ event });
      if (event.type === 'CUSTOM') await subscriber.onCustomEvent({ event });
    });

    // Key-only summaries set live keys and fold the two waits.
    await send({ type: 'CUSTOM', name: 'tool_summary', value: { tool_call_id: 'c1', coalesce_key: 'wait:s1' } });
    await send({ type: 'CUSTOM', name: 'tool_summary', value: { tool_call_id: 'c2', markdown: 'waiting', coalesce_key: 'wait:s1' } });
    expect(screen.getByTestId('keys')).toHaveTextContent('c1=wait:s1 c2=wait:s1');
    expect(screen.getByText('×2')).toBeInTheDocument();

    // A newer snapshot stores c1's result without a key: c1 stops folding,
    // while c2 (no result in the snapshot) keeps its live key.
    await send({
      type: 'MESSAGES_SNAPSHOT',
      messages: [{ id: 't1', role: 'tool', toolCallId: 'c1', content: 'done' }],
    });
    await send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: {} });
    expect(screen.getByTestId('keys')).toHaveTextContent('c1=- c2=wait:s1');
    expect(screen.queryByText('×2')).toBeNull();

    // A later companion that keys both replaces the history layer.
    await send({
      type: 'MESSAGES_SNAPSHOT',
      messages: [
        { id: 't1', role: 'tool', toolCallId: 'c1', content: 'done' },
        { id: 't2', role: 'tool', toolCallId: 'c2', content: 'done' },
      ],
    });
    await send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: { c1: 'wait:s1', c2: 'wait:s1' } });
    expect(screen.getByText('×2')).toBeInTheDocument();

    // Switching sessions clears every key, and the old agent's late events are ignored.
    rerender(renderProvider('session-2'));
    expect(screen.getByTestId('keys')).toHaveTextContent('c1=- c2=-');
    await send({ type: 'CUSTOM', name: 'tool_summary', value: { tool_call_id: 'c1', coalesce_key: 'wait:s1' } });
    expect(screen.getByTestId('keys')).toHaveTextContent('c1=- c2=-');
    expect(screen.queryByText('×2')).toBeNull();
  });
});
