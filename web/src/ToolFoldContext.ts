import { createContext, useCallback, useContext, useMemo, useState } from 'react';
import type { ThreadMessage } from '@assistant-ui/react';
import { useAgUiDisplayExtras } from '@assistant-ui/react-ag-ui';
import { agUiMessageId } from './agUiMessageId';
import type { HarnxDisplaySidecar } from './runtimeNoteDisplay';
import { UsageContext } from './UsageContext';
import {
  EMPTY_THREAD_TOOL_FOLD,
  EMPTY_TOOL_COALESCE_KEYS,
  foldThreadToolCalls,
  lookupCoalesceKey,
  type FoldMessage,
  type ThreadToolFold,
  type ToolCoalesceKeys,
} from './toolCoalescing';

/** The current thread's tool-call fold, computed once per render of the thread. */
export const ToolFoldContext = createContext<ThreadToolFold>(EMPTY_THREAD_TOOL_FOLD);

/** Fold the thread's tool calls with the session's coalesce keys. */
export function useThreadToolFold(messages: readonly ThreadMessage[] | undefined): ThreadToolFold {
  const displayExtras = useAgUiDisplayExtras<HarnxDisplaySidecar>();
  const usageCoalesceKeys = useContext(UsageContext).coalesceKeys ?? EMPTY_TOOL_COALESCE_KEYS;
  const coalesceKeys: ToolCoalesceKeys = useMemo(
    () =>
      displayExtras !== undefined
        ? {
            live: usageCoalesceKeys.live,
            history: displayExtras.historyCoalesceKeys,
            historyResultIds: displayExtras.historyCoalesceResultIds,
          }
        : usageCoalesceKeys,
    [displayExtras, usageCoalesceKeys],
  );
  return useMemo(() => {
    if (!messages?.length) return EMPTY_THREAD_TOOL_FOLD;
    // Nothing keyed means nothing folds; skip walking the thread, which
    // otherwise reruns on every streamed text delta.
    if (coalesceKeys.live.size === 0 && coalesceKeys.history.size === 0) {
      return EMPTY_THREAD_TOOL_FOLD;
    }
    const foldMessages: FoldMessage[] = messages.map((message) => ({
      id: agUiMessageId(message),
      role: message.role,
      content: (message.content ?? []) as unknown as FoldMessage['content'],
      status: 'status' in message ? message.status : undefined,
    }));
    return foldThreadToolCalls(foldMessages, (id) => lookupCoalesceKey(coalesceKeys, id));
  }, [messages, coalesceKeys]);
}

/**
 * Which folded runs are expanded, by run ID (the call ID of the run's first
 * member). The card for a run moves to each new latest call, so the state is
 * kept above the cards to survive that remount.
 */
export interface ToolGroupExpansion {
  isExpanded: (runId: string) => boolean;
  setExpanded: (runId: string, expanded: boolean) => void;
}

export const ToolGroupExpansionContext = createContext<ToolGroupExpansion | null>(null);

export function useToolGroupExpansionState(): ToolGroupExpansion {
  const [expanded, setExpandedRuns] = useState<ReadonlySet<string>>(() => new Set());
  const setExpanded = useCallback((runId: string, open: boolean) => {
    setExpandedRuns((current) => {
      if (current.has(runId) === open) return current;
      const next = new Set(current);
      if (open) next.add(runId);
      else next.delete(runId);
      return next;
    });
  }, []);
  return useMemo(
    () => ({ isExpanded: (runId: string) => expanded.has(runId), setExpanded }),
    [expanded, setExpanded],
  );
}
