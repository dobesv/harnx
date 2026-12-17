// Mock session for tool call coalescing: three consecutive session waits
// fold into one ×3 card; after a text reply, a refused call (tool result
// without a call) splits the next two waits.
export const TOOL_COALESCE_SESSION_ID = 'session-tool-coalesce';

const WAIT_KEY = 'pytheas_session_wait:child-1';

function waitCall(id: string, assistantId: string) {
  return {
    id: assistantId,
    role: 'assistant',
    content: '',
    toolCalls: [
      {
        id,
        type: 'function',
        function: { name: 'pytheas_session_wait', arguments: '{"session_id":"child-1"}' },
      },
    ],
  };
}

function waitResult(id: string, content: string) {
  return { id: `${id}-result`, role: 'tool', toolCallId: id, toolName: 'pytheas_session_wait', content };
}

const TOOL_COALESCE_SNAPSHOT = [
  { id: 'tc-user', role: 'user', content: 'Wait for the research child to finish' },
  waitCall('wait-1', 'tc-a1'),
  waitResult('wait-1', 'pending (wait expired)'),
  waitCall('wait-2', 'tc-a2'),
  waitResult('wait-2', 'pending (wait expired)'),
  waitCall('wait-3', 'tc-a3'),
  waitResult('wait-3', 'completed'),
  { id: 'tc-a4', role: 'assistant', content: 'The child finished. Checking once more.' },
  waitCall('wait-4', 'tc-a5'),
  waitResult('wait-4', 'completed'),
  { id: 'refused-result', role: 'tool', toolCallId: 'refused-1', content: 'Tool call refused before it started' },
  waitCall('wait-5', 'tc-a6'),
  waitResult('wait-5', 'completed'),
];

export function getToolCoalesceSnapshot(session: string): any[] | null {
  return session === TOOL_COALESCE_SESSION_ID ? TOOL_COALESCE_SNAPSHOT : null;
}

/** The `history_tool_coalesce` companion for a session's snapshot. */
export function getToolCoalesceKeys(session: string): Record<string, string> {
  if (session !== TOOL_COALESCE_SESSION_ID) return {};
  return Object.fromEntries(
    ['wait-1', 'wait-2', 'wait-3', 'wait-4', 'wait-5'].map((id) => [id, WAIT_KEY]),
  );
}
