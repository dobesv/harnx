import { describe, expect, it } from 'vitest';
import {
  INITIAL_SUB_AGENT_NOTES_STATE,
  reduceSubAgentNotes,
  type SubAgentNotesState,
} from '../subAgentNotes';

function apply(...events: unknown[]): SubAgentNotesState {
  return events.reduce(reduceSubAgentNotes, INITIAL_SUB_AGENT_NOTES_STATE);
}

const toolStart = (parentMessageId = 'assistant-parent') => ({
  type: 'TOOL_CALL_START',
  toolCallId: 'call-1',
  parentMessageId,
});

// The running snapshot a sub-agent's reporter publishes as soon as its child is
// bound; frontends learn about a child from it.
const started = (
  agent: unknown,
  sessionId: unknown,
  invocationId = `inv-${String(sessionId)}`,
  extra: Record<string, unknown> = {},
) => ({
  type: 'CUSTOM',
  name: 'sub_agent_progress',
  value: {
    invocation_id: invocationId,
    agent,
    session_id: sessionId,
    status: 'running',
    elapsed_ms: 0,
    usage: { input_tokens: 0, output_tokens: 0, cached_tokens: 0 },
    tool_call_count: 0,
    ...extra,
  },
});

const completed = (agent: string, sessionId: string) => ({
  type: 'TOOL_CALL_RESULT',
  content: JSON.stringify({ sub_agent: { agent, session_id: sessionId } }),
});

const progress = (
  invocationId: string,
  status: 'running' | 'done' | 'failed',
  elapsedMs: number,
  title?: string,
  sessionId = 'child-session-0001',
) => ({
  type: 'CUSTOM',
  name: 'sub_agent_progress',
  value: {
    invocation_id: invocationId,
    agent: 'researcher',
    ...(title === undefined ? {} : { title }),
    session_id: sessionId,
    status,
    elapsed_ms: elapsedMs,
    usage: { input_tokens: 120, output_tokens: 45, cached_tokens: 30 },
    tool_call_count: 3,
  },
});

function snapshotEvent() {
  return {
    type: 'MESSAGES_SNAPSHOT',
    messages: [
      {
        id: 'assistant-1',
        role: 'assistant',
        toolCalls: [{ id: 'call-1' }, { id: 'call-malformed' }, { id: 'call-3-missing-result' }],
      },
      {
        role: 'tool',
        toolCallId: 'call-1',
        content: JSON.stringify({
          sub_agent: { agent: 'researcher', session_id: 'reused-child' },
          sub_agent_progress: {
            invocation_id: 'snapshot-inv-1',
            agent: 'researcher',
            title: 'Snapshot researcher',
            session_id: 'reused-child',
            status: 'done',
            elapsed_ms: 12_345,
            usage: { input_tokens: 120, output_tokens: 45, cached_tokens: 30 },
            tool_call_count: 3,
          },
        }),
      },
      {
        role: 'tool',
        toolCallId: 'call-malformed',
        content: JSON.stringify({
          sub_agent: { agent: 'researcher', session_id: '' },
        }),
      },
      {
        id: 'assistant-2',
        role: 'assistant',
        tool_calls: [{ id: 'call-2' }],
      },
      {
        role: 'tool',
        tool_call_id: 'call-2',
        content: JSON.stringify({
          sub_agent: { agent: 'researcher', session_id: 'reused-child' },
        }),
      },
    ],
  };
}

describe('reduceSubAgentNotes', () => {
  describe('repeated waits on one invocation', () => {
    const callStart = (toolCallId: string, parentMessageId: string) => ({
      type: 'TOOL_CALL_START',
      toolCallId,
      parentMessageId,
    });
    const waitProgress = (toolCallId: string, status: 'running' | 'done') => ({
      type: 'CUSTOM',
      name: 'sub_agent_progress',
      value: {
        invocation_id: 'inv-wait',
        tool_call_id: toolCallId,
        agent: 'researcher',
        session_id: 'child-wait',
        status,
        elapsed_ms: 1_000,
        usage: { input_tokens: 1, output_tokens: 1, cached_tokens: 0 },
        tool_call_count: 1,
      },
    });
    const waitResult = (toolCallId: string) => ({
      type: 'TOOL_CALL_RESULT',
      toolCallId,
      content: JSON.stringify({ sub_agent: { agent: 'researcher', session_id: 'child-wait' } }),
    });

    it('moves a terminal note to a later wait in the same message', () => {
      const state = apply(
        callStart('w1', 'assistant-1'),
        waitProgress('w1', 'running'),
        waitProgress('w1', 'done'),
        waitResult('w1'),
        callStart('w2', 'assistant-1'),
        waitProgress('w2', 'done'),
        waitResult('w2'),
      );

      expect(state.notes).toEqual([expect.objectContaining({
        invocationId: 'inv-wait',
        toolCallId: 'w2',
        parentMessageId: 'assistant-1',
        status: 'done',
      })]);
    });

    it('moves the note and its parent message to a later wait in another message', () => {
      const state = apply(
        callStart('w1', 'assistant-1'),
        waitProgress('w1', 'running'),
        callStart('w2', 'assistant-2'),
        waitProgress('w2', 'running'),
      );

      expect(state.notes).toEqual([expect.objectContaining({
        toolCallId: 'w2',
        parentMessageId: 'assistant-2',
        status: 'running',
      })]);
    });

    it('moves to the later wait’s own message when another call started since', () => {
      const state = apply(
        callStart('w1', 'assistant-1'),
        waitProgress('w1', 'running'),
        callStart('w2', 'assistant-2'),
        callStart('other', 'assistant-3'),
        waitProgress('w2', 'running'),
      );

      expect(state.notes).toEqual([expect.objectContaining({
        toolCallId: 'w2',
        parentMessageId: 'assistant-2',
      })]);
    });

    it('keeps a restored note on the later wait when the earlier wait reports late', () => {
      const waitOutput = (toolCallId: string) => JSON.stringify({
        sub_agent: { agent: 'researcher', session_id: 'child-wait' },
        sub_agent_progress: waitProgress(toolCallId, 'running').value,
      });
      const state = apply(
        {
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'assistant-1', role: 'assistant', toolCalls: [{ id: 'w1' }] },
            { role: 'tool', toolCallId: 'w1', content: waitOutput('w1') },
            { id: 'assistant-2', role: 'assistant', toolCalls: [{ id: 'w2' }] },
            { role: 'tool', toolCallId: 'w2', content: waitOutput('w2') },
          ],
        },
        waitProgress('w1', 'done'),
      );

      const latest = state.notes[state.notes.length - 1];
      expect(latest).toMatchObject({
        id: 'snapshot:assistant-2:w2',
        toolCallId: 'w2',
        parentMessageId: 'assistant-2',
      });
      expect(state.notes.map((note) => note.toolCallId)).toEqual(['w1', 'w2']);
    });

    it('keeps the later owner when an earlier wait reports late', () => {
      const state = apply(
        callStart('w1', 'assistant-1'),
        waitProgress('w1', 'running'),
        callStart('w2', 'assistant-2'),
        waitProgress('w2', 'running'),
        waitProgress('w1', 'done'),
      );

      expect(state.notes).toEqual([expect.objectContaining({
        toolCallId: 'w2',
        parentMessageId: 'assistant-2',
        status: 'done',
      })]);
    });
  });

  it('adds running children and ignores malformed identities or progress without a tool parent', () => {
    const state = apply(
      started('researcher', 'orphan'),
      toolStart(),
      started('', 'session-1'),
      started('researcher', '   '),
      started(null, 'session-1'),
      started('researcher', 'child-session-0001'),
    );

    expect(state.notes).toEqual([expect.objectContaining({
      id: 'live:inv-child-session-0001',
      agent: 'researcher',
      sessionId: 'child-session-0001',
      parentMessageId: 'assistant-parent',
      status: 'running',
      elapsedMs: 0,
      inputTokens: 0,
      outputTokens: 0,
      cachedTokens: 0,
      toolCallCount: 0,
    })]);
  });

  it('completes only the latest running note with a matching structured marker', () => {
    const running = apply(
      toolStart(),
      started('researcher', 'child-session-0001'),
    );
    const malformed = reduceSubAgentNotes(running, {
      type: 'TOOL_CALL_RESULT',
      content: '{not json',
    });
    const mismatch = reduceSubAgentNotes(malformed, completed('researcher', 'another-session'));
    const done = reduceSubAgentNotes(mismatch, completed('researcher', 'child-session-0001'));

    expect(malformed).toBe(running);
    expect(mismatch).toBe(running);
    expect(done.notes[0].status).toBe('done');
  });

  it('marks unresolved rows failed when the parent run ends', () => {
    const state = apply(
      toolStart('assistant-1'),
      started('researcher', 'finished-child'),
      completed('researcher', 'finished-child'),
      toolStart('assistant-2'),
      started('reviewer', 'unfinished-child'),
      { type: 'RUN_ERROR' },
    );

    expect(state.notes.map((note) => note.status)).toEqual(['done', 'failed']);
  });

  it('correlates live metrics and terminal state by invocation id', () => {
    const state = apply(
      toolStart(),
      started('researcher', 'child-session-0001', 'inv-1'),
      progress('inv-1', 'running', 10_000, 'Research child'),
      progress('inv-1', 'done', 12_345),
    );

    expect(state.notes).toEqual([expect.objectContaining({
      id: 'live:inv-1',
      invocationId: 'inv-1',
      title: 'Research child',
      status: 'done',
      elapsedMs: 12_345,
      inputTokens: 120,
      outputTokens: 45,
      cachedTokens: 30,
      toolCallCount: 3,
    })]);
  });

  it('preserves title through terminal recovery from a durable tool result', () => {
    const state = apply(
      toolStart(),
      started('researcher', 'child-session-0001', 'inv-terminal'),
      progress('inv-terminal', 'running', 10_000, 'Terminal child'),
      {
        type: 'TOOL_CALL_RESULT',
        content: JSON.stringify({
          sub_agent_progress: {
            invocation_id: 'inv-terminal',
            agent: 'researcher',
            title: 'Terminal child',
            session_id: 'child-session-0001',
            status: 'done',
            elapsed_ms: 12_345,
            usage: { input_tokens: 120, output_tokens: 45, cached_tokens: 30 },
            tool_call_count: 3,
          },
        }),
      },
    );

    expect(state.notes.find((note) => note.invocationId === 'inv-terminal')).toEqual(expect.objectContaining({
      title: 'Terminal child',
      status: 'done',
    }));
  });

  it('does not reopen a terminal invocation after late running events', () => {
    const start = started('researcher', 'child-session-0001', 'inv-1');
    const state = apply(
      toolStart(),
      start,
      progress('inv-1', 'done', 12_345),
      progress('inv-1', 'running', 20_000),
      start,
    );

    expect(state.notes).toEqual([expect.objectContaining({
      invocationId: 'inv-1',
      status: 'done',
      elapsedMs: 12_345,
    })]);
  });

  it('keeps concurrent invocations of a reused child session distinct', () => {
    const state = apply(
      toolStart('assistant-1'),
      started('researcher', 'child-session-0001', 'inv-1'),
      toolStart('assistant-2'),
      started('researcher', 'child-session-0001', 'inv-2'),
      progress('inv-1', 'done', 1_000),
      progress('inv-2', 'running', 2_000),
    );

    expect(state.notes.map((note) => note.invocationId)).toEqual(['inv-1', 'inv-2']);
    expect(state.notes.map((note) => note.parentMessageId)).toEqual([
      'assistant-1',
      'assistant-2',
    ]);
  });

  it('is idempotent for duplicate delivery but records later reuse of one child session', () => {
    const state = apply(
      toolStart('assistant-1'),
      started('researcher', 'reused-child', 'inv-1'),
      started('researcher', 'reused-child', 'inv-1'),
      completed('researcher', 'reused-child'),
      completed('researcher', 'reused-child'),
      toolStart('assistant-2'),
      started('researcher', 'reused-child', 'inv-2'),
      completed('researcher', 'reused-child'),
    );

    expect(state.notes).toHaveLength(2);
    expect(state.notes.map((note) => ({
      parentMessageId: note.parentMessageId,
      status: note.status,
    }))).toEqual([
      { parentMessageId: 'assistant-1', status: 'done' },
      { parentMessageId: 'assistant-2', status: 'done' },
    ]);
  });

  it('keeps a restored row when its invocation reports again after a snapshot', () => {
    const state = apply(
      snapshotEvent(),
      progress('snapshot-inv-1', 'done', 12_345),
    );

    expect(state.notes).toHaveLength(2);
    expect(state.notes[0]).toMatchObject({
      id: 'snapshot:assistant-1:call-1',
      status: 'done',
      toolCallId: 'call-1',
    });
  });

  it('places a running child under its launching message after a snapshot', () => {
    const state = apply(
      snapshotEvent(),
      started('coder', 'child-coder-1', 'inv-coder-1', { tool_call_id: 'call-3-missing-result' }),
    );

    expect(state.notes).toHaveLength(3);
    expect(state.notes[2]).toMatchObject({
      id: 'live:inv-coder-1',
      status: 'running',
      agent: 'coder',
      sessionId: 'child-coder-1',
      toolCallId: 'call-3-missing-result',
      parentMessageId: 'assistant-1',
    });
  });

  it('keeps a child under its launching message when a later tool call starts first', () => {
    const state = apply(
      snapshotEvent(),
      toolStart('assistant-later'),
      started('coder', 'child-coder-1', 'inv-coder-1', { tool_call_id: 'call-3-missing-result' }),
    );

    expect(state.notes[2]).toMatchObject({
      id: 'live:inv-coder-1',
      parentMessageId: 'assistant-1',
    });
  });

  it('drops progress after a snapshot that has no launching message for it', () => {
    const state = apply(
      snapshotEvent(),
      started('coder', 'child-coder-1', 'inv-coder-1', { tool_call_id: 'call-not-in-snapshot' }),
      started('coder', 'child-coder-2', 'inv-coder-2'),
    );

    expect(state.notes).toHaveLength(2);
  });

  it("restores a failed call's child from the partial result in its output", () => {
    const state = apply({
      type: 'MESSAGES_SNAPSHOT',
      messages: [
        { id: 'assistant-1', role: 'assistant', toolCalls: [{ id: 'call-1' }] },
        {
          role: 'tool',
          toolCallId: 'call-1',
          content: JSON.stringify({
            is_error: true,
            error: 'tool server unavailable',
            partial_result: {
              session_id: 'child-1',
              sub_agent: { agent: 'researcher', session_id: 'child-1' },
            },
          }),
        },
      ],
    });

    expect(state.notes).toEqual([expect.objectContaining({
      id: 'snapshot:assistant-1:call-1',
      agent: 'researcher',
      sessionId: 'child-1',
      parentMessageId: 'assistant-1',
      status: 'failed',
    })]);
  });

  // A failed sub-agent call whose row is restored from its partial result,
  // without an invocation id.
  const restoredFailedCallSnapshot = () => ({
    type: 'MESSAGES_SNAPSHOT',
    messages: [
      { id: 'assistant-1', role: 'assistant', toolCalls: [{ id: 'call-1' }] },
      {
        role: 'tool',
        toolCallId: 'call-1',
        content: JSON.stringify({
          is_error: true,
          error: 'tool server unavailable',
          partial_result: {
            session_id: 'child-1',
            sub_agent: { agent: 'researcher', session_id: 'child-1' },
          },
        }),
      },
    ],
  });

  it('updates a restored partial-result note in place when progress arrives with the same toolCallId', () => {
    const state = apply(restoredFailedCallSnapshot());

    expect(state.notes).toHaveLength(1);
    expect(state.notes[0]).toEqual(expect.objectContaining({
      id: 'snapshot:assistant-1:call-1',
      invocationId: undefined,
      toolCallId: 'call-1',
      agent: 'researcher',
      sessionId: 'child-1',
      parentMessageId: 'assistant-1',
      status: 'failed',
    }));

    const updated = reduceSubAgentNotes(state, {
      type: 'CUSTOM',
      name: 'sub_agent_progress',
      value: {
        invocation_id: 'inv-1',
        tool_call_id: 'call-1',
        agent: 'researcher',
        title: 'Recovered sub-agent',
        session_id: 'child-1',
        status: 'failed',
        elapsed_ms: 2500,
        usage: { input_tokens: 150, output_tokens: 60, cached_tokens: 20 },
        tool_call_count: 2,
      },
    });

    expect(updated.notes).toHaveLength(1);
    expect(updated.notes[0]).toEqual(expect.objectContaining({
      id: 'snapshot:assistant-1:call-1',
      invocationId: 'inv-1',
      toolCallId: 'call-1',
      agent: 'researcher',
      title: 'Recovered sub-agent',
      sessionId: 'child-1',
      parentMessageId: 'assistant-1',
      status: 'failed',
      elapsedMs: 2500,
      inputTokens: 150,
      outputTokens: 60,
      cachedTokens: 20,
      toolCallCount: 2,
    }));

    const finalState = reduceSubAgentNotes(updated, progress('inv-1', 'done', 3500, undefined, 'child-1'));
    expect(finalState.notes).toHaveLength(1);
    expect(finalState.notes[0]).toEqual(expect.objectContaining({
      id: 'snapshot:assistant-1:call-1',
      invocationId: 'inv-1',
      sessionId: 'child-1',
      status: 'done',
      elapsedMs: 3500,
    }));
  });

  it('does not resurrect a restored failed row on late running progress with same toolCallId', () => {
    const state = apply(restoredFailedCallSnapshot());

    expect(state.notes).toHaveLength(1);
    expect(state.notes[0].status).toBe('failed');

    const updated = reduceSubAgentNotes(state, {
      type: 'CUSTOM',
      name: 'sub_agent_progress',
      value: {
        invocation_id: 'inv-1',
        tool_call_id: 'call-1',
        agent: 'researcher',
        session_id: 'child-1',
        status: 'running',
        elapsed_ms: 1000,
        usage: { input_tokens: 10, output_tokens: 5, cached_tokens: 0 },
        tool_call_count: 1,
      },
    });

    // The rejected progress leaves the restored row exactly as it was.
    expect(updated.notes).toEqual(state.notes);
  });

  it('classifies CHILD_TERMINAL to fail a running note', () => {
    const state = apply(
      snapshotEvent(),
      started('coder', 'child-coder-1', 'inv-coder-1', { tool_call_id: 'call-3-missing-result' }),
      {
        type: 'CHILD_TERMINAL',
        invocationId: 'inv-coder-1',
        status: 'failed'
      }
    );

    expect(state.notes[2]).toMatchObject({
      id: 'live:inv-coder-1',
      status: 'failed',
    });
  });
  it.each([
    {
      scenario: 'override a child-liveness failed state with progress',
      content: JSON.stringify({
        sub_agent_progress: {
          invocation_id: 'inv-coder-1',
          agent: 'coder',
          session_id: 'child-coder-1',
          status: 'done',
          elapsed_ms: 1000,
          usage: { input_tokens: 10, output_tokens: 20, cached_tokens: 0 },
          tool_call_count: 1,
        },
      }),
      expected: {
        id: 'live:inv-coder-1',
        status: 'done',
        elapsedMs: 1000,
        inputTokens: 10,
        outputTokens: 20,
      },
    },
    {
      scenario: 'mark a child-liveness failed state as done with marker',
      content: JSON.stringify({
        sub_agent: {
          agent: 'coder',
          session_id: 'child-coder-1',
          invocation_id: 'inv-coder-1',
        },
      }),
      expected: {
        id: 'live:inv-coder-1',
        status: 'done',
      },
    },
  ])('allows parent authoritative result to $scenario', ({ content, expected }) => {
    const state = apply(
      snapshotEvent(),
      started('coder', 'child-coder-1', 'inv-coder-1', { tool_call_id: 'call-3-missing-result' }),
      {
        type: 'CHILD_TERMINAL',
        invocationId: 'inv-coder-1',
        status: 'failed',
      },
      {
        type: 'TOOL_CALL_RESULT',
        toolCallId: 'call-3-missing-result',
        content,
      },
    );

    expect(state.notes[2]).toMatchObject(expected);
  });

  // A note restored from a snapshot has no start time, so its elapsed time
  // accumulates from the last report: 1.5 s reported, 2 s ago.
  function runningNoteWithoutStartTime(invocationId: string): SubAgentNotesState {
    const initial = apply(
      toolStart('parent-msg'),
      started('coder', 'child-1', invocationId, { tool_call_id: 'call-1' }),
    );
    return {
      ...initial,
      notes: [{
        ...initial.notes[0],
        startedAtMs: undefined,
        elapsedMs: 1500,
        updatedAtMs: Date.now() - 2000,
      }],
    };
  }

  it('freezes elapsedMs on CHILD_TERMINAL by accumulating localElapsed', () => {
    const terminalState = reduceSubAgentNotes(runningNoteWithoutStartTime('inv-freeze-1'), {
      type: 'CHILD_TERMINAL',
      invocationId: 'inv-freeze-1',
      status: 'done',
    });

    const frozenNote = terminalState.notes[0];
    expect(frozenNote.status).toBe('done');
    expect(frozenNote.elapsedMs).toBeGreaterThanOrEqual(3400);
  });

  it('freezes elapsedMs on CHILD_AWAITING_APPROVAL by accumulating from the last report', () => {
    const awaitingState = reduceSubAgentNotes(runningNoteWithoutStartTime('inv-hitl-2'), {
      type: 'CHILD_AWAITING_APPROVAL',
      invocationId: 'inv-hitl-2',
    });

    const note = awaitingState.notes[0];
    expect(note.status).toBe('awaiting_approval');
    expect(note.elapsedMs).toBeGreaterThanOrEqual(3400);
  });

  it('transitions note to awaiting_approval and freezes elapsedMs on CHILD_AWAITING_APPROVAL', () => {
    const initial = apply(
      toolStart('parent-msg'),
      started('coder', 'child-1', 'inv-hitl-1', { tool_call_id: 'call-1', elapsed_ms: 5_000 }),
    );

    const awaitingState = reduceSubAgentNotes(initial, {
      type: 'CHILD_AWAITING_APPROVAL',
      invocationId: 'inv-hitl-1',
    });

    const note = awaitingState.notes[0];
    expect(note.status).toBe('awaiting_approval');
    expect(note.elapsedMs).toBeGreaterThanOrEqual(4900);
  });

  function setupAwaitingNote(invocationId: string) {
    const initial = apply(
      toolStart('parent-msg'),
      started('coder', 'child-1', invocationId, { tool_call_id: 'call-1' }),
    );
    return reduceSubAgentNotes(initial, {
      type: 'CHILD_AWAITING_APPROVAL',
      invocationId,
    });
  }

  it.each([
    {
      action: { type: 'CHILD_RUNNING', invocationId: 'inv-resume-1' },
      expectedStatus: 'running',
    },
    {
      action: { type: 'CHILD_TERMINAL', invocationId: 'inv-term-hitl-1', status: 'cancelled' },
      expectedStatus: 'cancelled',
    },
  ])('transitions awaiting_approval note to $expectedStatus on $action.type', ({ action, expectedStatus }) => {
    const awaitingState = setupAwaitingNote(action.invocationId as string);
    expect(awaitingState.notes[0].status).toBe('awaiting_approval');

    const nextState = reduceSubAgentNotes(awaitingState, action);
    expect(nextState.notes[0].status).toBe(expectedStatus);
  });

  it('transitions note to cancelled on CHILD_TERMINAL with status cancelled', () => {
    const initial = apply(
      toolStart('parent-msg'),
      started('coder', 'child-1', 'inv-cancel-1', { tool_call_id: 'call-1' }),
    );

    const cancelledState = reduceSubAgentNotes(initial, {
      type: 'CHILD_TERMINAL',
      invocationId: 'inv-cancel-1',
      status: 'cancelled',
    });
    expect(cancelledState.notes[0].status).toBe('cancelled');
  });

  it('preserves startedAtMs and toolCallId when applyProgress receives update without started_at', () => {
    const startTime = 1725800000000;
    const initial = apply(
      toolStart('parent-msg'),
      started('coder', 'child-1', 'inv-prog-1', {
        tool_call_id: 'call-1',
        started_at: new Date(startTime).toISOString(),
      }),
    );

    expect(initial.notes[0].startedAtMs).toBe(startTime);
    expect(initial.notes[0].toolCallId).toBe('call-1');

    const updated = reduceSubAgentNotes(initial, {
      type: 'CUSTOM',
      name: 'sub_agent_progress',
      value: {
        agent: 'coder',
        session_id: 'child-1',
        invocation_id: 'inv-prog-1',
        status: 'running',
        elapsed_ms: 2500,
        usage: { input_tokens: 50, output_tokens: 25, cached_tokens: 10 },
        tool_call_count: 2,
      },
    });

    expect(updated.notes[0].startedAtMs).toBe(startTime);
    expect(updated.notes[0].toolCallId).toBe('call-1');
    expect(updated.notes[0].elapsedMs).toBe(2500);
  });

  it('dates a child first seen in a progress snapshot from its elapsed time', () => {
    const before = Date.now();
    const announced = apply(
      toolStart(),
      started('researcher', 'child-session-0001', 'inv-1', { elapsed_ms: 1_500 }),
    );
    const after = Date.now();

    const startedAtMs = announced.notes[0].startedAtMs;
    expect(startedAtMs).toBeGreaterThanOrEqual(before - 1_500);
    expect(startedAtMs).toBeLessThanOrEqual(after - 1_500);

    const reported = reduceSubAgentNotes(announced, progress('inv-1', 'running', 10_000));
    expect(reported.notes[0].startedAtMs).toBe(startedAtMs);
  });

  it('restores completed rows under their launching assistant messages from a snapshot', () => {
    const state = apply(snapshotEvent());

    expect(state.notes).toEqual([
      expect.objectContaining({
        id: 'snapshot:assistant-1:call-1',
        invocationId: 'snapshot-inv-1',
        title: 'Snapshot researcher',
        agent: 'researcher',
        sessionId: 'reused-child',
        parentMessageId: 'assistant-1',
        status: 'done',
        elapsedMs: 12_345,
        inputTokens: 120,
        outputTokens: 45,
        cachedTokens: 30,
        toolCallCount: 3,
      }),
      expect.objectContaining({
        id: 'snapshot:assistant-2:call-2',
        agent: 'researcher',
        sessionId: 'reused-child',
        parentMessageId: 'assistant-2',
        status: 'done',
        elapsedMs: 0,
      }),
    ]);
  });
});
