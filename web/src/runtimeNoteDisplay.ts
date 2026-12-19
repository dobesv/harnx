import type { CompactionMetadata } from './compactionMetadata';
import type { HistoryRuntimeNotesMap } from './types';

/**
 * Reserved per-message metadata key carrying a derived runtime-note label
 * inside `@assistant-ui/react-ag-ui` snapshot messages. Must never cross back
 * into SDK `agent.messages` or outbound HTTP requests.
 */
export const HARNX_DISPLAY_META_KEY = '__harnx_display';

export const DEFAULT_RUNTIME_NOTE_LABEL = 'Runtime note';

export interface HarnxDisplaySidecar {
  compactionMetadata: CompactionMetadata | null;
  hasHistoryReasoning: boolean;
  historyCoalesceKeys: ReadonlyMap<string, string>;
  historyCoalesceResultIds: ReadonlySet<string>;
  runtimeNotes: Readonly<HistoryRuntimeNotesMap>;
}

export const EMPTY_HARNX_DISPLAY_SIDECAR: HarnxDisplaySidecar = {
  compactionMetadata: null,
  hasHistoryReasoning: false,
  historyCoalesceKeys: new Map(),
  historyCoalesceResultIds: new Set(),
  runtimeNotes: Object.freeze({}),
};

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

/**
 * Return a shallow copy of `metadata` without `__harnx_display` at the top
 * level or inside `agui.messageMetadata`. Returns the original reference when
 * nothing needed removal.
 */
export function stripHarnxDisplayFromMetadata(
  metadata: unknown,
): Record<string, unknown> | undefined {
  if (!isPlainRecord(metadata)) return undefined;

  let changed = false;
  let next: Record<string, unknown> = metadata;

  if (HARNX_DISPLAY_META_KEY in metadata) {
    const { [HARNX_DISPLAY_META_KEY]: _removed, ...rest } = metadata;
    next = rest;
    changed = true;
  }

  const agui = next.agui;
  if (isPlainRecord(agui) && isPlainRecord(agui.messageMetadata)) {
    const msgMeta = agui.messageMetadata;
    if (HARNX_DISPLAY_META_KEY in msgMeta) {
      const { [HARNX_DISPLAY_META_KEY]: _removedNested, ...restMsgMeta } = msgMeta;
      const nextAgui = { ...agui, messageMetadata: restMsgMeta };
      next = changed ? { ...next, agui: nextAgui } : { ...next, agui: nextAgui };
      changed = true;
    }
  }

  if (!changed) return metadata;
  return Object.keys(next).length > 0 ? next : undefined;
}

/**
 * Strip `__harnx_display` from every message without mutating the input array
 * or message objects. Used before syncing SDK `agent.messages`.
 */
export function stripHarnxDisplayFromMessages<T extends { metadata?: unknown }>(
  messages: readonly T[],
): T[] {
  let changed = false;
  const out = messages.map((message) => {
    if (!isPlainRecord(message) || message.metadata === undefined) {
      return message;
    }
    const cleaned = stripHarnxDisplayFromMetadata(message.metadata);
    if (cleaned === message.metadata) {
      return message;
    }
    changed = true;
    if (cleaned === undefined) {
      const { metadata: _meta, ...rest } = message as T & Record<string, unknown>;
      return rest as T;
    }
    return { ...message, metadata: cleaned };
  });
  return changed ? out : [...messages];
}

/**
 * Keep only runtime-note entries that belong to `user` messages present in the
 * snapshot's own message list.
 */
export function filterRuntimeNotesForSnapshotMessages(
  runtimeNotes: Readonly<HistoryRuntimeNotesMap>,
  messages: readonly { id?: unknown; role?: unknown }[],
): HistoryRuntimeNotesMap {
  const userIds = new Set<string>();
  for (const msg of messages) {
    if (msg?.role === 'user' && typeof msg.id === 'string' && msg.id.length > 0) {
      userIds.add(msg.id);
    }
  }
  const filtered: HistoryRuntimeNotesMap = {};
  for (const [id, label] of Object.entries(runtimeNotes)) {
    if (!userIds.has(id) || typeof label !== 'string') continue;
    Object.defineProperty(filtered, id, {
      value: label.length === 0 ? DEFAULT_RUNTIME_NOTE_LABEL : label,
      enumerable: true,
      configurable: true,
      writable: true,
    });
  }
  return filtered;
}

/**
 * Return a fresh snapshot message array for downstream `@assistant-ui/react-ag-ui`
 * consumption where matching user messages carry `__harnx_display: label` and
 * all other user messages carry `__harnx_display: null` so same-ID re-imports
 * clear any prior marker. Never mutates input rows.
 */
export function decorateSnapshotMessagesWithDisplay<
  T extends { id?: unknown; role?: unknown; metadata?: unknown },
>(
  messages: readonly T[],
  runtimeNotes: Readonly<HistoryRuntimeNotesMap>,
): T[] {
  return messages.map((message) => {
    if (!isPlainRecord(message)) return message;
    const cleanedMeta =
      message.metadata !== undefined
        ? stripHarnxDisplayFromMetadata(message.metadata)
        : undefined;
    const id = typeof message.id === 'string' ? message.id : undefined;

    if (message.role === 'user') {
      const label =
        id !== undefined && Object.hasOwn(runtimeNotes, id)
          ? runtimeNotes[id]
          : null;
      return {
        ...message,
        metadata: {
          ...(cleanedMeta ?? {}),
          [HARNX_DISPLAY_META_KEY]: label,
        },
      };
    }

    if (cleanedMeta === message.metadata) {
      return message;
    }
    if (cleanedMeta === undefined) {
      const { metadata: _meta, ...rest } = message as T & Record<string, unknown>;
      return rest as T;
    }
    return { ...message, metadata: cleanedMeta };
  });
}

/** Read a committed display label from an assistant-ui `ThreadMessage`. */
export function getMessageRuntimeNoteLabel(
  message: { role?: unknown; metadata?: unknown } | undefined,
): string | null {
  if (!message || message.role !== 'user') return null;
  if (!isPlainRecord(message.metadata)) return null;
  const custom = message.metadata.custom;
  if (!isPlainRecord(custom)) return null;
  const label = custom[HARNX_DISPLAY_META_KEY];
  return typeof label === 'string' && label.length > 0 ? label : null;
}

/**
 * Resolve a runtime-note label for an archived history message using own
 * properties on `history_runtime_notes` only. Ignores non-user rows,
 * malformed maps, and non-string entries; maps empty string to `Runtime note`.
 */
export function getHistoryRuntimeNoteLabel(
  runtimeNotes: unknown,
  message: { id?: unknown; role?: unknown } | undefined,
): string | null {
  if (
    !message ||
    message.role !== 'user' ||
    typeof message.id !== 'string' ||
    message.id.length === 0
  ) {
    return null;
  }
  if (!isPlainRecord(runtimeNotes) || !Object.hasOwn(runtimeNotes, message.id)) {
    return null;
  }
  const raw = runtimeNotes[message.id];
  if (typeof raw !== 'string') return null;
  return raw.length === 0 ? DEFAULT_RUNTIME_NOTE_LABEL : raw;
}

/**
 * Split a compact runtime-note label into `{ prefix: 'Runtime note', suffix }`
 * without duplicating a leading `Runtime note` prefix.
 */
export function formatRuntimeNoteLabel(compactLabel: string): {
  prefix: string;
  suffix: string;
} {
  const raw = typeof compactLabel === 'string' ? compactLabel.trim() : '';
  if (!raw || raw === DEFAULT_RUNTIME_NOTE_LABEL) {
    return { prefix: DEFAULT_RUNTIME_NOTE_LABEL, suffix: '' };
  }
  const prefixMatch = /^Runtime note(?=$|\s|[:·])/.exec(raw);
  if (prefixMatch) {
    const rest = raw
      .slice(prefixMatch[0].length)
      .replace(/^\s*[·:]\s*/, '')
      .trim();
    return { prefix: DEFAULT_RUNTIME_NOTE_LABEL, suffix: rest };
  }
  return { prefix: DEFAULT_RUNTIME_NOTE_LABEL, suffix: raw };
}

/** Extract literal text from a ThreadMessage `content` field without parsing Markdown. */
export function extractLiteralMessageText(content: unknown): string {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  const textParts: string[] = [];
  for (const part of content) {
    if (
      part !== null &&
      typeof part === 'object' &&
      (part as { type?: unknown }).type === 'text' &&
      typeof (part as { text?: unknown }).text === 'string'
    ) {
      textParts.push((part as { text: string }).text);
    }
  }
  return textParts.join('\n');
}
