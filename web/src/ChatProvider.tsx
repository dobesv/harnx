import { CancellationContext } from './CancellationContext';
import { useCancellation } from './useCancellation';
import { CompactionContext, compactionAfterRunTerminal, type CompactionPhase } from './CompactionContext';
import { CompactionMetadataContext } from './CompactionMetadataContext';
import type { CompactionMetadata } from './compactionMetadata';
import React, { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { AssistantRuntimeProvider } from '@assistant-ui/react';
import type { AttachmentAdapter } from '@assistant-ui/react';
import { useAgUiRuntime, registerAgUiSnapshotExtras, unregisterAgUiSnapshotExtras, markAgUiRunObserveOnly, markAgUiSnapshotAborted } from '@assistant-ui/react-ag-ui';
import { HttpAgent } from '@ag-ui/client';
import type { AgentStateMutation, AgentSubscriber, Message } from '@ag-ui/client';
import { PendingContext, type HydratedPendingApproval } from './PendingContext';
import {
  INITIAL_ERROR_BANNER_STATE,
  isRunOutputStartEvent,
  reduceErrorBanner,
  selectVisibleError,
} from './errorBannerState';
import { UsageContext, type UsageData } from './UsageContext';
import { EMPTY_TOOL_COALESCE_KEYS, withHistoryCoalesce, withLiveCoalesceKey, type ToolCoalesceKeys } from './toolCoalescing';
import { uploadAttachment } from './api';
import { RuntimeSessionSubscriber } from './RuntimeSessionSubscriber';
import {
  handleHarnxCustomEvent,
  NAVIGATION_CONTROL_EVENTS,
  parseHistoryReasoning,
  parseHistoryRuntimeNotes,
  parseHistorySnapshotStart,
  parseHistoryToolCoalesce,
  parseSessionCompactionValue,
  type HistoryReasoningMap,
  type HistoryRuntimeNotesMap,
  type MessageAttachmentMeta,
  type CompactionOutcome,
  type PendingInteraction,
  type SessionNotice,
} from './harnxCustomEvents';
import {
  decorateSnapshotMessagesWithDisplay,
  filterRuntimeNotesForSnapshotMessages,
  stripHarnxDisplayFromMessages,
  type HarnxDisplaySidecar,
} from './runtimeNoteDisplay';
import { SubAgentNotesContext } from './SubAgentNotesContext';
import { INITIAL_SUB_AGENT_NOTES_STATE, reduceSubAgentNotes } from './subAgentNotes';
import { SessionNavigationContext } from './SessionNavigationContext';
import { MessageAttachmentsContext } from './MessageAttachmentsContext';
import { reduceMessageAttachments } from './messageAttachments';
import { reduceToolUpdates, type ToolUpdatesState, type ToolCallUpdatePatch } from './toolUpdates';
import { A2uiSurfacesContext } from './a2ui/A2uiSurfacesContext';
import {
  reduceSurfaces,
  type A2uiSurfacesState,
  type A2uiSurfaceEvent,
  type A2uiSurfaceResolution,
} from './a2ui/surfaceState';
import { isAbortError, observedFetch } from './httpClient';
import { connection } from './connection';
import { formatUnchangedReason } from './compactionApi';
import { HistoryReasoningSupportContext } from './historyReasoningSupport';

export interface ChatProviderProps {
  agentName: string;
  sessionId: string;
  isFreshSession: boolean;
  onHandoff?: (agent: string, sessionId: string) => void;
  onOpenSubAgent: (agent: string, sessionId: string) => void;
  onNavigateSession?: (agent: string, sessionId: string) => void;
  onReadUpdated?: () => void;
  children: React.ReactNode;
}

const EMPTY_STATE = {};

export interface AttachmentPart {
  type: string;
  image?: string;
  data?: string;
  mimeType?: string;
  filename?: string;
}

export interface Attachment {
  type?: string;
  name?: string;
  content?: AttachmentPart[];
}

type MessagePart =
  | { type: 'image'; image: string; filename?: string }
  | { type: 'file'; data: string; mimeType: string; filename?: string };

// eslint-disable-next-line react-refresh/only-export-components
export function attachmentToMessageParts(attachment: Attachment): MessagePart[] {
  if (!attachment.content || attachment.content.length === 0) return [];

  return attachment.content.flatMap((part) => {
    if (part.type === 'image' && typeof part.image === 'string') {
      return [{ type: 'image', image: part.image, filename: attachment.name ?? part.filename } as MessagePart];
    }

    if (part.type === 'file' && typeof part.data === 'string' && typeof part.mimeType === 'string') {
      return [{ type: 'file', data: part.data, mimeType: part.mimeType, filename: attachment.name ?? part.filename } as MessagePart];
    }

    return [];
  });
}

// Pass assistant-ui messages through to the AG-UI RunAgentInput, folding any
// uploaded attachments (cid: refs) into the user message content parts. We do NOT
// flatten multi-part content — that would drop attachments and rich content.
// eslint-disable-next-line react-refresh/only-export-components
export function toAgUiMessages(messages: readonly Message[]): Message[] {
  return stripHarnxDisplayFromMessages(messages)
    .filter((message) => message.role !== 'activity')
    .map((message) => {
      if (message.role !== 'user') return message;

      const userMessage = message as Message & { attachments?: Attachment[] };
      const attachmentParts = (userMessage.attachments ?? []).flatMap(attachmentToMessageParts);
      if (attachmentParts.length === 0) return message;

      const content = Array.isArray(message.content)
        ? [...message.content, ...attachmentParts]
        : typeof message.content === 'string'
          ? [{ type: 'text', text: message.content }, ...attachmentParts]
          : message.content == null
            ? attachmentParts
            : message.content;
      return { ...message, content } as any;
    });
}

// eslint-disable-next-line react-refresh/only-export-components
export function augmentSnapshotMessagesWithReasoning(
  messages: readonly unknown[],
  reasoningMap: HistoryReasoningMap,
): unknown[] {
  if (Object.keys(reasoningMap).length === 0) {
    return [...messages];
  }
  const nextMessages: unknown[] = [];
  for (const rawMessage of messages) {
    if (
      rawMessage !== null &&
      typeof rawMessage === 'object' &&
      (rawMessage as Record<string, unknown>).role === 'assistant'
    ) {
      const msgId = (rawMessage as Record<string, unknown>).id;
      if (typeof msgId === 'string' && msgId.trim().length > 0 && Object.hasOwn(reasoningMap, msgId)) {
        const thoughts = reasoningMap[msgId];
        if (Array.isArray(thoughts)) {
          thoughts.forEach((thought, idx) => {
            if (typeof thought === 'string' && thought.trim().length > 0) {
              nextMessages.push({
                id: `${msgId}:reasoning-${idx}`,
                role: 'reasoning',
                content: thought,
              });
            }
          });
        }
      }
    }
    nextMessages.push(rawMessage);
  }
  return nextMessages;
}

function augmentSnapshotPayloadWithReasoning(
  payload: AgUiSnapshotPayload,
  reasoningMap: HistoryReasoningMap,
): AgUiSnapshotPayload {
  const messages = payload?.event?.messages;
  if (!Array.isArray(messages) || Object.keys(reasoningMap).length === 0) {
    return payload;
  }
  const nextMessages = augmentSnapshotMessagesWithReasoning(messages, reasoningMap);
  if (nextMessages.length === messages.length) {
    return payload;
  }
  return {
    ...payload,
    event: {
      ...payload.event,
      messages: nextMessages as Message[],
    },
  };
}

export interface HarnxHttpAgentOptions {
  url: string;
  onStatus: (text: string | null) => void;
  onRunFailed: (message: string) => void;
  /** Called for server-originated run errors (`RUN_ERROR`). Falls back to onRunFailed. */
  onServerRunError?: (message: string) => void;
  /** Called for `session_history_warning` events. Falls back to onRunFailed. */
  onHistoryWarning?: (message: string) => void;
  /** Called when a stream emits RUN_STARTED. */
  onRunStarted?: () => void;
  /** Called when a run starts emitting assistant text, reasoning, or tool-call output. */
  onRunOutputStart?: () => void;
  onUsage: (usage: UsageData) => void;
  onToolSummary: (id: string, summary: string) => void;
  onHandoff?: (agent: string, sessionId: string) => void;
  onSubAgentEvent: (event: unknown) => void;
  onHitlPendingApproval?: (toolCallId: string, summary: string) => void;
  onPendingInteraction?: (interaction: PendingInteraction | null) => void;
  onA2uiSurface?: (surface: A2uiSurfaceEvent) => void;
  onMessageAttachments?: (messageId: string, attachments: MessageAttachmentMeta[]) => void;
  onCompactingStarted?: (compactionId?: string) => void;
  onCompactingCompleted?: (outcome: CompactionOutcome, compactionId?: string) => void;
  onCompactingFailed?: (error: string, compactionId?: string) => void;
  onSessionCompaction?: (compaction: CompactionMetadata | null) => void;
  onToolUpdate?: (patch: import('./toolUpdates').ToolCallUpdatePatch) => void;
  onHistoryReasoning?: (reasoning: HistoryReasoningMap) => void;
  /** A live tool_summary carried a coalesce key for this call. */
  onToolCoalesceKey?: (toolCallId: string, key: string) => void;
  /**
   * A history_tool_coalesce companion arrived. `resultIds` holds the call IDs
   * with a tool result in the snapshot it belongs to (design D6 precedence).
   */
  onHistoryToolCoalesce?: (keys: Map<string, string>, resultIds: Set<string>) => void;
  onRunTerminal?: () => void;
  onTurnInterrupted?: () => void;
  onNotice?: (notice: SessionNotice) => void;
  isForeground?: boolean;
}

type AgUiSnapshotPayload = Parameters<NonNullable<AgentSubscriber['onMessagesSnapshotEvent']>>[0];

function isSameOriginUrl(url: string): boolean {
  if (typeof window === 'undefined' || !window.location?.origin) {
    return url.startsWith('/') && !url.startsWith('//');
  }
  try {
    return new URL(url, window.location.href).origin === window.location.origin;
  } catch {
    return false;
  }
}

const TRANSPORT_ERROR_PATTERN =
  /Failed to fetch|NetworkError|net::ERR_|connection refused|connection reset|socket|HTTP 5\d\d/i;

function isBenignRunAbort(error: unknown, message: string): boolean {
  return isAbortError(error) || isAbortError(message);
}

// Classifies a run failure as a transport (network) problem. Only drives the
// connection.noteTransientTrouble() telemetry signal — not user-facing error
// display or RUN_ERROR emission — so matching the pattern against both the
// Error and the bare message string is intentional and harmless.
function isTransportFailure(error: unknown, message: string): boolean {
  if (error instanceof TypeError) return true;
  if (error instanceof Error && TRANSPORT_ERROR_PATTERN.test(error.message)) return true;
  return TRANSPORT_ERROR_PATTERN.test(message);
}

const MAX_NOTICES = 5;

// A hook that keeps failing within one turn repeats the same text.
function withNotice(notices: SessionNotice[], notice: SessionNotice): SessionNotice[] {
  if (notices.some((n) => n.level === notice.level && n.message === notice.message)) {
    return notices;
  }
  return [...notices, notice].slice(-MAX_NOTICES);
}

const SNAPSHOT_REASONING_FLUSH_MS = 50;
const SNAPSHOT_UNIT_TIMEOUT_MS = 10_000;

function snapshotToolResultIds(messages: unknown): Set<string> {
  const ids = new Set<string>();
  if (!Array.isArray(messages)) return ids;
  for (const message of messages) {
    if (message && typeof message === 'object' && message.role === 'tool') {
      const id = (message as { toolCallId?: unknown }).toolCallId;
      if (typeof id === 'string' && id) ids.add(id);
    }
  }
  return ids;
}

type ExplicitSnapshotUnit = {
  companions: string[];
  nextCompanionIndex: number;
  snapshotOnEventPayload: any | null;
  snapshotPayload: AgUiSnapshotPayload | null;
  snapshotResultIds: Set<string>;
  hasValidSessionCompaction: boolean;
  compactionMetadata: CompactionMetadata | null;
  hasValidHistoryReasoning: boolean;
  reasoningMap: HistoryReasoningMap;
  hasValidHistoryCoalesce: boolean;
  historyCoalesceKeys: Map<string, string>;
  historyCoalesceResultIds: Set<string>;
  runtimeNotes: HistoryRuntimeNotesMap;
  watchdogTimer: ReturnType<typeof setTimeout> | undefined;
};

// eslint-disable-next-line react-refresh/only-export-components
export class HarnxHttpAgent extends HttpAgent {
  private readonly agentUrl: string;
  private readonly agentHeaders: Record<string, string>;
  private readonly onStatus: (text: string | null) => void;
  private readonly onRunFailedCb: (message: string) => void;
  private readonly onServerRunErrorCb: (message: string) => void;
  private readonly onHistoryWarningCb: (message: string) => void;
  private readonly onRunStartedCb?: () => void;
  private readonly onRunOutputStartCb?: () => void;
  private readonly onUsageCb: (usage: UsageData) => void;
  private readonly onToolSummaryCb: (id: string, summary: string) => void;
  private readonly onHandoff?: (agent: string, sessionId: string) => void;
  private readonly onSubAgentEvent: (event: unknown) => void;
  private readonly onHitlPendingApproval?: (toolCallId: string, summary: string) => void;
  private readonly onPendingInteractionCb?: (interaction: PendingInteraction | null) => void;
  private readonly onA2uiSurfaceCb?: (surface: A2uiSurfaceEvent) => void;
  private readonly onMessageAttachments?: (messageId: string, attachments: MessageAttachmentMeta[]) => void;
  private readonly onCompactingStarted?: (compactionId?: string) => void;
  private readonly onCompactingCompleted?: (outcome: CompactionOutcome, compactionId?: string) => void;
  private readonly onCompactingFailed?: (error: string, compactionId?: string) => void;
  private readonly onSessionCompaction?: (compaction: CompactionMetadata | null) => void;
  private readonly onToolUpdate?: (patch: import('./toolUpdates').ToolCallUpdatePatch) => void;
  private readonly onHistoryReasoning?: (reasoning: HistoryReasoningMap) => void;
  private readonly onToolCoalesceKey?: (toolCallId: string, key: string) => void;
  private readonly onHistoryToolCoalesceCb?: (keys: Map<string, string>, resultIds: Set<string>) => void;
  // Call IDs with a tool result in the latest MESSAGES_SNAPSHOT. The
  // history_tool_coalesce companion that follows the snapshot applies them.
  private snapshotResultIds = new Set<string>();
  private readonly onRunTerminalCb?: () => void;
  private readonly onTurnInterruptedCb?: () => void;
  private readonly onNotice?: (notice: SessionNotice) => void;
  private readonly isForeground: boolean;
  private handoffBoundarySeq?: number;
  private explicitTransactionCount = 0;
  private recovering = false;
  private recoveryExhausted = false;
  private activeRunAbortController: AbortController | null = null;
  private committedCompactionMetadata: CompactionMetadata | null = null;
  private committedHasHistoryReasoning = false;
  private committedHistoryCoalesceKeys = new Map<string, string>();
  private committedHistoryCoalesceResultIds = new Set<string>();

  constructor(options: HarnxHttpAgentOptions) {
    const headers: Record<string, string> = isSameOriginUrl(options.url)
      ? {
          'x-harnx-snapshot-features': 'history-reasoning, tool-coalesce, runtime-notes',
        }
      : {};
    super({
      url: options.url,
      fetch: observedFetch,
      ...(Object.keys(headers).length > 0 ? { headers } : {}),
    });
    this.agentUrl = options.url;
    this.agentHeaders = headers;
    this.onStatus = options.onStatus;
    this.onRunFailedCb = options.onRunFailed;
    this.onServerRunErrorCb = options.onServerRunError ?? options.onRunFailed;
    this.onHistoryWarningCb = options.onHistoryWarning ?? options.onRunFailed;
    this.onRunStartedCb = options.onRunStarted;
    this.onRunOutputStartCb = options.onRunOutputStart;
    this.onUsageCb = options.onUsage;
    this.onToolSummaryCb = options.onToolSummary;
    this.onHandoff = options.onHandoff;
    this.onSubAgentEvent = options.onSubAgentEvent;
    this.onHitlPendingApproval = options.onHitlPendingApproval;
    this.onPendingInteractionCb = options.onPendingInteraction;
    this.onA2uiSurfaceCb = options.onA2uiSurface;
    this.onMessageAttachments = options.onMessageAttachments;
    this.onCompactingStarted = options.onCompactingStarted;
    this.onCompactingCompleted = options.onCompactingCompleted;
    this.onCompactingFailed = options.onCompactingFailed;
    this.onSessionCompaction = options.onSessionCompaction;
    this.onToolUpdate = options.onToolUpdate;
    this.onHistoryReasoning = options.onHistoryReasoning;
    this.onToolCoalesceKey = options.onToolCoalesceKey;
    this.onHistoryToolCoalesceCb = options.onHistoryToolCoalesce;
    this.onRunTerminalCb = options.onRunTerminal;
    this.onTurnInterruptedCb = options.onTurnInterrupted;
    this.onNotice = options.onNotice;
    this.isForeground = options.isForeground !== false;
  }

  private readonly syncStateListeners = new Set<() => void>();

  public isSyncBlocked(): boolean {
    return this.explicitTransactionCount > 0 || this.recovering || this.recoveryExhausted;
  }

  public isSyncExhausted(): boolean {
    return this.recoveryExhausted;
  }

  public subscribeSyncState(listener: () => void): () => void {
    this.syncStateListeners.add(listener);
    return () => {
      this.syncStateListeners.delete(listener);
    };
  }

  private notifySyncState(): void {
    for (const listener of [...this.syncStateListeners]) {
      listener();
    }
  }

  public abortActiveRuns(): void {
    this.activeRunAbortController?.abort();
  }

  override abortRun(): void {
    this.activeRunAbortController?.abort();
    super.abortRun();
  }

  private handleCustomEvent(name: string, value: unknown) {
    handleHarnxCustomEvent(name, value, {
      onStatus: this.onStatus,
      onRunFailed: this.onRunFailedCb,
      onHistoryWarning: this.onHistoryWarningCb,
      onUsage: this.onUsageCb,
      onToolSummary: this.onToolSummaryCb,
      onAttachBoundary: (seq: number) => {
        this.handoffBoundarySeq = Math.max(this.handoffBoundarySeq ?? 0, seq);
      },
      onHandoff: (agent: string, sessionId: string, afterSeq: number) => {
        if (this.handoffBoundarySeq !== undefined && afterSeq > this.handoffBoundarySeq) {
          this.handoffBoundarySeq = afterSeq;
          this.onHandoff?.(agent, sessionId);
        }
      },
      onHitlPendingApproval: this.onHitlPendingApproval,
      onPendingInteraction: this.onPendingInteractionCb,
      onA2uiSurface: this.onA2uiSurfaceCb,
      onMessageAttachments: this.onMessageAttachments,
      onCompactingStarted: this.onCompactingStarted,
      onCompactingCompleted: this.onCompactingCompleted,
      onCompactingFailed: this.onCompactingFailed,
      onSessionCompaction: (metadata) => {
        this.committedCompactionMetadata = metadata;
        this.onSessionCompaction?.(metadata);
      },
      onToolUpdate: this.onToolUpdate,
      onHistoryReasoning: (reasoning) => {
        this.committedHasHistoryReasoning = true;
        this.onHistoryReasoning?.(reasoning);
      },
      onToolCoalesceKey: this.onToolCoalesceKey,
      onHistoryToolCoalesce: (keys) => {
        const resultIds = new Set(this.snapshotResultIds);
        this.committedHistoryCoalesceKeys = keys;
        this.committedHistoryCoalesceResultIds = resultIds;
        this.onHistoryToolCoalesceCb?.(keys, resultIds);
      },
      onTurnInterrupted: () => {
        this.onTurnInterruptedCb?.();
        this.onRunTerminalCb?.();
      },
      onNotice: this.onNotice,
      isForeground: this.isForeground,
    });
  }

  private handleTerminalEvent(event: any) {
    this.onRunTerminalCb?.();
    if (event?.type === 'RUN_ERROR') {
      // Server RUN_ERROR is distinct from client request/stream failures so
      // idle attaches do not clear it. Preserve the server's diagnostic text.
      this.onServerRunErrorCb(event.message || 'Failed to send message');
    }
  }

  private handleAgentEvent(event: any) {
    this.onSubAgentEvent(event);
    if (event?.type === 'RUN_STARTED') {
      this.onRunStartedCb?.();
    } else if (isRunOutputStartEvent(event?.type)) {
      this.onRunOutputStartCb?.();
    } else if (event?.type === 'MESSAGES_SNAPSHOT') {
      this.snapshotResultIds = snapshotToolResultIds(event.messages);
    } else if (event?.type === 'CUSTOM') {
      this.handleCustomEvent(event.name, event.value);
    } else if (event?.type === 'RUN_FINISHED' || event?.type === 'RUN_ERROR') {
      this.handleTerminalEvent(event);
    }
  }

  private handleRunFailure(
    message: string,
    error?: unknown,
    options?: { emitSyntheticRunError?: boolean },
  ) {
    if (isBenignRunAbort(error, message)) {
      return;
    }
    if (options?.emitSyntheticRunError ?? this.isForeground) {
      this.onSubAgentEvent({ type: 'RUN_ERROR' });
    }
    this.onRunTerminalCb?.();
    this.onRunFailedCb(message || 'Failed to send message');

    if (isTransportFailure(error, message)) {
      connection.noteTransientTrouble();
    }
  }

  // Navigation control events are handled via onEvent (see handleAgentEvent) and
  // must not reach the assistant-ui runtime, which would synthesize phantom
  // transcript rows for them. Every other CUSTOM event forwards downstream.
  private forwardsCustomEvent(name: unknown): boolean {
    return (
      typeof name !== 'string' ||
      !(NAVIGATION_CONTROL_EVENTS as readonly string[]).includes(name)
    );
  }

  private createSnapshotCoordinator(options: {
    subscriber?: AgentSubscriber;
    isRecovery: boolean;
    outerSignal?: AbortSignal;
    abortSignal?: AbortSignal;
    onTriggerFailure: (reason: string, cause?: unknown) => void;
    onCommitExplicitUnit: (unit: ExplicitSnapshotUnit, rawMessages: Message[]) => void;
    onLegacySnapshotCommitted?: (messages: Message[] | undefined) => void;
    onSyncAgentMessages: (messages: Message[]) => void;
    onPrimaryRunFailed?: (error: Error) => void;
    onRecoveryRunFailed?: (error: Error) => void;
    onServerRunError?: (event: unknown, options?: { alreadyHandledByAgentEvent?: boolean }) => void;
    suppressLifecycleAfterPrimaryRunError?: boolean;
  }): {
    subscriber: AgentSubscriber;
    cleanup: () => void;
    invalidate: () => void;
    hasOpenUnit: () => boolean;
  } {
    const {
      subscriber,
      isRecovery,
      outerSignal,
      abortSignal,
      onTriggerFailure,
      onCommitExplicitUnit,
      onLegacySnapshotCommitted,
      onSyncAgentMessages,
      onPrimaryRunFailed,
      onRecoveryRunFailed,
      onServerRunError,
      suppressLifecycleAfterPrimaryRunError = false,
    } = options;

    let invalidated = false;
    let unit: ExplicitSnapshotUnit | null = null;
    let committingUnit: ExplicitSnapshotUnit | null = null;
    let stagedDecoratedMessages: unknown[] | null = null;
    let explicitTxCounted = false;
    const consumedEvents = new WeakSet<object>();
    const invalidationListeners = new Set<() => void>();

    let pendingSnapshotPayload: AgUiSnapshotPayload | null = null;
    let lastFlushedIdleSnapshot: AgUiSnapshotPayload | null = null;
    let pendingIdleMessagesSync: Message[] | undefined;
    let snapshotReasoning: HistoryReasoningMap = {};
    let hasLegacyReasoningCompanion = false;
    let fallbackFlushTimer: ReturnType<typeof setTimeout> | undefined;
    let runEnded = false;

    const notifyInvalidated = () => {
      for (const listener of invalidationListeners) {
        listener();
      }
      invalidationListeners.clear();
    };

    const setExplicitTransactionActive = (active: boolean) => {
      if (active && !explicitTxCounted) {
        explicitTxCounted = true;
        this.explicitTransactionCount += 1;
      } else if (!active && explicitTxCounted) {
        explicitTxCounted = false;
        this.explicitTransactionCount = Math.max(0, this.explicitTransactionCount - 1);
      }
    };

    const clearUnit = () => {
      if (unit?.watchdogTimer !== undefined) {
        clearTimeout(unit.watchdogTimer);
      }
      if (committingUnit?.watchdogTimer !== undefined) {
        clearTimeout(committingUnit.watchdogTimer);
      }
      unit = null;
      committingUnit = null;
      if (stagedDecoratedMessages !== null) {
        markAgUiSnapshotAborted(stagedDecoratedMessages);
        stagedDecoratedMessages = null;
      }
      setExplicitTransactionActive(false);
    };

    const clearFallbackTimer = () => {
      if (fallbackFlushTimer !== undefined) {
        clearTimeout(fallbackFlushTimer);
        fallbackFlushTimer = undefined;
      }
    };

    const invalidate = () => {
      if (invalidated) return;
      invalidated = true;
      runEnded = true;
      clearUnit();
      clearFallbackTimer();
      pendingSnapshotPayload = null;
      lastFlushedIdleSnapshot = null;
      pendingIdleMessagesSync = undefined;
      snapshotReasoning = {};
      hasLegacyReasoningCompanion = false;
      notifyInvalidated();
    };

    const onAbortSignal = () => {
      invalidate();
    };
    outerSignal?.addEventListener('abort', onAbortSignal, { once: true });
    abortSignal?.addEventListener('abort', onAbortSignal, { once: true });

    const isStale = () =>
      invalidated || Boolean(outerSignal?.aborted) || Boolean(abortSignal?.aborted);

    const raceWithInvalidation = <T,>(
      promiseOrValue: Promise<T> | T | undefined,
    ): Promise<{ stale: true } | { stale: false; value: T | undefined }> => {
      if (isStale()) return Promise.resolve({ stale: true });
      if (!promiseOrValue || typeof (promiseOrValue as Promise<T>).then !== 'function') {
        return Promise.resolve({ stale: false, value: promiseOrValue as T | undefined });
      }
      return new Promise((resolve, reject) => {
        let settled = false;
        const onInvalidated = () => {
          if (settled) return;
          settled = true;
          invalidationListeners.delete(onInvalidated);
          resolve({ stale: true });
        };
        invalidationListeners.add(onInvalidated);
        if (isStale()) {
          onInvalidated();
          return;
        }
        Promise.resolve(promiseOrValue).then(
          (value) => {
            invalidationListeners.delete(onInvalidated);
            if (settled) return;
            settled = true;
            resolve({ stale: false, value });
          },
          (err) => {
            invalidationListeners.delete(onInvalidated);
            if (settled) return;
            settled = true;
            reject(err);
          },
        );
      });
    };

    const dispatchSnapshot = async (
      payload: AgUiSnapshotPayload,
      reasoning: HistoryReasoningMap,
      hasReasoningCompanion = false,
    ): Promise<Message[] | undefined> => {
      const nextPayload = augmentSnapshotPayloadWithReasoning(payload, reasoning);
      const nextMessages = Array.isArray(nextPayload?.event?.messages)
        ? nextPayload.event.messages
        : undefined;
      if ((isRecovery || hasReasoningCompanion) && nextMessages !== undefined) {
        registerAgUiSnapshotExtras(
          nextMessages,
          hasReasoningCompanion ? { hasReasoningCompanion: true } : {},
        );
      }
      let committed = false;
      try {
        const res = await raceWithInvalidation(
          subscriber?.onMessagesSnapshotEvent?.(nextPayload),
        );
        if (res.stale || isStale()) {
          return undefined;
        }
        committed = true;
      } catch (err) {
        console.error(
          '[HarnxHttpAgent] Failed to publish snapshot:',
          isRecovery ? 'Snapshot publication failed' : err,
        );
        onTriggerFailure(
          isRecovery
            ? 'Snapshot publication failed'
            : err instanceof Error
              ? err.message
              : 'Snapshot publication failed',
          err,
        );
        return undefined;
      } finally {
        if (nextMessages !== undefined) {
          if (committed) {
            unregisterAgUiSnapshotExtras(nextMessages);
          } else {
            markAgUiSnapshotAborted(nextMessages);
          }
        }
      }
      return nextMessages;
    };

    const flushPendingSnapshot = async (
      keepForLateReasoning = false,
    ): Promise<Message[] | undefined> => {
      clearFallbackTimer();
      if (!pendingSnapshotPayload) return undefined;
      const payload = pendingSnapshotPayload;
      pendingSnapshotPayload = null;
      const reasoning = snapshotReasoning;
      const hasReasoningCompanion = hasLegacyReasoningCompanion;
      snapshotReasoning = {};
      hasLegacyReasoningCompanion = false;
      const flushed = await dispatchSnapshot(payload, reasoning, hasReasoningCompanion);
      if (flushed !== undefined && !isStale()) {
        lastFlushedIdleSnapshot = keepForLateReasoning ? payload : null;
        onLegacySnapshotCommitted?.(
          Array.isArray(payload?.event?.messages) ? payload.event.messages : flushed,
        );
      } else {
        lastFlushedIdleSnapshot = null;
      }
      return flushed;
    };

    const consumeFlushedMessages = async (): Promise<Message[] | undefined> => {
      lastFlushedIdleSnapshot = null;
      const flushedMessages = await flushPendingSnapshot(false);
      if (flushedMessages !== undefined) {
        pendingIdleMessagesSync = undefined;
        return flushedMessages;
      }
      const idleSync = pendingIdleMessagesSync;
      pendingIdleMessagesSync = undefined;
      return idleSync;
    };

    const withFlushedMessages = <T extends AgentStateMutation | void>(
      result: T,
      flushedMessages: Message[] | undefined,
    ): T | { messages: Message[] } => {
      if (flushedMessages === undefined) return result;
      if (result && typeof result === 'object' && 'messages' in result) {
        return result;
      }
      return result && typeof result === 'object'
        ? { ...result, messages: flushedMessages }
        : { messages: flushedMessages };
    };

    const finishRun = async <TPayload, TResult extends Omit<AgentStateMutation, 'stopPropagation'> | void>(
      downstream?: (payload: TPayload) => TResult | Promise<TResult>,
      payload?: TPayload,
      allowStopPropagation = true,
    ): Promise<TResult | { messages: Message[] } | { stopPropagation: true } | void> => {
      if (isStale()) return allowStopPropagation ? { stopPropagation: true } : undefined;
      if (unit !== null || committingUnit !== null) {
        clearUnit();
        onTriggerFailure('Snapshot unit incomplete at run end');
        return allowStopPropagation ? { stopPropagation: true } : undefined;
      }
      runEnded = true;
      const flushedMessages = await consumeFlushedMessages();
      if (isStale()) return allowStopPropagation ? { stopPropagation: true } : undefined;
      const result = payload !== undefined ? await downstream?.(payload) : undefined;
      return withFlushedMessages(result as TResult, flushedMessages);
    };

    const commitExplicitUnit = async (
      completedUnit: ExplicitSnapshotUnit,
    ): Promise<AgentStateMutation> => {
      const rawMessages = Array.isArray(completedUnit.snapshotPayload?.event?.messages)
        ? (completedUnit.snapshotPayload.event.messages as Message[])
        : [];
      const cleanedRawMessages = stripHarnxDisplayFromMessages(rawMessages);
      const filteredNotes = filterRuntimeNotesForSnapshotMessages(
        completedUnit.runtimeNotes,
        cleanedRawMessages as unknown as Array<{ id?: unknown; role?: unknown }>,
      );
      const effectiveCompactionMetadata = completedUnit.hasValidSessionCompaction
        ? completedUnit.compactionMetadata
        : this.committedCompactionMetadata;
      const effectiveHasHistoryReasoning = completedUnit.hasValidHistoryReasoning
        ? true
        : this.committedHasHistoryReasoning;
      const effectiveCoalesceKeys = completedUnit.hasValidHistoryCoalesce
        ? completedUnit.historyCoalesceKeys
        : this.committedHistoryCoalesceKeys;
      const effectiveCoalesceResultIds = completedUnit.hasValidHistoryCoalesce
        ? completedUnit.historyCoalesceResultIds
        : this.committedHistoryCoalesceResultIds;
      const withReasoning = completedUnit.hasValidHistoryReasoning
        ? augmentSnapshotMessagesWithReasoning(cleanedRawMessages, completedUnit.reasoningMap)
        : [...cleanedRawMessages];
      const decoratedMessages = decorateSnapshotMessagesWithDisplay(
        withReasoning as Array<{ id?: unknown; role?: unknown; metadata?: unknown }>,
        filteredNotes,
      );
      const displayExtras: HarnxDisplaySidecar = {
        compactionMetadata: effectiveCompactionMetadata,
        hasHistoryReasoning: effectiveHasHistoryReasoning,
        historyCoalesceKeys: effectiveCoalesceKeys,
        historyCoalesceResultIds: effectiveCoalesceResultIds,
        runtimeNotes: filteredNotes,
      };

      stagedDecoratedMessages = decoratedMessages;
      registerAgUiSnapshotExtras(decoratedMessages, {
        displayExtras,
        hasReasoningCompanion: completedUnit.hasValidHistoryReasoning,
      });

      const commitSnapshotPayload: AgUiSnapshotPayload = {
        ...completedUnit.snapshotPayload!,
        event: {
          ...completedUnit.snapshotPayload!.event,
          messages: decoratedMessages as unknown as Message[],
        },
      };
      const commitOnEventPayload = {
        ...completedUnit.snapshotOnEventPayload,
        event: commitSnapshotPayload.event,
      };

      const abortCommit = (): AgentStateMutation => {
        markAgUiSnapshotAborted(decoratedMessages);
        if (stagedDecoratedMessages === decoratedMessages) {
          stagedDecoratedMessages = null;
        }
        setExplicitTransactionActive(false);
        return { stopPropagation: true };
      };

      try {
        if (isStale()) {
          return abortCommit();
        }
        const onEventRes = await raceWithInvalidation(
          subscriber?.onEvent?.(commitOnEventPayload),
        );
        if (onEventRes.stale || isStale()) {
          return abortCommit();
        }
        const onSnapshotRes = await raceWithInvalidation(
          subscriber?.onMessagesSnapshotEvent?.(commitSnapshotPayload),
        );
        if (onSnapshotRes.stale || isStale()) {
          return abortCommit();
        }
      } catch (err) {
        abortCommit();
        onTriggerFailure(
          isRecovery
            ? 'Snapshot publication failed'
            : err instanceof Error
              ? err.message
              : 'Snapshot publication failed',
          isRecovery ? undefined : err,
        );
        return { stopPropagation: true };
      } finally {
        if (completedUnit.watchdogTimer !== undefined) {
          clearTimeout(completedUnit.watchdogTimer);
        }
        if (committingUnit === completedUnit) {
          committingUnit = null;
        }
        if (stagedDecoratedMessages === decoratedMessages) {
          stagedDecoratedMessages = null;
        }
      }

      if (isStale()) {
        return abortCommit();
      }

      setExplicitTransactionActive(false);
      onCommitExplicitUnit(completedUnit, cleanedRawMessages);
      return {
        messages: cleanedRawMessages,
        stopPropagation: true,
      };
    };

    const failUnitProtocol = (diagnostic: string): { stopPropagation: true } => {
      console.warn(`[HarnxHttpAgent] ${diagnostic}`);
      clearUnit();
      onTriggerFailure(diagnostic);
      return { stopPropagation: true };
    };

    const guardedSubscriber: Record<string, unknown> = {};
    if (subscriber) {
      for (const [key, value] of Object.entries(subscriber)) {
        if (typeof value === 'function') {
          guardedSubscriber[key] = async (...args: unknown[]) => {
            if (isStale() || unit !== null || committingUnit !== null) return;
            return await (value as (...a: unknown[]) => unknown)(...args);
          };
        } else {
          guardedSubscriber[key] = value;
        }
      }
    }

    return {
      cleanup: () => {
        runEnded = true;
        clearUnit();
        clearFallbackTimer();
        pendingIdleMessagesSync = undefined;
        outerSignal?.removeEventListener('abort', onAbortSignal);
        abortSignal?.removeEventListener('abort', onAbortSignal);
        notifyInvalidated();
      },
      invalidate,
      hasOpenUnit: () => unit !== null || committingUnit !== null,
      subscriber: {
        ...guardedSubscriber,
        onEvent: async (payload) => {
          if (isStale()) return { stopPropagation: true };
          const event = payload?.event as { type?: unknown; name?: unknown; value?: unknown; messages?: unknown; message?: unknown } | undefined;
          if (committingUnit !== null) {
            if (event?.type === 'RUN_ERROR') {
              onServerRunError?.(event);
            }
            return failUnitProtocol('Unexpected event while snapshot unit is committing');
          }

          if (event?.type === 'CUSTOM' && event?.name === 'history_snapshot_start') {
            consumedEvents.add(event as object);
            if (unit !== null) {
              return failUnitProtocol('Unexpected history_snapshot_start while prior snapshot unit is still open');
            }
            const parsedStart = parseHistorySnapshotStart(event.value);
            if (!parsedStart) {
              return failUnitProtocol('Malformed history_snapshot_start companion list');
            }
            if (pendingSnapshotPayload !== null) {
              await consumeFlushedMessages();
              if (isStale()) return { stopPropagation: true };
            }
            const nextUnit: ExplicitSnapshotUnit = {
              companions: parsedStart.companions,
              nextCompanionIndex: 0,
              snapshotOnEventPayload: null,
              snapshotPayload: null,
              snapshotResultIds: new Set(),
              hasValidSessionCompaction: false,
              compactionMetadata: null,
              hasValidHistoryReasoning: false,
              reasoningMap: {},
              hasValidHistoryCoalesce: false,
              historyCoalesceKeys: new Map(),
              historyCoalesceResultIds: new Set(),
              runtimeNotes: {},
              watchdogTimer: setTimeout(() => {
                if (isStale() || (unit !== nextUnit && committingUnit !== nextUnit)) return;
                clearUnit();
                onTriggerFailure('Timed out waiting for snapshot transaction completion');
              }, SNAPSHOT_UNIT_TIMEOUT_MS),
            };
            unit = nextUnit;
            setExplicitTransactionActive(true);
            return { stopPropagation: true };
          }

          if (unit !== null) {
            if (unit.snapshotPayload === null) {
              if (event?.type !== 'MESSAGES_SNAPSHOT' || !Array.isArray(event.messages)) {
                if (event?.type === 'RUN_ERROR') {
                  onServerRunError?.(event);
                }
                return failUnitProtocol('Expected MESSAGES_SNAPSHOT immediately after history_snapshot_start');
              }
              consumedEvents.add(event as object);
              unit.snapshotOnEventPayload = payload;
              unit.snapshotPayload = payload as unknown as AgUiSnapshotPayload;
              unit.snapshotResultIds = snapshotToolResultIds(event.messages);
              if (unit.companions.length === 0) {
                const completedUnit = unit;
                unit = null;
                committingUnit = completedUnit;
                return await commitExplicitUnit(completedUnit);
              }
              return { stopPropagation: true };
            }

            if (
              event?.type === 'RUN_FINISHED' ||
              event?.type === 'RUN_ERROR' ||
              event?.type === 'RUN_CANCELLED' ||
              event?.type === 'MESSAGES_SNAPSHOT'
            ) {
              if (event?.type === 'RUN_ERROR') {
                onServerRunError?.(event);
              }
              return failUnitProtocol(`Snapshot unit interrupted by ${String(event.type)} before completion`);
            }

            const expectedName = unit.companions[unit.nextCompanionIndex];
            if (event?.type !== 'CUSTOM' || event?.name !== expectedName) {
              return failUnitProtocol(`Expected snapshot companion ${expectedName}`);
            }

            consumedEvents.add(event as object);
            if (expectedName === 'session_compaction') {
              const parsedCompaction = parseSessionCompactionValue(event.value);
              if (!parsedCompaction.valid) {
                return failUnitProtocol('Malformed session_compaction companion');
              }
              unit.hasValidSessionCompaction = true;
              unit.compactionMetadata = parsedCompaction.compaction;
            } else if (expectedName === 'history_reasoning') {
              const parsedReasoning = parseHistoryReasoning(event.value);
              if (parsedReasoning !== undefined) {
                unit.hasValidHistoryReasoning = true;
                unit.reasoningMap = parsedReasoning;
              }
            } else if (expectedName === 'history_tool_coalesce') {
              const parsedCoalesce = parseHistoryToolCoalesce(event.value);
              if (parsedCoalesce !== undefined) {
                unit.hasValidHistoryCoalesce = true;
                unit.historyCoalesceKeys = parsedCoalesce;
                unit.historyCoalesceResultIds = new Set(unit.snapshotResultIds);
              }
            } else if (expectedName === 'history_runtime_notes') {
              const parsedNotes = parseHistoryRuntimeNotes(event.value);
              unit.runtimeNotes = parsedNotes ?? {};
            }

            unit.nextCompanionIndex += 1;
            if (unit.nextCompanionIndex < unit.companions.length) {
              return { stopPropagation: true };
            }

            const completedUnit = unit;
            unit = null;
            committingUnit = completedUnit;
            return await commitExplicitUnit(completedUnit);
          }

          // Duplicate or stray final companion without an open unit is ignored.
          if (event?.type === 'CUSTOM' && event?.name === 'history_runtime_notes') {
            consumedEvents.add(event as object);
            return { stopPropagation: true };
          }

          // Inside observe-only recovery, suppress server RUN_ERROR mutation so
          // the last committed tuple stays intact and trigger bounded failure.
          // Recovery-stream RUN_ERROR is an observer failure, never terminal
          // authority over a child session.
          if (isRecovery && event?.type === 'RUN_ERROR') {
            onTriggerFailure('Snapshot recovery failed');
            return { stopPropagation: true };
          }

          // Legacy path (no history_snapshot_start prelude).
          const isSnapshotCompanion =
            event?.type === 'CUSTOM' &&
            (event?.name === 'history_reasoning' || event?.name === 'history_tool_coalesce');
          let flushedMessages: Message[] | undefined;
          if (event?.type !== 'MESSAGES_SNAPSHOT' && !isSnapshotCompanion) {
            flushedMessages = await consumeFlushedMessages();
            if (isStale()) return { stopPropagation: true };
          }
          if (!(isRecovery && event?.type === 'MESSAGES_SNAPSHOT')) {
            const suppressRecoveryLifecycle =
              isRecovery &&
              suppressLifecycleAfterPrimaryRunError &&
              (event?.type === 'RUN_STARTED' || event?.type === 'RUN_FINISHED');
            if (!suppressRecoveryLifecycle) {
              if (!isRecovery && event?.type === 'RUN_ERROR') {
                onServerRunError?.(event, { alreadyHandledByAgentEvent: true });
              }
              this.handleAgentEvent(event);
            }
          }
          const result = await subscriber?.onEvent?.(payload);
          return withFlushedMessages(result, flushedMessages);
        },
        onMessagesSnapshotEvent: async (payload) => {
          if (isStale()) return { stopPropagation: true };
          if (payload?.event && consumedEvents.has(payload.event as object)) {
            return { stopPropagation: true };
          }
          if (unit !== null || committingUnit !== null) {
            return failUnitProtocol('Unexpected uncoordinated MESSAGES_SNAPSHOT while explicit unit is open');
          }
          pendingIdleMessagesSync = undefined;
          await consumeFlushedMessages();
          if (isStale()) return { stopPropagation: true };
          snapshotReasoning = {};
          hasLegacyReasoningCompanion = false;
          pendingSnapshotPayload = payload;
          if (runEnded) {
            const flushedMessages = await flushPendingSnapshot(false);
            return withFlushedMessages(undefined, flushedMessages);
          }
          fallbackFlushTimer = setTimeout(() => {
            fallbackFlushTimer = undefined;
            if (!isStale() && !runEnded && pendingSnapshotPayload) {
              void flushPendingSnapshot(true)
                .then((flushedMessages) => {
                  if (isStale()) return;
                  pendingIdleMessagesSync = flushedMessages;
                  if (flushedMessages !== undefined) {
                    onSyncAgentMessages(flushedMessages);
                  }
                })
                .catch((err) => {
                  console.error('[HarnxHttpAgent] Failed in fallback snapshot flush:', err);
                });
            }
          }, SNAPSHOT_REASONING_FLUSH_MS);
        },
        onCustomEvent: async (payload) => {
          if (isStale()) return { stopPropagation: true };
          const event = payload?.event as { name?: unknown; value?: unknown } | undefined;
          if (event && consumedEvents.has(event as object)) {
            return { stopPropagation: true };
          }
          if (unit !== null || committingUnit !== null) {
            return { stopPropagation: true };
          }
          if (event?.name === 'history_reasoning') {
            const parsed = parseHistoryReasoning(event?.value);
            if (parsed === undefined) {
              return;
            }
            const idleSync = pendingIdleMessagesSync;
            pendingIdleMessagesSync = undefined;
            if (pendingSnapshotPayload) {
              snapshotReasoning = parsed;
              hasLegacyReasoningCompanion = true;
              const flushedMessages = await flushPendingSnapshot(false);
              return withFlushedMessages(undefined, flushedMessages);
            }
            if (lastFlushedIdleSnapshot) {
              const idlePayload = lastFlushedIdleSnapshot;
              lastFlushedIdleSnapshot = null;
              const nextMessages = await dispatchSnapshot(idlePayload, parsed, true);
              if (nextMessages !== undefined && !isStale()) {
                onLegacySnapshotCommitted?.(
                  Array.isArray(idlePayload?.event?.messages)
                    ? idlePayload.event.messages
                    : nextMessages,
                );
              }
              return withFlushedMessages(undefined, nextMessages);
            }
            void idleSync;
            return;
          }
          if (event?.name === 'history_tool_coalesce') return;
          const flushedMessages = await consumeFlushedMessages();
          if (isStale()) return { stopPropagation: true };
          if (!this.forwardsCustomEvent(event?.name)) {
            return withFlushedMessages(undefined, flushedMessages);
          }
          const result = await subscriber?.onCustomEvent?.(payload);
          return withFlushedMessages(result, flushedMessages);
        },
        onRunStartedEvent: async (payload) => {
          if (isStale() || unit !== null || committingUnit !== null) return { stopPropagation: true };
          return await subscriber?.onRunStartedEvent?.(payload);
        },
        onRunFinishedEvent: async (payload) => finishRun(subscriber?.onRunFinishedEvent, payload),
        onRunErrorEvent: async (payload) => finishRun(subscriber?.onRunErrorEvent, payload),
        onRunFinalized: async (payload) => {
          const res = await finishRun(subscriber?.onRunFinalized, payload, false);
          if (res && typeof res === 'object' && 'stopPropagation' in res) {
            return undefined;
          }
          return res;
        },
        onRunFailed: async (payload) => {
          if (isStale()) {
            return undefined;
          }
          if (unit !== null || committingUnit !== null) {
            clearUnit();
            onTriggerFailure(
              isRecovery
                ? 'Snapshot connection failed'
                : payload.error?.message || 'Snapshot connection failed',
              isRecovery ? undefined : payload.error,
            );
            return undefined;
          }
          if (isRecovery) {
            onRecoveryRunFailed?.(payload.error);
            return undefined;
          }
          runEnded = true;
          const flushedMessages = await consumeFlushedMessages();
          if (flushedMessages !== undefined) {
            onSyncAgentMessages(flushedMessages);
          }
          onPrimaryRunFailed?.(payload.error);
          return subscriber?.onRunFailed?.(payload);
        },
      },
    };
  }

  private applyCommittedExplicitUnit(
    completedUnit: ExplicitSnapshotUnit,
    cleanedRawMessages: Message[],
  ): void {
    this.recoveryExhausted = false;
    this.snapshotResultIds = new Set(completedUnit.snapshotResultIds);
    if (completedUnit.hasValidSessionCompaction) {
      this.committedCompactionMetadata = completedUnit.compactionMetadata;
      this.onSessionCompaction?.(completedUnit.compactionMetadata);
    }
    if (completedUnit.hasValidHistoryReasoning) {
      this.committedHasHistoryReasoning = true;
      this.onHistoryReasoning?.(completedUnit.reasoningMap);
    }
    if (completedUnit.hasValidHistoryCoalesce) {
      this.committedHistoryCoalesceKeys = completedUnit.historyCoalesceKeys;
      this.committedHistoryCoalesceResultIds = completedUnit.historyCoalesceResultIds;
      this.onHistoryToolCoalesceCb?.(
        completedUnit.historyCoalesceKeys,
        completedUnit.historyCoalesceResultIds,
      );
    }
    this.onSubAgentEvent({
      type: 'MESSAGES_SNAPSHOT',
      messages: cleanedRawMessages,
    });
    this.setMessages(cleanedRawMessages);
    this.notifySyncState();
  }

  private async recoverTranscriptOnce(opts: {
    outerSignal: AbortSignal;
    threadId?: string;
    subscriber?: AgentSubscriber;
    initialReason: string;
    initialCause?: unknown;
    initialSawServerRunError?: boolean;
    initialServerRunErrorMessage?: string;
    onRunFailedAlreadyReported: () => void;
  }): Promise<any> {
    const { outerSignal, threadId, subscriber } = opts;
    const recoveryAbortController = new AbortController();
    let recoveryTimedOut = false;
    let recoveryError: Error | null = null;
    let recoveryHttpStatus: number | undefined;
    let recoveryTransportError = false;
    let committedSnapshotInRecovery = false;
    const sawPrimaryServerRunError = opts.initialSawServerRunError ?? false;
    const primaryServerRunErrorMessage = opts.initialServerRunErrorMessage ?? 'Failed to send message';

    const onOuterAbort = () => {
      recoveryAbortController.abort(outerSignal.reason);
    };
    if (outerSignal.aborted) {
      this.recovering = false;
      return undefined;
    }
    outerSignal.addEventListener('abort', onOuterAbort, { once: true });

    let coordinator!: ReturnType<HarnxHttpAgent['createSnapshotCoordinator']>;
    let deadlineTimer: ReturnType<typeof setTimeout> | undefined = setTimeout(() => {
      recoveryTimedOut = true;
      coordinator?.invalidate();
      recoveryAbortController.abort(
        new DOMException('Snapshot recovery timed out', 'AbortError'),
      );
    }, SNAPSHOT_UNIT_TIMEOUT_MS);

    const disarmInitialDeadline = () => {
      if (deadlineTimer !== undefined) {
        clearTimeout(deadlineTimer);
        deadlineTimer = undefined;
      }
    };

    const recoveryFetch: typeof fetch = async (input, init) => {
      let response: Response;
      try {
        response = await observedFetch(input, init);
      } catch (err) {
        if (
          isAbortError(err) ||
          recoveryAbortController.signal.aborted ||
          outerSignal.aborted
        ) {
          throw err;
        }
        if (err instanceof TypeError) {
          recoveryTransportError = true;
        }
        throw new Error('Failed to recover session snapshot');
      }
      if (!response.ok) {
        recoveryHttpStatus = response.status;
        void response.body?.cancel().catch(() => {});
        return new Response(null, {
          status: response.status,
          statusText: 'Recovery failed',
        });
      }
      return response;
    };

    const recoveryAgent = new HttpAgent({
      url: this.agentUrl,
      headers: { ...this.agentHeaders },
      fetch: recoveryFetch,
      threadId: threadId ?? this.threadId,
      initialMessages: [],
      initialState: EMPTY_STATE,
    });

    coordinator = this.createSnapshotCoordinator({
      subscriber,
      isRecovery: true,
      outerSignal,
      abortSignal: recoveryAbortController.signal,
      suppressLifecycleAfterPrimaryRunError: sawPrimaryServerRunError,
      onTriggerFailure: (reason, cause) => {
        if (isTransportFailure(cause, reason)) {
          recoveryTransportError = true;
        }
        if (!recoveryError) {
          recoveryError = new Error(reason || 'Failed to recover session snapshot');
        }
        coordinator.invalidate();
        recoveryAbortController.abort(
          new DOMException('Snapshot recovery aborted', 'AbortError'),
        );
      },
      onCommitExplicitUnit: (completedUnit, cleanedRawMessages) => {
        committedSnapshotInRecovery = true;
        disarmInitialDeadline();
        this.applyCommittedExplicitUnit(completedUnit, cleanedRawMessages);
        if (this.isForeground && sawPrimaryServerRunError) {
          this.onSubAgentEvent({ type: 'RUN_ERROR', message: primaryServerRunErrorMessage });
        }
      },
      onLegacySnapshotCommitted: (messages) => {
        committedSnapshotInRecovery = true;
        disarmInitialDeadline();
        this.recoveryExhausted = false;
        if (messages !== undefined) {
          const cleanedMessages = stripHarnxDisplayFromMessages(messages);
          this.snapshotResultIds = snapshotToolResultIds(cleanedMessages);
          this.onSubAgentEvent({
            type: 'MESSAGES_SNAPSHOT',
            messages: cleanedMessages,
          });
          if (this.isForeground && sawPrimaryServerRunError) {
            this.onSubAgentEvent({ type: 'RUN_ERROR', message: primaryServerRunErrorMessage });
          }
          this.setMessages(cleanedMessages);
        }
      },
      onSyncAgentMessages: (messages) => {
        this.setMessages(stripHarnxDisplayFromMessages(messages));
      },
      onRecoveryRunFailed: (error) => {
        if (isTransportFailure(error, error?.message ?? '')) {
          recoveryTransportError = true;
        }
        const status =
          typeof (error as unknown as { status?: unknown })?.status === 'number'
            ? (error as unknown as { status: number }).status
            : undefined;
        if (status !== undefined && recoveryHttpStatus === undefined) {
          recoveryHttpStatus = status;
        }
        const effectiveStatus = recoveryHttpStatus ?? status;
        if (!recoveryError) {
          recoveryError = new Error(
            typeof effectiveStatus === 'number' && effectiveStatus >= 400
              ? `Failed to recover session snapshot (HTTP ${effectiveStatus})`
              : 'Failed to recover session snapshot',
          );
        }
      },
    });

    try {
      const recoveryRunId = crypto.randomUUID();
      const result = await recoveryAgent.runAgent(
        {
          runId: recoveryRunId,
          tools: [],
          context: [],
          forwardedProps: {},
          abortController: recoveryAbortController,
        } as any,
        coordinator.subscriber,
      );

      if (outerSignal.aborted) {
        return undefined;
      }
      const pendingRecoveryError = recoveryError as Error | null;
      if (
        pendingRecoveryError !== null ||
        recoveryTimedOut ||
        !committedSnapshotInRecovery ||
        coordinator.hasOpenUnit()
      ) {
        throw (
          pendingRecoveryError ??
          new Error(
            recoveryTimedOut
              ? 'Timed out recovering session snapshot'
              : typeof recoveryHttpStatus === 'number' && recoveryHttpStatus >= 400
                ? `Failed to recover session snapshot (HTTP ${recoveryHttpStatus})`
                : 'Failed to recover session snapshot',
          )
        );
      }
      return result;
    } catch (err: any) {
      if (outerSignal.aborted) {
        return undefined;
      }
      if (
        isTransportFailure(
          err,
          err instanceof Error ? err.message : String(err ?? ''),
        )
      ) {
        recoveryTransportError = true;
      }
      const errStatus =
        typeof (err as unknown as { status?: unknown })?.status === 'number'
          ? (err as unknown as { status: number }).status
          : undefined;
      const effectiveStatus = recoveryHttpStatus ?? errStatus;
      const recordedRecoveryError = recoveryError as Error | null;
      const failureMessage = recoveryTimedOut
        ? 'Timed out recovering session snapshot'
        : typeof effectiveStatus === 'number' && effectiveStatus >= 400
          ? `Failed to recover session snapshot (HTTP ${effectiveStatus})`
          : recordedRecoveryError && !isAbortError(recordedRecoveryError.message)
            ? recordedRecoveryError.message
            : 'Failed to recover session snapshot';
      const failure = recoveryTransportError
        ? new TypeError(failureMessage)
        : new Error(failureMessage);
      this.recoveryExhausted = true;
      opts.onRunFailedAlreadyReported();
      if (sawPrimaryServerRunError) {
        if (isTransportFailure(failure, failure.message)) {
          connection.noteTransientTrouble();
        }
      } else {
        this.handleRunFailure(failure.message, failure, {
          emitSyntheticRunError: false,
        });
      }
      await subscriber?.onRunFailed?.({
        error: failure,
        messages: this.messages,
        state: this.state,
        agent: this,
        input: {
          threadId: threadId ?? this.threadId,
          runId: '',
          tools: [],
          context: [],
          forwardedProps: {},
          state: this.state,
          messages: this.messages,
        },
      });
      throw failure;
    } finally {
      disarmInitialDeadline();
      outerSignal.removeEventListener('abort', onOuterAbort);
      coordinator.invalidate();
      coordinator.cleanup();
      this.recovering = false;
      this.notifySyncState();
    }
  }

  override async runAgent(
    params: any,
    subscriber?: AgentSubscriber,
    options?: { signal?: AbortSignal },
  ) {
    const outerAbortController = new AbortController();
    const outerSignal = outerAbortController.signal;
    const callerSignal: AbortSignal | undefined =
      options?.signal ?? params?.abortController?.signal;
    const onCallerAbort = () => {
      outerAbortController.abort(callerSignal?.reason);
    };
    if (callerSignal) {
      if (callerSignal.aborted) {
        outerAbortController.abort(callerSignal.reason);
      } else {
        callerSignal.addEventListener('abort', onCallerAbort, { once: true });
      }
    }

    const prevRunAbort = this.activeRunAbortController;
    this.activeRunAbortController = outerAbortController;
    this.recoveryExhausted = false;

    const primaryAbortController = new AbortController();
    const onOuterAbortForPrimary = () => {
      primaryAbortController.abort(outerSignal.reason);
    };
    if (outerSignal.aborted) {
      primaryAbortController.abort(outerSignal.reason);
    } else {
      outerSignal.addEventListener('abort', onOuterAbortForPrimary, { once: true });
    }

    let recoveryClaimed = false;
    let recoveryReason: string | null = null;
    let recoveryCause: unknown = undefined;
    let primaryFailureReported = false;
    let sawPrimaryServerRunError = false;
    let primaryServerRunErrorMessage: string | undefined;
    let coordinator!: ReturnType<HarnxHttpAgent['createSnapshotCoordinator']>;

    const claimRecovery = (reason: string, cause?: unknown): boolean => {
      if (recoveryClaimed || outerSignal.aborted) return false;
      recoveryClaimed = true;
      recoveryReason = reason;
      recoveryCause = cause;
      this.recovering = true;
      coordinator.invalidate();
      markAgUiRunObserveOnly(subscriber);
      primaryAbortController.abort(
        new DOMException('Snapshot recovery claimed', 'AbortError'),
      );
      return true;
    };

    coordinator = this.createSnapshotCoordinator({
      subscriber,
      isRecovery: false,
      outerSignal,
      abortSignal: primaryAbortController.signal,
      onTriggerFailure: (reason, cause) => {
        claimRecovery(reason, cause);
      },
      onCommitExplicitUnit: (completedUnit, cleanedRawMessages) => {
        this.applyCommittedExplicitUnit(completedUnit, cleanedRawMessages);
      },
      onSyncAgentMessages: (messages) => {
        this.setMessages(stripHarnxDisplayFromMessages(messages));
      },
      onPrimaryRunFailed: (error) => {
        if (!primaryFailureReported) {
          primaryFailureReported = true;
          this.handleRunFailure(error.message, error);
        }
      },
      onServerRunError: (event, runErrorOpts) => {
        if (sawPrimaryServerRunError) return;
        sawPrimaryServerRunError = true;
        primaryFailureReported = true;
        const rawMsg = (event as { message?: unknown } | undefined)?.message;
        const message =
          typeof rawMsg === 'string' && rawMsg.trim().length > 0
            ? rawMsg
            : 'Failed to send message';
        primaryServerRunErrorMessage = message;
        if (!runErrorOpts?.alreadyHandledByAgentEvent) {
          this.onSubAgentEvent({ type: 'RUN_ERROR', message });
          this.onRunTerminalCb?.();
          this.onServerRunErrorCb(message);
        }
      },
    });

    const nextParams = {
      ...params,
      state: params?.state ?? EMPTY_STATE,
      messages: toAgUiMessages(params?.messages ?? []),
      abortController: primaryAbortController,
    };

    try {
      try {
        const result = await super.runAgent(nextParams, coordinator.subscriber);
        if (!recoveryClaimed && coordinator.hasOpenUnit() && !outerSignal.aborted) {
          claimRecovery('Snapshot stream ended before unit completion');
        }
        if (!recoveryClaimed) {
          return result;
        }
      } catch (err: any) {
        if (!recoveryClaimed && coordinator.hasOpenUnit() && !outerSignal.aborted) {
          claimRecovery(err?.message || 'Snapshot connection interrupted', err);
        }
        if (!recoveryClaimed) {
          if (!primaryFailureReported) {
            primaryFailureReported = true;
            this.handleRunFailure(err.message, err);
          }
          throw err;
        }
      } finally {
        coordinator.cleanup();
      }

      if (outerSignal.aborted) {
        this.recovering = false;
        return undefined as any;
      }

      return await this.recoverTranscriptOnce({
        outerSignal,
        threadId: params?.threadId,
        subscriber,
        initialReason: recoveryReason ?? 'Snapshot recovery failed',
        initialCause: recoveryCause,
        initialSawServerRunError: sawPrimaryServerRunError,
        initialServerRunErrorMessage: primaryServerRunErrorMessage,
        onRunFailedAlreadyReported: () => {
          primaryFailureReported = true;
        },
      });
    } finally {
      outerSignal.removeEventListener('abort', onOuterAbortForPrimary);
      callerSignal?.removeEventListener('abort', onCallerAbort);
      if (this.activeRunAbortController === outerAbortController) {
        this.activeRunAbortController = prevRunAbort;
      }
      this.recovering = false;
      if (this.explicitTransactionCount === 0) {
        this.notifySyncState();
      }
    }
  }
}

export const ChatProvider: React.FC<ChatProviderProps> = ({
  agentName,
  sessionId,
  isFreshSession,
  onHandoff,
  onOpenSubAgent,
  onNavigateSession,
  onReadUpdated,
  children,
}) => {
  const cancellation = useCancellation(agentName, sessionId);
  const cancellationRef = useRef(cancellation);
  useEffect(() => {
    cancellationRef.current = cancellation;
  });
  const [statusText, setStatusText] = useState<string | null>(null);
  const [errorState, dispatchError] = useReducer(reduceErrorBanner, INITIAL_ERROR_BANNER_STATE);
  const errorText = selectVisibleError(errorState);
  const setErrorText = useCallback((text: string | null) => {
    if (text === null) {
      dispatchError({ type: 'CLEAR_ALL' });
    } else if (text.length > 0) {
      dispatchError({ type: 'SET', origin: 'action', message: text });
    }
  }, []);
  const [notices, setNotices] = useState<SessionNotice[]>([]);
  const clearNotices = useCallback(() => setNotices([]), []);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [usage, setUsage] = useState<UsageData | null>(null);
  const [toolSummaries, setToolSummaries] = useState<Map<string, string>>(new Map());
  const [coalesceKeys, setCoalesceKeys] = useState<ToolCoalesceKeys>(EMPTY_TOOL_COALESCE_KEYS);
  const [compactionMetadata, setCompactionMetadata] = useState<CompactionMetadata | null>(null);
  const [compactionPhase, setCompactionPhase] = useState<{ phase: CompactionPhase; compactionId?: string }>({ phase: 'idle' });
  const [subAgentState, dispatchSubAgentEvent] = useReducer(
    reduceSubAgentNotes,
    INITIAL_SUB_AGENT_NOTES_STATE,
  );
  const [attachmentsState, dispatchAttachments] = useReducer(
    reduceMessageAttachments,
    {
      agent: agentName,
      session: sessionId,
      attachmentsByMessageId: {},
    },
  );
  const [toolUpdatesState, dispatchToolUpdate] = useReducer(
    reduceToolUpdates,
    new Map() as ToolUpdatesState,
  );
  const [surfacesState, dispatchSurfaces] = useReducer(
    reduceSurfaces,
    new Map() as A2uiSurfacesState,
  );
  // Hydrated HITL pending approvals from durable log (hitl_pending_approval CUSTOM events)
  const [hydratedApprovals, setHydratedApprovals] = useState<HydratedPendingApproval[]>([]);
  const [pendingInteraction, setPendingInteraction] = useState<PendingInteraction | null>(null);
  const [hasHistoryReasoning, setHasHistoryReasoning] = useState(false);

  const clearPendingInteraction = useCallback(() => {
    setPendingInteraction(null);
  }, []);

  const clearPendingInteractionIfMatch = useCallback(
    (interactionId: string, requestSeq: number) => {
      setPendingInteraction((prev) => {
        if (prev && prev.interactionId === interactionId && prev.requestSeq === requestSeq) {
          return null;
        }
        return prev;
      });
    },
    [],
  );
  
  const addHydratedApproval = useCallback((approval: HydratedPendingApproval) => {
    setHydratedApprovals((prev) => {
      // Each tool call has at most one hydrated pending approval.
      if (prev.some((a) => a.toolCallId === approval.toolCallId)) return prev;
      return [...prev, approval];
    });
  }, []);
  
  const clearHydratedApprovals = useCallback(() => {
    setHydratedApprovals([]);
  }, []);

  const removeHydratedApproval = useCallback((toolCallId: string) => {
    setHydratedApprovals((prev) => prev.filter(a => a.toolCallId !== toolCallId));
  }, []);

  // assistant-ui 0.15.18 attachment lifecycle (verified against base-composer-runtime-core.ts):
  // - addAttachment() calls adapter.add() → status 'running', NO upload yet
  // - composerRuntime.send() calls adapter.send() for each incomplete attachment → upload + CID
  // Code paths that bypass composerRuntime.send() (e.g., out-of-band session/prompt)
  // must upload attachments themselves and cannot gate on status==='complete'.
  const attachments: AttachmentAdapter = useMemo(() => ({
    accept: 'image/png,image/jpeg,image/webp,image/gif,application/pdf,text/plain',
    async add({ file }) {
      return {
        id: crypto.randomUUID(),
        type: file.type.startsWith('image/') ? 'image' : 'file',
        name: file.name,
        contentType: file.type,
        file,
        status: {
          type: 'running',
          reason: 'uploading',
          progress: 0,
        },
      } as any;
    },
    async send(attachment) {
      try {
        const refs = await uploadAttachment(agentName, sessionId, attachment.file as File);
        const cid = refs[0];
        if (!cid) {
          // A successful upload with no cid ref would produce a malformed
          // message part (image/data: undefined) and silently lose the file.
          throw new Error('Attachment upload returned no reference');
        }
        const fileName = attachment.name ?? (attachment.file as File).name;
        const contentType = attachment.contentType ?? (attachment.file as File).type;
        return {
          ...attachment,
          contentType,
          status: { type: 'complete' },
          content: attachment.type === 'image'
            ? [{ type: 'image', image: cid, filename: fileName }]
            : [{ type: 'file', data: cid, mimeType: contentType || 'application/octet-stream', filename: fileName }],
        } as any;
      } catch (err: any) {
        throw new Error(err.message);
      }
    },
    async remove() {}
  }), [agentName, sessionId]);

  const currentSessionRef = useRef({ agentName, sessionId });
  currentSessionRef.current = { agentName, sessionId };
  const currentAgentRef = useRef<HarnxHttpAgent | null>(null);

  const agent = useMemo(() => {
    const boundAgentName = agentName;
    const boundSessionId = sessionId;
    const isCurrentAgent = () =>
      currentAgentRef.current === agentInstance &&
      currentSessionRef.current.agentName === boundAgentName &&
      currentSessionRef.current.sessionId === boundSessionId;
    const agentInstance: HarnxHttpAgent = new HarnxHttpAgent({
      url: `/v1/agents/${encodeURIComponent(agentName)}/sessions/${encodeURIComponent(sessionId)}`,
      onStatus: (text) => {
        if (!isCurrentAgent()) return;
        setStatusText(text);
      },
      onRunFailed: (message) => {
        if (!isCurrentAgent()) return;
        dispatchError({ type: 'SET', origin: 'request', message });
      },
      onServerRunError: (message) => {
        if (!isCurrentAgent()) return;
        dispatchError({ type: 'SET', origin: 'run', message });
      },
      onHistoryWarning: (message) => {
        if (!isCurrentAgent()) return;
        dispatchError({ type: 'SET', origin: 'history', message });
      },
      onRunStarted: () => {
        if (!isCurrentAgent()) return;
        dispatchError({ type: 'CLEAR', origin: 'request' });
      },
      onRunOutputStart: () => {
        if (!isCurrentAgent()) return;
        dispatchError({ type: 'CLEAR', origin: 'run' });
      },
      onNotice: (notice) => {
        if (!isCurrentAgent()) return;
        setNotices((prev) => withNotice(prev, notice));
      },
      onUsage: (newUsage) => {
        if (!isCurrentAgent()) return;
        setUsage(newUsage);
      },
      onToolSummary: (id, summary) => {
        if (!isCurrentAgent()) return;
        if (id && summary) {
          setToolSummaries((prev) => {
            const next = new Map(prev);
            next.set(id, summary);
            return next;
          });
        }
      },
      onHandoff: onHandoff
        ? (nextAgent, nextSessionId) => {
            if (!isCurrentAgent()) return;
            onHandoff(nextAgent, nextSessionId);
          }
        : undefined,
      isForeground: true,
      onHitlPendingApproval: (toolCallId, summary) => {
        if (!isCurrentAgent()) return;
        cancellationRef.current?.reset?.();
        addHydratedApproval({ toolCallId, summary });
      },
      onPendingInteraction: (interaction) => {
        if (!isCurrentAgent()) return;
        cancellationRef.current?.reset?.();
        setPendingInteraction(interaction);
      },
      onA2uiSurface: (surface) => {
        if (!isCurrentAgent()) return;
        dispatchSurfaces({ type: 'SURFACE_EVENT', event: surface });
      },
      onRunTerminal: () => {
        if (!isCurrentAgent()) return;
        cancellationRef.current?.reset?.();
        setCompactionPhase(compactionAfterRunTerminal);
      },
      onMessageAttachments: (messageId, attachments) => {
        if (!isCurrentAgent()) return;
        dispatchAttachments({
          type: 'SET_ATTACHMENTS',
          agent: boundAgentName,
          session: boundSessionId,
          messageId,
          attachments,
        });
      },
      onSubAgentEvent: (event: any) => {
        if (!isCurrentAgent()) return;
        dispatchSubAgentEvent(event);
      },
      onCompactingStarted: (compactionId) => {
        if (!isCurrentAgent()) return;
        setCompactionPhase({ phase: 'compacting', compactionId });
        dispatchError({ type: 'CLEAR', origin: 'compaction' });
      },
      onCompactingCompleted: (outcome, _compactionId) => {
        if (!isCurrentAgent()) return;
        setCompactionPhase({ phase: 'idle' });
        dispatchError({ type: 'CLEAR', origin: 'compaction' });
        if (outcome.status === 'unchanged') {
          setStatusMessage(formatUnchangedReason(outcome.detail));
        }
      },
      onCompactingFailed: (error, _compactionId) => {
        if (!isCurrentAgent()) return;
        setCompactionPhase({ phase: 'failed' });
        dispatchError({ type: 'SET', origin: 'compaction', message: error });
      },
      onSessionCompaction: (metadata) => {
        if (!isCurrentAgent()) return;
        setCompactionMetadata(metadata);
      },
      onToolUpdate: (patch: ToolCallUpdatePatch) => {
        if (!isCurrentAgent()) return;
        dispatchToolUpdate({ type: 'TOOL_UPDATE', patch });
      },
      onHistoryReasoning: () => {
        if (!isCurrentAgent()) return;
        setHasHistoryReasoning(true);
      },
      onToolCoalesceKey: (toolCallId, key) => {
        if (!isCurrentAgent()) return;
        setCoalesceKeys((prev) => withLiveCoalesceKey(prev, toolCallId, key));
      },
      onHistoryToolCoalesce: (keys, resultIds) => {
        if (!isCurrentAgent()) return;
        setCoalesceKeys((prev) => withHistoryCoalesce(prev, keys, resultIds));
      },
    });
    currentAgentRef.current = agentInstance;
    return agentInstance;
  }, [agentName, sessionId, onHandoff, addHydratedApproval]);

  useEffect(() => {
    currentAgentRef.current = agent;
    return () => {
      if (currentAgentRef.current === agent) {
        currentAgentRef.current = null;
      }
      agent.abortActiveRuns();
    };
  }, [agent]);

  const runtime = useAgUiRuntime({
    agent,
    adapters: {
      attachments,
    }
  });

  useEffect(() => {
    setStatusText(null);
    setErrorText(null);
    clearNotices();
    setStatusMessage(null);
    setCompactionMetadata(null);
    setCompactionPhase({ phase: 'idle' });
    dispatchSubAgentEvent({ type: 'RESET' });
    dispatchAttachments({ type: 'RESET', agent: agentName, session: sessionId });
    dispatchToolUpdate({ type: 'RESET' });
    dispatchSurfaces({ type: 'RESET' });
    clearHydratedApprovals();
    clearPendingInteraction();
    setHasHistoryReasoning(false);
    setCoalesceKeys(EMPTY_TOOL_COALESCE_KEYS);
  }, [agentName, sessionId, setErrorText, clearHydratedApprovals, clearPendingInteraction, clearNotices]);

  const subAgentContext = useMemo(() => ({
    notes: subAgentState.notes,
    openSession: onOpenSubAgent,
    dispatch: dispatchSubAgentEvent,
  }), [onOpenSubAgent, subAgentState.notes, dispatchSubAgentEvent]);

  const sessionNavigationContext = useMemo(() => ({
    navigateSession: onNavigateSession ?? onOpenSubAgent,
  }), [onNavigateSession, onOpenSubAgent]);

  const messageAttachmentsContext = useMemo(() => ({
    agent: agentName,
    session: sessionId,
    attachmentsByMessageId: attachmentsState.attachmentsByMessageId,
  }), [agentName, sessionId, attachmentsState.attachmentsByMessageId]);

  const compactionMetadataContextValue = useMemo(() => ({
    metadata: compactionMetadata,
    agent: agentName,
    session: sessionId,
  }), [compactionMetadata, agentName, sessionId]);

  const a2uiSurfacesContextValue = useMemo(() => {
    const allSurfaces = Array.from(surfacesState.values());
    return {
      agentName,
      sessionId,
      surfaces: surfacesState,
      getSurfacesForToolCall: (toolCallId: string) =>
        allSurfaces.filter((s) => s.toolCallId === toolCallId),
      unattachedSurfaces: allSurfaces.filter((s) => !s.toolCallId),
      updateSurfaceResolution: (
        surfaceId: string,
        publishSeq: number,
        resolution: A2uiSurfaceResolution
      ) => {
        dispatchSurfaces({
          type: 'SURFACE_RESOLVED',
          surfaceId,
          publishSeq,
          resolution,
        });
      },
    };
  }, [agentName, sessionId, surfacesState]);

  const pendingContextValue = useMemo(() => ({
    statusText, setStatusText, errorText, setErrorText,
    notices, clearNotices, statusMessage, setStatusMessage,
    hydratedApprovals, addHydratedApproval, clearHydratedApprovals, removeHydratedApproval,
    pendingInteraction, setPendingInteraction, clearPendingInteraction, clearPendingInteractionIfMatch
  }), [
    statusText, errorText, setErrorText, notices, clearNotices, statusMessage,
    hydratedApprovals, addHydratedApproval, clearHydratedApprovals, removeHydratedApproval,
    pendingInteraction, setPendingInteraction, clearPendingInteraction, clearPendingInteractionIfMatch,
  ]);

  const usageContextValue = useMemo(() => ({
    usage, toolSummaries, toolUpdates: toolUpdatesState, coalesceKeys,
  }), [usage, toolSummaries, toolUpdatesState, coalesceKeys]);

  return (
    <HistoryReasoningSupportContext.Provider value={hasHistoryReasoning}>
    <CancellationContext.Provider value={cancellation}>
    <CompactionContext.Provider value={compactionPhase}>
    <CompactionMetadataContext.Provider value={compactionMetadataContextValue}>
    <SessionNavigationContext.Provider value={sessionNavigationContext}>
    <SubAgentNotesContext.Provider value={subAgentContext}>
    <MessageAttachmentsContext.Provider value={messageAttachmentsContext}>
    <A2uiSurfacesContext.Provider value={a2uiSurfacesContextValue}>
      <PendingContext.Provider value={pendingContextValue}>
        <UsageContext.Provider value={usageContextValue}>
          <AssistantRuntimeProvider key={`${agentName}:${sessionId}`} runtime={runtime}>
            {/* Passive listener for existing sessions: when !isFreshSession, we follow the
                session-updated stream and hydrate without re-executing. The first message
                of a fresh session uses streaming runAgent (composerRuntime.send). */}
            <RuntimeSessionSubscriber
              enabled={!isFreshSession}
              eventsUrl={`/v1/agents/${encodeURIComponent(agentName)}/sessions/${encodeURIComponent(sessionId)}/events`}
              onReadUpdated={onReadUpdated}
              syncOwner={agent}
              isSyncBlocked={() => agent.isSyncBlocked()}
              isSyncExhausted={() => agent.isSyncExhausted()}
              subscribeSyncState={(listener) => agent.subscribeSyncState(listener)}
            />
            {children}
          </AssistantRuntimeProvider>
        </UsageContext.Provider>
      </PendingContext.Provider>
    </A2uiSurfacesContext.Provider>
    </MessageAttachmentsContext.Provider>
    </SubAgentNotesContext.Provider>
    </SessionNavigationContext.Provider>
    </CompactionMetadataContext.Provider>
    </CompactionContext.Provider>
    </CancellationContext.Provider>
    </HistoryReasoningSupportContext.Provider>
  );
};
