// Render-time folding of consecutive tool calls that share a coalesce key.
//
// The server tags repeatable calls (session waits, status polls) with a
// coalesce key; see "Tool call coalescing" in docs/development/web.md and
// crates/harnx-serve/docs/clients.md. The Web transcript keeps every message
// untouched and only changes what it draws: a run of two or more consecutive
// same-key calls renders as one card in place of the latest call, with a ×N
// count, and the earlier calls render nothing until the card is expanded.
//
// The grouping rule mirrors `fold_runs` in crates/harnx-core/src/coalesce.rs so
// the TUI and Web group the same rows. assistant-ui merges tool results into
// their call parts, so the only "owned" rows the Rust fold binds never appear
// here; an orphan result becomes a synthetic unkeyed call part, which is a
// boundary like it is in the Rust fold.

import { hasThinkTags, splitThinkBlocks } from './lib/thinkBlocks';

/** Coalesce keys from the two layers the server sends (design D6). */
export interface ToolCoalesceKeys {
  /** Keys from live `tool_summary.coalesce_key`, by tool call ID. */
  live: ReadonlyMap<string, string>;
  /** Keys from the latest `history_tool_coalesce` companion. */
  history: ReadonlyMap<string, string>;
  /** Call IDs with a tool result in the snapshot the companion belongs to. */
  historyResultIds: ReadonlySet<string>;
}

export const EMPTY_TOOL_COALESCE_KEYS: ToolCoalesceKeys = Object.freeze({
  live: new Map<string, string>(),
  history: new Map<string, string>(),
  historyResultIds: new Set<string>(),
});

export function withLiveCoalesceKey(
  keys: ToolCoalesceKeys,
  toolCallId: string,
  key: string,
): ToolCoalesceKeys {
  if (keys.live.get(toolCallId) === key) return keys;
  const live = new Map(keys.live);
  live.set(toolCallId, key);
  return { ...keys, live };
}

/** Replace the history layer wholesale, as every new companion does. */
export function withHistoryCoalesce(
  keys: ToolCoalesceKeys,
  history: ReadonlyMap<string, string>,
  historyResultIds: ReadonlySet<string>,
): ToolCoalesceKeys {
  return { ...keys, history, historyResultIds };
}

/**
 * A call with a result in the latest snapshot takes its key only from the
 * history layer, so a call keyed live but stored without a key stops folding.
 * Any other call (still running, or not in a snapshot yet) keeps its live key.
 */
export function lookupCoalesceKey(
  keys: ToolCoalesceKeys,
  toolCallId: string,
): string | undefined {
  if (keys.historyResultIds.has(toolCallId)) return keys.history.get(toolCallId);
  return keys.live.get(toolCallId) ?? keys.history.get(toolCallId);
}

/** How a transcript row affects grouping. */
export type FoldRow =
  | { kind: 'tool-call'; callId: string; key?: string }
  /** Invisible to grouping (reasoning, blank text). */
  | { kind: 'neutral' }
  /** Ends any open run (visible text, user messages, runtime notes). */
  | { kind: 'break' };

export interface FoldRun {
  key: string;
  /** Row indexes of the member calls, oldest first. */
  members: number[];
}

/**
 * Group consecutive same-key calls. Returns every keyed run, including runs of
 * one. An unkeyed call, a repeated call ID or a break row closes the open run.
 */
export function foldRuns(rows: readonly FoldRow[]): FoldRun[] {
  const seen = new Set<string>();
  const runs: FoldRun[] = [];
  let open = false;
  rows.forEach((row, index) => {
    if (row.kind === 'neutral') return;
    // An empty key is unkeyed, as in the Rust fold.
    if (row.kind === 'break' || !row.key || seen.has(row.callId)) {
      if (row.kind === 'tool-call') seen.add(row.callId);
      open = false;
      return;
    }
    seen.add(row.callId);
    const last = runs[runs.length - 1];
    if (open && last?.key === row.key) {
      last.members.push(index);
    } else {
      runs.push({ key: row.key, members: [index] });
      open = true;
    }
  });
  return runs;
}

// The subset of assistant-ui's ThreadMessage this module reads.
export interface FoldPart {
  type: string;
  text?: string;
  toolCallId?: string;
  toolName?: string;
  args?: unknown;
  argsText?: string;
  result?: unknown;
  isError?: boolean;
  [key: string]: unknown;
}

export interface FoldMessage {
  id: string;
  role: string;
  content: readonly FoldPart[];
  status?: unknown;
}

export interface FoldedMember {
  callId: string;
  messageId: string;
  part: FoldPart;
  /** Part status as assistant-ui would report it for this call. */
  status: unknown;
}

export interface FoldedGroup {
  key: string;
  /** Oldest first; the last member is the one the group card stands in for. */
  members: FoldedMember[];
}

export interface ThreadToolFold {
  /** Groups of two or more calls, by the call ID of their latest member. */
  groupsByLatest: ReadonlyMap<string, FoldedGroup>;
  /** Call IDs of earlier members, which render nothing on their own. */
  hidden: ReadonlySet<string>;
}

export const EMPTY_THREAD_TOOL_FOLD: ThreadToolFold = Object.freeze({
  groupsByLatest: new Map<string, FoldedGroup>(),
  hidden: new Set<string>(),
});

const COMPLETE_STATUS = Object.freeze({ type: 'complete' });

function hasVisibleText(text: string | undefined): boolean {
  if (!text?.trim()) return false;
  // Most text has no think tags; skip splitting it on every streamed delta.
  if (!hasThinkTags(text)) return true;
  return splitThinkBlocks(text).some(
    (segment) => segment.type === 'text' && segment.text.trim() !== '',
  );
}

function classifyPart(part: FoldPart, keyFor: (id: string) => string | undefined): FoldRow {
  switch (part.type) {
    case 'tool-call':
      return typeof part.toolCallId === 'string' && part.toolCallId
        ? { kind: 'tool-call', callId: part.toolCallId, key: keyFor(part.toolCallId) }
        : { kind: 'break' };
    case 'reasoning':
      return { kind: 'neutral' };
    case 'text':
      return hasVisibleText(part.text) ? { kind: 'break' } : { kind: 'neutral' };
    default:
      return { kind: 'break' };
  }
}

// Mirrors toMessagePartStatus in @assistant-ui/core for tool-call parts: a
// call with a final result and no pending interrupt or approval is complete;
// otherwise it carries its message's status.
function memberStatus(message: FoldMessage, part: FoldPart): unknown {
  const approval = part.approval as { approved?: unknown; resolution?: unknown } | undefined;
  const pendingAction =
    part.interrupt != null ||
    (approval != null && approval.approved === undefined && approval.resolution === undefined);
  if (part.result !== undefined && !pendingAction) return COMPLETE_STATUS;
  return message.status;
}

/** Fold a thread's messages for rendering. Messages themselves are unchanged. */
export function foldThreadToolCalls(
  messages: readonly FoldMessage[],
  keyFor: (toolCallId: string) => string | undefined,
): ThreadToolFold {
  const rows: FoldRow[] = [];
  const located: (FoldedMember | null)[] = [];
  let anyKeyed = false;
  for (const message of messages) {
    if (message.role !== 'assistant') {
      rows.push({ kind: 'break' });
      located.push(null);
      continue;
    }
    for (const part of message.content) {
      const row = classifyPart(part, keyFor);
      if (row.kind === 'tool-call' && row.key !== undefined) anyKeyed = true;
      rows.push(row);
      located.push(
        row.kind === 'tool-call'
          ? { callId: row.callId, messageId: message.id, part, status: memberStatus(message, part) }
          : null,
      );
    }
  }
  if (!anyKeyed) return EMPTY_THREAD_TOOL_FOLD;

  const groupsByLatest = new Map<string, FoldedGroup>();
  const hidden = new Set<string>();
  for (const run of foldRuns(rows)) {
    if (run.members.length < 2) continue;
    const members = run.members.map((index) => located[index] as FoldedMember);
    const latest = members[members.length - 1];
    groupsByLatest.set(latest.callId, { key: run.key, members });
    for (const member of members.slice(0, -1)) hidden.add(member.callId);
  }
  if (groupsByLatest.size === 0) return EMPTY_THREAD_TOOL_FOLD;
  return { groupsByLatest, hidden };
}

/**
 * True when every part of a message is a hidden folded call or blank text.
 * Text holding only a think block still counts as content: on servers
 * without history reasoning it is the message's only thinking display.
 */
export function isMessageFullyFolded(message: FoldMessage, fold: ThreadToolFold): boolean {
  if (fold.hidden.size === 0 || message.content.length === 0) return false;
  return message.content.every(
    (part) =>
      (part.type === 'tool-call' &&
        typeof part.toolCallId === 'string' &&
        fold.hidden.has(part.toolCallId)) ||
      (part.type === 'text' && !part.text?.trim()),
  );
}
