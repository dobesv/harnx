import crypto from 'node:crypto';

export interface PerfWireMessage {
  id: string;
  role: 'user' | 'assistant';
  content: string;
}

export interface PerfManifest {
  totalRows: number;
  runtimeNoteCount: number;
  ordinaryNoteId: string;
  largeNoteId: string;
  largeNoteBytes: number;
  rowManifestSha256: string;
  messages: PerfWireMessage[];
  historyRuntimeNotes: Record<string, string>;
}

function buildLargeNoteBody(targetBytes = 102_400): string {
  const header =
    '[Runtime note] Context recovery payload with literal JSON {"status":"ok","url":"https://example.invalid/perf"} and **not-markdown**.\n';
  const unbroken = `token_${'x'.repeat(220)}_end`;
  const chunk =
    `line_entry: {"step":1,"note":"literal <script>noop()</script>","link":"https://example.invalid/a","token":"${unbroken}"}\n`;
  let body = header;
  while (Buffer.byteLength(body, 'utf8') < targetBytes) {
    body += chunk;
  }
  return body;
}

export function buildPerfManifest(): PerfManifest {
  const totalRows = 1000;
  const messages: PerfWireMessage[] = [];
  const historyRuntimeNotes: Record<string, string> = {};
  const ordinaryNoteId = 'runtime-note-v1-perf-ordinary';
  const largeNoteId = 'runtime-note-v1-perf-100kib';
  const largeBody = buildLargeNoteBody(102_400);

  let runtimeNoteCount = 0;

  for (let i = 0; i < totalRows; i += 1) {
    if (i % 10 === 4) {
      runtimeNoteCount += 1;
      if (i === 984) {
        messages.push({
          id: ordinaryNoteId,
          role: 'user',
          content:
            "[Runtime note] Sub-agent 'coder' finished (session child-perf-984)\nDetails: https://example.invalid/run/984 **literal**\nline 3",
        });
        historyRuntimeNotes[ordinaryNoteId] = "Sub-agent 'coder' finished (session child-perf-984)";
      } else if (i === 994) {
        messages.push({
          id: largeNoteId,
          role: 'user',
          content: largeBody,
        });
        historyRuntimeNotes[largeNoteId] = 'Context threshold notice (100KiB literal payload)';
      } else {
        const id = `runtime-note-v1-perf-${i}`;
        messages.push({
          id,
          role: 'user',
          content: `[Runtime note] Timing update #${runtimeNoteCount}: elapsed 1.${i % 9}s, remaining 18m`,
        });
        historyRuntimeNotes[id] = `Timing: 1.${i % 9}s elapsed`;
      }
      continue;
    }

    if (i % 2 === 0) {
      const hex = i.toString(16).padStart(12, '0');
      messages.push({
        id: `00000000-0000-4000-8000-${hex}`,
        role: 'user',
        content: `User turn ${i}: verify **literal** handling and \`inline_code_${i}\`.`,
      });
    } else {
      messages.push({
        id: `assistant-perf-${i}`,
        role: 'assistant',
        content: `Assistant response ${i} with **bold** and \`symbol_${i}\`.\n\n- Check item ${i}`,
      });
    }
  }

  const largeNoteBytes = Buffer.byteLength(largeBody, 'utf8');
  const rowManifestSha256 = crypto
    .createHash('sha256')
    .update(
      JSON.stringify({
        totalRows: messages.length,
        runtimeNoteCount,
        ordinaryNoteId,
        largeNoteId,
        largeNoteBytes,
        messages,
      }),
    )
    .digest('hex');

  return {
    totalRows: messages.length,
    runtimeNoteCount,
    ordinaryNoteId,
    largeNoteId,
    largeNoteBytes,
    rowManifestSha256,
    messages,
    historyRuntimeNotes,
  };
}

export function getPerfSnapshotUnitOrder(mode: 'baseline' | 'candidate'): string[] {
  if (mode === 'baseline') {
    // Matches base 0fbba17d6 crates/harnx-serve/src/transcript_snapshot.rs:
    // session_compaction precedes MESSAGES_SNAPSHOT, followed by reasoning & tool_coalesce.
    return [
      'CUSTOM:session_compaction',
      'MESSAGES_SNAPSHOT',
      'CUSTOM:history_reasoning',
      'CUSTOM:history_tool_coalesce',
      'RUN_FINISHED',
    ];
  }
  return [
    'CUSTOM:history_snapshot_start',
    'MESSAGES_SNAPSHOT',
    'CUSTOM:session_compaction',
    'CUSTOM:history_reasoning',
    'CUSTOM:history_tool_coalesce',
    'CUSTOM:history_runtime_notes',
    'RUN_FINISHED',
  ];
}

export function buildPerfSnapshotUnitSse(
  mode: 'baseline' | 'candidate',
  manifest: PerfManifest,
  threadId = 'perf-session',
  runId = 'run-perf-1',
): string {
  const events: Array<Record<string, unknown>> = [];

  if (mode === 'baseline') {
    events.push({
      type: 'CUSTOM',
      name: 'session_compaction',
      value: { compaction: null },
    });
    events.push({
      type: 'MESSAGES_SNAPSHOT',
      messages: manifest.messages,
    });
    events.push({
      type: 'CUSTOM',
      name: 'history_reasoning',
      value: {},
    });
    events.push({
      type: 'CUSTOM',
      name: 'history_tool_coalesce',
      value: {},
    });
  } else {
    events.push({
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
    events.push({
      type: 'MESSAGES_SNAPSHOT',
      messages: manifest.messages,
    });
    events.push({
      type: 'CUSTOM',
      name: 'session_compaction',
      value: { compaction: null },
    });
    events.push({
      type: 'CUSTOM',
      name: 'history_reasoning',
      value: {},
    });
    events.push({
      type: 'CUSTOM',
      name: 'history_tool_coalesce',
      value: {},
    });
    events.push({
      type: 'CUSTOM',
      name: 'history_runtime_notes',
      value: manifest.historyRuntimeNotes,
    });
  }

  events.push({
    type: 'RUN_FINISHED',
    threadId,
    runId,
  });

  return events.map((ev) => `data: ${JSON.stringify(ev)}\n\n`).join('');
}
