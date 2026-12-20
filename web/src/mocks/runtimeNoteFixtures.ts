import type { CompactionMetadata } from '../compactionMetadata';
import type { SessionHistoryResult } from '../types';

export const RUNTIME_NOTES_SESSION_ID = 'session-runtime-notes';
export const RUNTIME_NOTES_ONLY_ARCHIVE_SESSION_ID = 'session-runtime-notes-only-archive';

export const LONG_UNBROKEN_TOKEN = 'R'.repeat(237);

const RUNTIME_NOTES_COMPACTION: CompactionMetadata = {
  compaction_seq: 12,
  message_id: 'compaction-rn-12',
  summary: 'Earlier conversation turns were archived before this runtime-note sequence.',
  from_seq: 1,
  to_seq: 10,
  kept_count: 6,
};

const RUNTIME_NOTES_SNAPSHOT = [
  {
    id: 'compaction-rn-12',
    role: 'assistant',
    content: 'Earlier conversation turns were archived before this runtime-note sequence.',
  },
  {
    id: 'runtime-note-v1-timing-1',
    role: 'user',
    content: '[Runtime note] ⏱ v1 {"phase":"turn","elapsed_ms":1420}',
  },
  {
    id: 'user-msg-rn-1',
    role: 'user',
    content: 'Inspect the latest test run and verify runtime notes stay compact.',
  },
  {
    id: 'runtime-note-v1-subagent-1',
    role: 'user',
    content: "[Runtime note] Started sub-agent 'coder' in session child-rn-1.",
  },
  {
    id: 'runtime-note-v1-generic-1',
    role: 'user',
    content: `[Runtime note] <script>window.__harnxXss=true</script> ![alt](https://evil.example/img.png) [link](https://evil.example/click) https://evil.example/bare ${LONG_UNBROKEN_TOKEN}`,
  },
  {
    id: '00000000-0000-4000-8000-000000000099',
    role: 'user',
    content: "[Runtime note] Started sub-agent 'lookalike' in session fake-user-prompt.",
  },
  {
    id: 'assistant-rn-1',
    role: 'assistant',
    content: 'Checks completed.',
  },
];

const RUNTIME_NOTES_MAP: Record<string, string> = {
  'runtime-note-v1-timing-1': 'Timing: 1.4s',
  'runtime-note-v1-subagent-1': "Sub-agent 'coder' started (session child-rn-1)",
  'runtime-note-v1-generic-1': '',
};

const RUNTIME_NOTES_ONLY_ARCHIVE_COMPACTION: CompactionMetadata = {
  compaction_seq: 7,
  message_id: 'compaction-rn-only-7',
  summary: 'Notes-only archive anchor.',
  from_seq: 1,
  to_seq: 4,
  kept_count: 1,
};

const RUNTIME_NOTES_ONLY_ARCHIVE_SNAPSHOT = [
  {
    id: 'compaction-rn-only-7',
    role: 'assistant',
    content: 'Notes-only archive anchor.',
  },
];

export function getRuntimeNotesSnapshot(session: string): any[] | null {
  if (session === RUNTIME_NOTES_SESSION_ID) return RUNTIME_NOTES_SNAPSHOT;
  if (session === RUNTIME_NOTES_ONLY_ARCHIVE_SESSION_ID) return RUNTIME_NOTES_ONLY_ARCHIVE_SNAPSHOT;
  return null;
}

export function getRuntimeNotesMap(session: string): Record<string, string> {
  if (session === RUNTIME_NOTES_SESSION_ID) return RUNTIME_NOTES_MAP;
  return {};
}

export function getRuntimeNotesCompaction(session: string): CompactionMetadata | null {
  if (session === RUNTIME_NOTES_SESSION_ID) return RUNTIME_NOTES_COMPACTION;
  if (session === RUNTIME_NOTES_ONLY_ARCHIVE_SESSION_ID) return RUNTIME_NOTES_ONLY_ARCHIVE_COMPACTION;
  return null;
}

const ARCHIVE_PAGE_1: SessionHistoryResult = {
  history_snapshot: [
    {
      id: 'arch-rn-1',
      role: 'user',
      content: '[Runtime note] Context size: about 190,000 tokens in use, past 1× the 180,000-token notice threshold.',
    },
    {
      id: 'arch-user-lookalike',
      role: 'user',
      content: '[Runtime note] User lookalike text stays a normal message.',
    },
    {
      id: 'arch-rn-2',
      role: 'user',
      content: `[Runtime note] <img src="https://evil.example/x.png" onerror="window.__xss=1"> ${LONG_UNBROKEN_TOKEN}`,
    },
  ],
  history_reasoning: {},
  history_runtime_notes: {
    'arch-rn-1': 'Runtime note · Context ~190,000 tokens · 1× notice threshold',
    'arch-rn-2': '',
  },
  next_cursor: 'rn-archive-page-2',
  prev_cursor: null,
  earlier_compaction: null,
};

const ARCHIVE_PAGE_2: SessionHistoryResult = {
  history_snapshot: [
    {
      id: 'arch-rn-3',
      role: 'user',
      content: '[Runtime note] The user interrupted this turn before completion.',
    },
    {
      id: 'arch-assistant-1',
      role: 'assistant',
      content: 'Archived assistant follow-up.',
    },
  ],
  history_reasoning: {},
  history_runtime_notes: {
    'arch-rn-3': 'Turn interrupted; incomplete tool calls cancelled',
  },
  next_cursor: null,
  prev_cursor: 'rn-archive-page-1',
  earlier_compaction: null,
};

const NOTES_ONLY_ARCHIVE_PAGE: SessionHistoryResult = {
  history_snapshot: [
    {
      id: 'notes-only-rn-1',
      role: 'user',
      content: '[Runtime note] First archived note body.',
    },
    {
      id: 'notes-only-rn-2',
      role: 'user',
      content: '[Runtime note] Second archived note body.',
    },
  ],
  history_reasoning: {},
  history_runtime_notes: {
    'notes-only-rn-1': 'Timing: 0.9s',
    'notes-only-rn-2': 'Runtime note',
  },
  next_cursor: null,
  prev_cursor: null,
  earlier_compaction: null,
};

export function getRuntimeNotesHistoryPage(
  session: string,
  params: Record<string, unknown> | undefined,
): SessionHistoryResult | null {
  if (session === RUNTIME_NOTES_SESSION_ID) {
    if (params?.cursor === 'rn-archive-page-2') return ARCHIVE_PAGE_2;
    return ARCHIVE_PAGE_1;
  }
  if (session === RUNTIME_NOTES_ONLY_ARCHIVE_SESSION_ID) {
    return NOTES_ONLY_ARCHIVE_PAGE;
  }
  return null;
}
