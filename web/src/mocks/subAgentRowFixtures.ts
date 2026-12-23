// Mock session for sub-agent rows: one finished, one running and one awaiting
// approval, with the agent names, UUID session ids and token counts that real
// delegations have, so their rows are as wide as in practice.
const SUB_AGENT_ROWS_SESSION_ID = 'session-sub-agent-rows';

interface Row {
  agent: string;
  session_id: string;
  status: 'done' | 'running';
  title: string;
  /** A running row with a pending interaction shows as awaiting approval. */
  needsApproval?: boolean;
}

const ROWS: Row[] = [
  {
    agent: 'pantheon/hephaestus',
    session_id: '0198f3a2-7c41-7d0e-9b52-3f6a1c8e4d70',
    status: 'done',
    title: 'Trace where the session list drops its cursor',
  },
  {
    agent: 'pantheon/rhadamanthus',
    session_id: '0198f3a4-15be-7a93-8c07-d2e95b60f1a8',
    status: 'running',
    title: 'Fix the pagination cursor and add a regression test for it',
  },
  {
    agent: 'pantheon/aristarchus',
    session_id: '0198f3a5-e9d8-7b26-a4f1-60c37d9b82e5',
    status: 'running',
    needsApproval: true,
    title: 'Review the pagination change',
  },
];

function pendingInteraction(row: Row, index: number) {
  return {
    kind: 'legacy_approval',
    agent: row.agent,
    session_id: row.session_id,
    tool_name: 'bash_exec',
    message: 'Run git push --force-with-lease origin fix/pagination-cursor?',
    pending_count: 1,
    request: {
      invocation_id: `rows-child-invocation-${index}`,
      tool_round_seq: 1,
      request_seq: 1,
      tool_call_id: `rows-child-call-${index}`,
    },
  };
}

function progress({ needsApproval, ...row }: Row, index: number) {
  return {
    ...row,
    invocation_id: `rows-invocation-${index}`,
    tool_call_id: `rows-call-${index}`,
    elapsed_ms: 754_000,
    usage: { input_tokens: 1_284_310, output_tokens: 45_872, cached_tokens: 1_103_554 },
    tool_call_count: 87,
    ...(needsApproval
      ? { pending_interaction: pendingInteraction(row, index) }
      : {}),
  };
}

const SUB_AGENT_ROWS_SNAPSHOT = [
  { id: 'rows-user', role: 'user', content: 'Fix the pagination bug' },
  ...ROWS.flatMap((row, index) => [
    {
      id: `rows-assistant-${index}`,
      role: 'assistant',
      content: '',
      toolCalls: [{
        id: `rows-call-${index}`,
        type: 'function',
        function: { name: 'agent_session_prompt', arguments: '{"message":"Work on pagination"}' },
      }],
    },
    ...(row.status === 'done'
      ? [{
          id: `rows-result-${index}`,
          role: 'tool',
          toolCallId: `rows-call-${index}`,
          content: JSON.stringify({ session_id: row.session_id, sub_agent_progress: progress(row, index) }),
        }]
      : []),
  ]),
];

const LIVE_PROGRESS = ROWS.flatMap((row, index) => (
  row.status === 'done' ? [] : [{ name: 'sub_agent_progress', value: progress(row, index) }]
));

/**
 * The parent and its live children, whose runs stay open. The parent's run
 * ending fails its unfinished rows, and a child's run ending finishes its row.
 */
export const SUB_AGENT_ROWS_ACTIVE_SESSION_IDS = [
  SUB_AGENT_ROWS_SESSION_ID,
  ...ROWS.filter((row) => row.status !== 'done').map((row) => row.session_id),
];

export function getSubAgentRowsSnapshot(session: string): any[] | null {
  return session === SUB_AGENT_ROWS_SESSION_ID ? SUB_AGENT_ROWS_SNAPSHOT : null;
}

/** Progress events for the live children, sent after the snapshot. */
export function getSubAgentRowsProgress(session: string): any[] {
  return session === SUB_AGENT_ROWS_SESSION_ID ? LIVE_PROGRESS : [];
}
