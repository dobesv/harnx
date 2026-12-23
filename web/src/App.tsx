import { useEffect, useRef, useContext, useState, useCallback, useMemo } from 'react';
import {
  ThreadPrimitive,
  MessagePrimitive,
  ComposerPrimitive,
  type Attachment,
  useAui,
  useAuiState,
  useThreadViewportStore,
} from '@assistant-ui/react';
import { FoldableToolCallCard } from './FoldableToolCallCard';
import {
  ToolFoldContext,
  ToolGroupExpansionContext,
  useThreadToolFold,
  useToolGroupExpansionState,
} from './ToolFoldContext';
import { isMessageFullyFolded, type FoldPart } from './toolCoalescing';
import { ReasoningPartAdapter } from './components/ReasoningPartAdapter';
import { MessageTextPart } from './components/MessageTextPart';
import { RuntimeNoteBlock } from './components/RuntimeNoteBlock';
import { useAgUiDisplayExtras, useAgUiInterrupts } from '@assistant-ui/react-ag-ui';
import { agUiMessageId } from './agUiMessageId';
import {
  extractLiteralMessageText,
  getMessageRuntimeNoteLabel,
  type HarnxDisplaySidecar,
} from './runtimeNoteDisplay';
import { ChatProvider, attachmentToMessageParts } from './ChatProvider';
import type { PendingInteraction } from './harnxCustomEvents';
import { PendingContext, type HydratedPendingApproval } from './PendingContext';
import { UsageContext, type UsageData } from './UsageContext';
import { SubAgentNotesContext } from './SubAgentNotesContext';
import { SubAgentSessionNotes } from './SubAgentSessionNotes';
import { MessageAttachments } from './MessageAttachments';
import { sendPrompt, submitHitlDecision, submitInteractionResponse, InteractionResponseError, uploadAttachment, markRead, markUnread } from './api';
import { A2UIForm } from './a2ui/A2UIForm';
import { UrlInteractionBody } from './UrlInteractionBody';
import { A2uiSurfaceCard } from './a2ui/A2uiSurfaceCard';
import { useA2uiSurfaces } from './a2ui/A2uiSurfacesContext';
import { buildData, defaultValue, inputFields } from './a2ui/buildData';
import { CancellationContext, type CancellationControl } from './CancellationContext';
import { CompactionContext } from './CompactionContext';
import { useCompactionMetadata } from './CompactionMetadataContext';
import { CompactionMarker } from './CompactionMarker';
import type { Agent, SessionRef } from './types';
import { useAgentSessions } from './useAgentSessions';
import { AttachIcon, SendIcon, StopIcon } from './icons';
import { CidDocumentProvider } from './CidDocumentProvider';
import { ArchivedHistoryProvider } from './ArchivedHistoryProvider';
import { AgentDropdown, SessionDropdown, AgentSessionMenu } from './composer/AgentSessionMenu';
import { ConnectionBanner } from './ConnectionBanner';
import { useConnectionStatus, useRetryCountdownSeconds } from './useConnectionStatus';
import { isAbortError } from './httpClient';
import { createPendingPrompt, pendingUserMessageIds, reconcilePendingPrompts, type PendingPrompt, type PendingPromptsState } from './pendingPrompts';
import { usePendingSessionPrompts } from './usePendingSessionPrompts';
import { SessionCard, compareSessionsUnreadFirst } from './SessionCard';
import { SessionLoadMore } from './SessionLoadMore';
import { PendingAttachment as MyAttachment } from './PendingAttachment';
import './chat.css';

// Activate a click-like handler from keyboard (Enter / Space) so div-based
// "button" affordances (picker cards) are usable without mouse.
function activateOnKey(e: React.KeyboardEvent, action: () => void) {
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    action();
  }
}

function formatTokenCount(value: number | undefined) {
  if (value === undefined) return '';
  return value.toLocaleString();
}

const MESSAGE_CONTENT_COMPONENTS = {
  Text: MessageTextPart,
  Reasoning: ReasoningPartAdapter,
  tools: { Fallback: FoldableToolCallCard },
};

export const MessageContent = () => (
  <MessagePrimitive.Content components={MESSAGE_CONTENT_COMPONENTS} />
);

// eslint-disable-next-line react-refresh/only-export-components
export const MyMessage = () => {
  const messageId = useAuiState((s) => agUiMessageId(s.message));
  const displayExtras = useAgUiDisplayExtras<HarnxDisplaySidecar>();
  const compactionContext = useCompactionMetadata();
  const compactionMetadata =
    displayExtras !== undefined
      ? displayExtras.compactionMetadata
      : (compactionContext?.metadata ?? null);
  if (compactionMetadata && compactionMetadata.message_id === messageId) {
    return <CompactionMarker metadata={compactionMetadata} />;
  }
  return <ChatMessage />;
};

/**
 * The thread's messages with consecutive same-key tool calls folded: the fold
 * and each run's expanded state live here so every message and tool card
 * sees the same view.
 */
// eslint-disable-next-line react-refresh/only-export-components
export const ThreadMessages = () => {
  const threadMessages = useAuiState(s => s.thread.messages);
  const toolFold = useThreadToolFold(threadMessages);
  const groupExpansion = useToolGroupExpansionState();
  return (
    <ToolFoldContext.Provider value={toolFold}>
      <ToolGroupExpansionContext.Provider value={groupExpansion}>
        <ThreadPrimitive.Messages components={{ Message: MyMessage }} />
      </ToolGroupExpansionContext.Provider>
    </ToolFoldContext.Provider>
  );
};

const ChatMessage = () => {
  const role = useAuiState((s) => s.message.role);
  const messageId = useAuiState((s) => agUiMessageId(s.message));
  const runtimeNoteLabel = useAuiState((s) => getMessageRuntimeNoteLabel(s.message));

  // An assistant message with no parts still gets .aui-message padding, so it
  // shows up as a blank gap in the transcript. The promptless subscribe that
  // hydrates a session leaves one behind: assistant-ui creates the message
  // when the run starts, and a run carrying only a transcript snapshot never
  // puts content in it. Streaming replies are unaffected -- they render as
  // soon as the first part arrives.
  const isEmpty = useAuiState(
    (s) => s.message.role === 'assistant' && s.message.content.length === 0,
  );
  const [systemExpanded, setSystemExpanded] = useState(false);
  const { notes, openSession } = useContext(SubAgentNotesContext);
  const fold = useContext(ToolFoldContext);
  const content = useAuiState((s) => s.message.content) as readonly FoldPart[] | undefined;

  // Sub-agent rows of a folded-away call move into its group's expanded list.
  const messageNotes = role === 'assistant'
    ? notes.filter((note) =>
        note.parentMessageId === messageId &&
        !(note.toolCallId !== undefined && fold.hidden.has(note.toolCallId)))
    : [];

  // A message whose only visible content is folded into a later card renders
  // nothing, so it leaves no blank gap.
  const fullyFolded = role === 'assistant' &&
    isMessageFullyFolded({ id: messageId, role, content: content ?? [] }, fold);

  if ((isEmpty || fullyFolded) && messageNotes.length === 0) return null;

  if (runtimeNoteLabel !== null) {
    return (
      <MessagePrimitive.Root
        className="aui-message aui-runtime-note-message"
        data-testid="runtime-note-row"
        data-wire-id={messageId}
      >
        <RuntimeNoteBlock
          key={messageId}
          label={runtimeNoteLabel}
          content={extractLiteralMessageText(content)}
          wireId={messageId}
        />
      </MessagePrimitive.Root>
    );
  }

  if (role === 'system') {
    return (
      <MessagePrimitive.Root className="aui-message aui-system-message">
        <details className="aui-system-message-details" open={systemExpanded} onToggle={(e) => setSystemExpanded((e.currentTarget as HTMLDetailsElement).open)}>
          <summary className="aui-system-message-summary" aria-label={systemExpanded ? 'Collapse system prompt' : 'Expand system prompt'}>
            {systemExpanded ? 'System prompt ▾' : 'System prompt ▸'}
          </summary>
          <div className="aui-message-content">
            <MessageContent />
          </div>
        </details>
      </MessagePrimitive.Root>
    );
  }

  const roleClass = role === 'user' ? 'aui-user-message' : 'aui-assistant-message';
  return (
    <MessagePrimitive.Root className={`aui-message ${roleClass}`}>
      <div className="aui-message-content">
        <MessageContent />
        <MessageAttachments messageId={messageId} />
      </div>
      <SubAgentSessionNotes notes={messageNotes} onOpen={openSession} />
    </MessagePrimitive.Root>
  );
};

const CANCELLATION_PHASE_LABELS: Record<string, string> = {
  idle: 'Stop',
  requesting: 'Interrupting…',
  failed: 'Interrupt failed — Retry',
};

const CancellationActions = ({ phase, stop }: Pick<CancellationControl, 'phase' | 'stop'>) => {
  const label = CANCELLATION_PHASE_LABELS[phase];
  const isDisabled = phase === 'requesting';

  if (phase === 'idle' || isDisabled) {
    return (
      <button
        type="button"
        className="aui-cancel-button aui-composer-icon-btn"
        disabled={isDisabled}
        onClick={() => void stop()}
        aria-label={label}
        title={label}
      >
        {isDisabled ? (
          <span className="aui-spinner"><span></span></span>
        ) : (
          <StopIcon />
        )}
        <span className="aui-visually-hidden">{label}</span>
      </button>
    );
  }

  return (
    <button
      type="button"
      className="aui-cancel-button aui-cancel-btn-text"
      onClick={() => void stop()}
      aria-label={label}
      title={label}
    >
      {label}
    </button>
  );
};

export const CancelButton = () => {
  const isRunning = useAuiState((s) => s.thread.isRunning);
  const cancellation = useContext(CancellationContext);
  if (!isRunning && cancellation.phase === 'idle') return null;
  return <CancellationActions {...cancellation} />;
};

export { PendingAttachment as MyAttachment } from "./PendingAttachment";

async function resolveOutofBandAttachmentRefs(
  attachments: readonly Attachment[],
  agentName: string,
  sessionId: string
): Promise<string[]> {
  const attachmentRefs: string[] = [];
  for (const att of attachments) {
    const parts = attachmentToMessageParts(att);
    let hasCid = false;
    for (const p of parts) {
      if (p.type === 'image' && typeof p.image === 'string') {
        attachmentRefs.push(p.image);
        hasCid = true;
      } else if (p.type === 'file' && typeof p.data === 'string') {
        attachmentRefs.push(p.data);
        hasCid = true;
      }
    }

    if (!hasCid && att.file) {
      const refs = await uploadAttachment(agentName, sessionId, att.file as File);
      attachmentRefs.push(...refs);
    }
  }
  return attachmentRefs;
}

function handleSendFailure({
  err,
  setErrorText,
  setIsSending,
  focusAndResize,
}: {
  err: unknown;
  setErrorText: (text: string | null) => void;
  setIsSending: (sending: boolean) => void;
  focusAndResize: () => void;
}): void {
  if (!isAbortError(err)) {
    console.error('Failed to send prompt or upload attachments out of band', err);
    setErrorText(err instanceof Error ? err.message : String(err));
  }
  setIsSending(false);
  focusAndResize();
}

async function clearAcceptedPrompt({
  resetComposerInput,
  setErrorText,
  setIsSending,
  attachments,
  setBlockedAttachmentIds,
}: {
  resetComposerInput: () => Promise<void>,
  setErrorText: (text: string | null) => void,
  setIsSending: (sending: boolean) => void,
  attachments: readonly Attachment[],
  setBlockedAttachmentIds: (ids: Set<string>) => void,
}): Promise<void> {
  try {
    await resetComposerInput();
  } catch (error) {
    console.error('Prompt queued, but composer cleanup failed', error);
    setBlockedAttachmentIds(new Set(attachments.map((attachment) => attachment.id)));
    setErrorText('Message queued, but the composer could not be cleared. Remove any remaining attachments before sending again.');
  } finally {
    setIsSending(false);
  }
}

function recordAcceptedPrompt(
  result: { message_id?: string | null } | undefined,
  text: string,
  attachments: readonly Attachment[],
  onPromptQueued: (prompt: PendingPrompt) => void,
): void {
  onPromptQueued(createPendingPrompt(text, attachments, result?.message_id ?? null));
}

function useComposerMarkRead({
  agentName,
  sessionId,
  isUnread,
  onMarkRead,
}: {
  agentName: string;
  sessionId: string;
  isUnread?: boolean;
  onMarkRead?: () => void;
}) {
  const markedReadRef = useRef(false);
  const isMarkingReadRef = useRef(false);

  // Reset markedReadRef if sessionId changes or isUnread transitions from false to true
  const prevUnreadRef = useRef(isUnread);
  const prevSessionIdRef = useRef(sessionId);
  useEffect(() => {
    if (prevSessionIdRef.current !== sessionId) {
      prevSessionIdRef.current = sessionId;
      markedReadRef.current = false;
    }
    if (!prevUnreadRef.current && isUnread) {
      markedReadRef.current = false;
    }
    prevUnreadRef.current = isUnread;
  }, [sessionId, isUnread]);

  const triggerMarkRead = useCallback(() => {
    if (!isUnread) return;
    if (markedReadRef.current) return;
    if (isMarkingReadRef.current) return;
    markedReadRef.current = true;
    isMarkingReadRef.current = true;
    markRead(agentName, sessionId)
      .then(() => {
        onMarkRead?.();
      })
      .catch((err) => {
        console.error('Failed to mark session as read', err);
        // On failure, allow retry
        markedReadRef.current = false;
      })
      .finally(() => {
        isMarkingReadRef.current = false;
      });
  }, [isUnread, agentName, sessionId, onMarkRead]);

  return triggerMarkRead;
}

export const MyComposer = ({
  agentName,
  sessionId,
  isUnread,
  onMarkRead,
  isFreshSession,
  markSessionNotFresh,
  onSwitchAgent,
  onSwitchSession,
  switchAgentHref,
  switchSessionHref,
  onPromptQueued = () => {},
}: {
  agentName: string;
  sessionId: string;
  isUnread?: boolean;
  onMarkRead?: () => void;
  isFreshSession: boolean;
  markSessionNotFresh: (sessionId: string) => void;
  onSwitchAgent: () => void;
  onSwitchSession: () => void;
  switchAgentHref: string;
  switchSessionHref: string;
  onPromptQueued?: (prompt: PendingPrompt) => void;
}) => {
  const { setErrorText, clearNotices } = useContext(PendingContext);
  const { phase } = useContext(CancellationContext);
  const interrupting = phase === 'requesting';
  const composerRuntime = useAui().composer;
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const [isSending, setIsSending] = useState(false);
  const [blockedAttachmentIds, setBlockedAttachmentIds] = useState<Set<string>>(() => new Set());
  const composerAttachments = useAuiState(s => s.composer?.attachments);

  const triggerMarkRead = useComposerMarkRead({ agentName, sessionId, isUnread, onMarkRead });
  const viewportStore = useThreadViewportStore({ optional: true });

  const resizeTextarea = useCallback((el: HTMLTextAreaElement | null) => {
    if (!el) return;
    el.style.height = 'auto';
    const maxHeight = parseFloat(getComputedStyle(el).maxHeight) || Infinity;
    const contentHeight = el.scrollHeight;
    if (contentHeight > maxHeight) {
      el.style.height = `${maxHeight}px`;
      el.style.overflowY = 'auto';
    } else {
      el.style.height = `${contentHeight}px`;
      el.style.overflowY = 'hidden';
    }
  }, []);

  const setTextareaRef = useCallback((el: HTMLTextAreaElement | null) => {
    textareaRef.current = el;
    resizeTextarea(el);
  }, [resizeTextarea]);

  // Collapse the textarea back to its single-line, no-scrollbar state.
  // Deferred to the next frame so it runs after React has cleared the input
  // value in the DOM; otherwise height/scrollHeight would be measured against
  // the stale (pre-clear) content and the textarea would stay expanded.
  const collapseTextarea = useCallback(() => {
    requestAnimationFrame(() => {
      const textarea = textareaRef.current;
      if (!textarea) return;
      textarea.style.height = 'auto';
      textarea.style.overflowY = 'hidden';
    });
  }, []);

  const resetComposerInput = useCallback(async () => {
    composerRuntime.setText('');
    await composerRuntime.clearAttachments();
    collapseTextarea();
  }, [composerRuntime, collapseTextarea]);

  const submissionDisabled = isSending || interrupting || !!composerAttachments?.some(att => blockedAttachmentIds.has(att.id));
  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (submissionDisabled) return;
    triggerMarkRead();
    setErrorText(null);

    const state = composerRuntime.getState();
    const text = state.text.trim();
    if (!text && state.attachments.length === 0) return;
    clearNotices?.();

    if (isFreshSession) {
      // Fresh session: streaming POST via runAgent (composerRuntime.send).
      // Only the first message follows this path; subsequent messages go out-of-band
      // via session/prompt while RuntimeSessionSubscriber passively follows the stream.
      // See design note (#1761 Option A) for why we must NOT optimistically append
      // the user row to the thread — RuntimeSessionSubscriber.startRun({parentId})
      // would resend it and the server would treat an unknown client id as a new turn.
      if (state.attachments.some((a: Attachment) => a.status?.type !== 'complete')) return;
      composerRuntime.send();
      markSessionNotFresh(sessionId);
      collapseTextarea();
    } else {
      // Existing session: JSON-RPC session/prompt (no runAgent).
      // Attaches to the existing stream via RuntimeSessionSubscriber.startRun({parentId}),
      // which hydrates the server-authored user row without re-execution.
      setIsSending(true);
      const savedAttachments = state.attachments;

      // assistant-ui (0.15.18) only uploads attachments inside composerRuntime.send().
      // addAttachment() merely marks them as 'running' — the adapter.send() call that
      // produces the CID happens during send(). Since this out-of-band path deliberately
      // avoids composerRuntime.send(), we must upload fresh attachments ourselves.
      // Attachments retained from a previous send already have CIDs in .content.
      const doSend = async () => {
        const attachmentRefs = await resolveOutofBandAttachmentRefs(savedAttachments, agentName, sessionId);
        const result = await sendPrompt(agentName, sessionId, { text, attachmentRefs });
        // The server may queue this behind a long run. Show the accepted prompt
        // locally until its server-authored row is hydrated, then let the user
        // compose another message without waiting for that run to finish.
        recordAcceptedPrompt(result, text, savedAttachments, onPromptQueued);
        // Existing-session sends bypass composerRuntime.send() and the viewport
        // keeps scrollToBottomOnRunStart={false} so passive hydration never jumps;
        // restore bottom-follow explicitly only once session/prompt accepts.
        viewportStore?.getState().scrollToBottom();
        await clearAcceptedPrompt({ resetComposerInput, setErrorText, setIsSending, attachments: savedAttachments, setBlockedAttachmentIds });
      };

      doSend().catch(err => {
        handleSendFailure({
          err,
          setErrorText,
          setIsSending,
          focusAndResize: () => {
            requestAnimationFrame(() => {
              textareaRef.current?.focus();
              resizeTextarea(textareaRef.current);
            });
          },
        });
      });
    }
  };

  
  const placeholder = 'Type a message...';
  const menuProps = { agentName, sessionId, unread: isUnread, switchAgentHref, switchSessionHref, onSwitchAgent, onSwitchSession };
  const sendLabel = 'Send';

  return (
    <ComposerPrimitive.Root className="aui-composer" onSubmit={handleSubmit}>
      <div className="aui-composer-attachments" role="group" aria-label="Pending attachments">
        <ComposerPrimitive.Attachments components={{ Attachment: MyAttachment }} />
      </div>
      <ComposerPrimitive.Input
        className="aui-composer-input"
        placeholder={placeholder}
        render={
          <textarea
            disabled={submissionDisabled}
            ref={setTextareaRef}
            rows={1}
            onInput={(e) => {
              triggerMarkRead();
              resizeTextarea(e.currentTarget);
            }}
          />
        }
      />
      <div className="aui-composer-controls">
        <ComposerPrimitive.AddAttachment disabled={submissionDisabled} className="aui-composer-add-attachment aui-composer-icon-btn" aria-label="Attach file" title="Attach file">
          <AttachIcon />
          <span className="aui-visually-hidden">Attach file</span>
        </ComposerPrimitive.AddAttachment>
        
        <div className="aui-composer-controls-desktop">
          <AgentDropdown {...menuProps} />
          <SessionDropdown {...menuProps} />
        </div>
        <div className="aui-composer-controls-mobile">
          <AgentSessionMenu {...menuProps} />
        </div>
        
        <button disabled={submissionDisabled} type="submit" className="aui-composer-send aui-composer-icon-btn" aria-label={sendLabel} title={sendLabel}>
          {isSending ? <span className="aui-spinner"><span></span></span> : <SendIcon />}
          <span className="aui-visually-hidden">{sendLabel}</span>
        </button>
        <CancelButton />
      </div>
    </ComposerPrimitive.Root>
  );
};

const RunStateMonitor = ({ onRunFinish }: { onRunFinish: () => void }) => {
  const isRunning = useAuiState(s => s.thread.isRunning);
  const wasRunning = useRef(isRunning);
  useEffect(() => {
    if (wasRunning.current && !isRunning) {
      onRunFinish();
    }
    wasRunning.current = isRunning;
  }, [isRunning, onRunFinish]);
  return null;
};

type StatusIndicatorTextArgs = {
  compacting: boolean;
  phase: CancellationControl['phase'];
  isRunning: boolean;
  statusText: string | null;
  statusMessage: string | null;
};

function statusIndicatorText({
  compacting,
  phase,
  isRunning,
  statusText,
  statusMessage,
}: StatusIndicatorTextArgs): string | undefined {
  if (compacting) return 'Compacting…';
  if (phase === 'requesting') return 'Interrupting…';
  if (isRunning) return statusText || 'Running…';
  return statusMessage || statusText || undefined;
}

export const StatusIndicator = ({ isRunning, statusText }: { isRunning: boolean, statusText: string | null }) => {
  const { phase } = useContext(CancellationContext);
  const compaction = useContext(CompactionContext);
  const { statusMessage } = useContext(PendingContext);

  const compacting = compaction.phase === 'compacting';
  const showSpinner = compacting || (isRunning && phase !== 'failed');
  const text = statusIndicatorText({ compacting, phase, isRunning, statusText, statusMessage });

  return (
    <div className="aui-status-left">
      {showSpinner ? (
        <span className="aui-spinner"><span></span></span>
      ) : (
        <span className="aui-idle-dot"></span>
      )}
      <span className="aui-status-text">{text}</span>
    </div>
  );
};

const UsageItem = ({ icon, label, value }: { icon: string, label: string, value: string }) => (
  <span className="aui-status-usage-item" title={label} aria-label={`${label}: ${value}`}>
    <span className="aui-status-usage-icon" aria-hidden="true">{icon}</span>
    <span>{value}</span>
  </span>
);

const UsageIndicator = ({ usage }: { usage: UsageData }) => {
  const roundedContextPercent = usage.context_percent !== undefined ? Math.round(usage.context_percent) : undefined;

  return (
    <div className="aui-status-usage">
      <UsageItem icon="↘" label="Input tokens" value={formatTokenCount(usage.input)} />
      <UsageItem icon="↗" label="Output tokens" value={formatTokenCount(usage.output)} />
      {usage.cached ? <UsageItem icon="◌" label="Cached tokens" value={formatTokenCount(usage.cached)} /> : null}
      {usage.context_tokens !== undefined && (
        <UsageItem
          icon="◔"
          label="Context usage"
          value={`${formatTokenCount(usage.context_tokens)}${roundedContextPercent !== undefined ? ` (${roundedContextPercent}%)` : ''}`}
        />
      )}
    </div>
  );
};

export const StatusBar = () => {
  const { statusText, statusMessage } = useContext(PendingContext);
  const { usage } = useContext(UsageContext);
  const compaction = useContext(CompactionContext);
  const isRunning = useAuiState(s => s.thread.isRunning);

  return (
    <div role="status" aria-live="polite" aria-atomic="true">
      {(isRunning || usage || statusText || statusMessage || compaction.phase === 'compacting') && (
        <div className="aui-status-bar">
          <StatusIndicator isRunning={isRunning} statusText={statusText} />
          {usage && <UsageIndicator usage={usage} />}
        </div>
      )}
    </div>
  );
};

export const NoticeList = () => {
  const { notices } = useContext(PendingContext);
  return (
    <div role="log" aria-label="Notices" className="aui-notices">
      {notices?.map(({ level, message }) => (
        <div key={`${level}:${message}`} className={level === 'error' ? 'aui-error' : 'aui-warning'}>
          {message}
        </div>
      ))}
    </div>
  );
};

export const SendErrorIndicator = () => {
  const { errorText } = useContext(PendingContext);
  if (!errorText) return null;
  return (
    <div role="alert" aria-live="assertive" className="aui-error" data-testid="send-error">
      {errorText}
    </div>
  );
};

function canAddInterrupt(
  toolCallId: string | undefined,
  seen: Set<string>,
  resolved: Set<string>,
  pendingInteractionToolCallId?: string
): toolCallId is string {
  if (!toolCallId) return false;
  if (seen.has(toolCallId)) return false;
  if (resolved.has(toolCallId)) return false;
  if (pendingInteractionToolCallId && toolCallId === pendingInteractionToolCallId) return false;
  return true;
}

function getInterruptSummary(i: { toolCallId: string; message?: string; reason?: string }): string {
  return i.message || i.reason || i.toolCallId;
}

function appendHydratedApprovals(
  items: Array<{ toolCallId: string; summary: string }>,
  seen: Set<string>,
  hydratedApprovals: HydratedPendingApproval[],
  resolvedToolCallIds: Set<string>
): void {
  for (const a of hydratedApprovals) {
    if (resolvedToolCallIds.has(a.toolCallId)) continue;
    items.push(a);
    seen.add(a.toolCallId);
  }
}

function appendLiveInterrupts(
  items: Array<{ toolCallId: string; summary: string }>,
  seen: Set<string>,
  interrupts: ReadonlyArray<{ toolCallId?: string; message?: string; reason?: string }>,
  resolvedToolCallIds: Set<string>,
  pendingInteractionToolCallId?: string
): void {
  for (const i of interrupts) {
    if (!canAddInterrupt(i.toolCallId, seen, resolvedToolCallIds, pendingInteractionToolCallId)) continue;
    items.push({ toolCallId: i.toolCallId, summary: getInterruptSummary(i as any) });
    seen.add(i.toolCallId);
  }
}

function collectPendingInterruptItems(
  hydratedApprovals: HydratedPendingApproval[],
  interrupts: ReadonlyArray<{ toolCallId?: string; message?: string; reason?: string }>,
  resolvedToolCallIds: Set<string>,
  pendingInteractionToolCallId?: string
): Array<{ toolCallId: string; summary: string }> {
  const items: Array<{ toolCallId: string; summary: string }> = [];
  const seen = new Set<string>();
  appendHydratedApprovals(items, seen, hydratedApprovals, resolvedToolCallIds);
  appendLiveInterrupts(items, seen, interrupts, resolvedToolCallIds, pendingInteractionToolCallId);
  return items;
}

function handleHitlDecisionError(err: unknown, setErrorText: (text: string | null) => void): void {
  if (!isAbortError(err)) {
    console.error('Failed to submit decision', err);
    setErrorText(err instanceof Error ? err.message : String(err));
  }
}

export const InteractionUI = ({
  agentName,
  sessionId,
  interaction,
  onResolved,
}: {
  agentName: string;
  sessionId: string;
  interaction: PendingInteraction;
  onResolved?: (interactionId: string, requestSeq: number) => void;
}) => {
  const { setStatusText, setErrorText } = useContext(PendingContext);
  const [submitting, setSubmitting] = useState(false);
  const [note, setNote] = useState('');
  const [error, setError] = useState<string | null>(null);

  const isA2ui = interaction.kind === 'a2ui';
  const isConfirm = interaction.kind === 'confirm';
  const isUrl = interaction.kind === 'url';
  const isSupported = isConfirm || isA2ui || isUrl;

  const initFormValues = useCallback((): Record<string, unknown> => {
    if (interaction.kind === 'a2ui' && interaction.payload) {
      const initial: Record<string, unknown> = {};
      for (const field of inputFields(interaction.payload)) {
        initial[field.key] = defaultValue(
          interaction.payload,
          field.path,
          field.kind === 'ChoicePicker'
        );
      }
      return initial;
    }
    return {};
  }, [interaction.kind, interaction.payload]);

  const [formValues, setFormValues] = useState<Record<string, unknown>>(initFormValues);

  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // In case the component is reused without unmounting, reset state on identity change
  const activeIdentity = `${agentName}:${sessionId}:${interaction.interactionId}:${interaction.requestSeq}`;
  const [renderedIdentity, setRenderedIdentity] = useState(activeIdentity);
  if (renderedIdentity !== activeIdentity) {
    setRenderedIdentity(activeIdentity);
    setSubmitting(false);
    setNote('');
    setError(null);
    setFormValues(initFormValues());
  }

  const scopeRef = useRef({
    agentName,
    sessionId,
    interactionId: interaction.interactionId,
    requestSeq: interaction.requestSeq,
  });
  scopeRef.current = {
    agentName,
    sessionId,
    interactionId: interaction.interactionId,
    requestSeq: interaction.requestSeq,
  };

  const handleResponse = async (action: string) => {
    const submittingAgent = agentName;
    const submittingSession = sessionId;
    const submittingId = interaction.interactionId;
    const submittingSeq = interaction.requestSeq;
    setError(null);
    setErrorText(null);
    setSubmitting(true);
    try {
      const trimmedNote = note.trim();
      let data: Record<string, unknown> = {};
      if (action !== 'deny' && isA2ui && interaction.payload) {
        data = buildData(interaction.payload, action, formValues);
      }
      const res = await submitInteractionResponse(submittingAgent, submittingSession, {
        interactionId: submittingId,
        requestSeq: submittingSeq,
        response: {
          action,
          data,
          // Decision 6: a url response carries the action alone — no note.
          note: isUrl ? undefined : trimmedNote || undefined,
        },
      });

      if (!mountedRef.current) return;
      if (
        scopeRef.current.agentName !== submittingAgent ||
        scopeRef.current.sessionId !== submittingSession
      ) {
        return;
      }

      const stillCurrent =
        scopeRef.current.interactionId === submittingId &&
        scopeRef.current.requestSeq === submittingSeq;

      if (stillCurrent) {
        if (res && res.outcome === 'already_applied') {
          setStatusText('This interaction was already resolved elsewhere.');
        }
        setNote('');
        onResolved?.(submittingId, submittingSeq);
      }
    } catch (err: unknown) {
      if (!mountedRef.current) return;
      if (
        scopeRef.current.agentName !== submittingAgent ||
        scopeRef.current.sessionId !== submittingSession
      ) {
        return;
      }

      const stillCurrent =
        scopeRef.current.interactionId === submittingId &&
        scopeRef.current.requestSeq === submittingSeq;

      if (stillCurrent && !isAbortError(err)) {
        let msg: string;
        if (err instanceof InteractionResponseError) {
          msg = err.outcome
            ? `Interaction response rejected: ${err.outcome}`
            : err.message;
        } else if (err instanceof Error) {
          msg = err.message;
        } else {
          msg = String(err);
        }
        setError(msg);
        setErrorText(msg);
      }
    } finally {
      if (
        mountedRef.current &&
        scopeRef.current.agentName === submittingAgent &&
        scopeRef.current.sessionId === submittingSession &&
        scopeRef.current.interactionId === submittingId &&
        scopeRef.current.requestSeq === submittingSeq
      ) {
        setSubmitting(false);
      }
    }
  };

  return (
    <div className="aui-interrupts-batch" data-testid="pending-interaction-card">
      <h4 className="aui-interrupts-title">Action Required: {isConfirm ? 'Confirm' : 'Interaction'}</h4>
      <div className="aui-interrupt" data-testid="pending-interaction">
        {isConfirm && (
          <p className="aui-interrupt-message">
            <strong>{interaction.message}</strong>
          </p>
        )}

        {isUrl && (
          <>
            <p className="aui-interrupt-message">
              <strong>{interaction.message}</strong>
            </p>
            <UrlInteractionBody interaction={interaction} />
          </>
        )}

        {!isSupported && (
          <>
            <p className="aui-interrupt-message">
              <strong>{interaction.message}</strong>
            </p>
            <div
              className="aui-interrupt-unsupported"
              role="alert"
              style={{ color: '#c62828', marginTop: '8px', marginBottom: '8px', fontWeight: 500 }}
            >
              not supported by this client
            </div>
          </>
        )}

        {isA2ui &&
          (interaction.payload ? (
            <A2UIForm
              payload={interaction.payload}
              values={formValues}
              onValueChange={(key, val) =>
                setFormValues((prev) => ({ ...prev, [key]: val }))
              }
              onAction={(actionName) => handleResponse(actionName)}
              disabled={submitting}
            />
          ) : (
            <>
              <p className="aui-interrupt-message">
                <strong>{interaction.message}</strong>
              </p>
              <div
                className="aui-interrupt-unsupported"
                role="alert"
                style={{ color: '#c62828', marginTop: '8px', marginBottom: '8px', fontWeight: 500 }}
              >
                Unable to render form
              </div>
            </>
          ))}

        {/* url interactions carry no note: the stored response is the action alone. */}
        {!isUrl && (
          <div style={{ marginTop: '10px' }}>
            <label
              htmlFor="interaction-optional-note"
              style={{ display: 'block', fontSize: '0.9em', marginBottom: '4px' }}
            >
              Optional Note:
            </label>
            <input
              id="interaction-optional-note"
              type="text"
              value={note}
              onChange={(e) => setNote(e.target.value)}
              disabled={submitting}
              placeholder="Reason for approval or denial..."
              style={{ width: '100%', padding: '6px', boxSizing: 'border-box' }}
            />
          </div>
        )}

        {error && (
          <div
            role="alert"
            className="aui-interrupt-error"
            style={{ color: '#c62828', marginTop: '8px', fontSize: '0.9em' }}
          >
            {error}
          </div>
        )}

        <div className="aui-interrupt-actions" style={{ marginTop: '10px', display: 'flex', gap: '10px' }}>
          {isConfirm && (
            <button
              type="button"
              disabled={submitting}
              onClick={() => handleResponse('approve')}
              className="aui-interrupt-submit"
              style={{
                backgroundColor: '#2e7d32',
                color: 'white',
                padding: '6px 12px',
                border: 'none',
                borderRadius: '4px',
                cursor: 'pointer',
              }}
            >
              Approve
            </button>
          )}
          {isUrl && (
            <button
              type="button"
              disabled={submitting}
              onClick={() => handleResponse('continue')}
              className="aui-interrupt-submit"
              data-testid="url-interaction-continue"
              style={{
                backgroundColor: '#2e7d32',
                color: 'white',
                padding: '6px 12px',
                border: 'none',
                borderRadius: '4px',
                cursor: 'pointer',
              }}
            >
              Continue
            </button>
          )}
          {isUrl ? (
            <button
              type="button"
              disabled={submitting}
              onClick={() => handleResponse('cancel')}
              className="aui-interrupt-submit a2ui-btn-deny"
              data-testid="url-interaction-cancel"
              style={{
                backgroundColor: '#c62828',
                color: 'white',
                padding: '6px 12px',
                border: 'none',
                borderRadius: '4px',
                cursor: 'pointer',
              }}
            >
              Cancel
            </button>
          ) : (
            <button
              type="button"
              disabled={submitting}
              onClick={() => handleResponse('deny')}
              className="aui-interrupt-submit a2ui-btn-deny"
              style={{
                backgroundColor: '#c62828',
                color: 'white',
                padding: '6px 12px',
                border: 'none',
                borderRadius: '4px',
                cursor: 'pointer',
              }}
            >
              Deny
            </button>
          )}
        </div>

        {interaction.pendingCount > 0 && (
          <p className="aui-interrupt-note" style={{ fontSize: '0.85em', color: '#666', marginTop: '10px' }}>
            {interaction.pendingCount} more interaction{interaction.pendingCount !== 1 ? 's' : ''} awaiting response
          </p>
        )}
      </div>
    </div>
  );
};

export const BatchInterruptUI = ({ agentName, sessionId }: { agentName: string; sessionId: string }) => {
  const interrupts = useAgUiInterrupts();
  const {
    setStatusText,
    setErrorText,
    hydratedApprovals,
    removeHydratedApproval,
    pendingInteraction,
    setPendingInteraction,
    clearPendingInteractionIfMatch,
  } = useContext(PendingContext);
  const [submitting, setSubmitting] = useState(false);
  const [note, setNote] = useState('');
  const [resolvedToolCallIds, setResolvedToolCallIds] = useState<Set<string>>(() => new Set());

  const pendingItems = useMemo(
    () =>
      collectPendingInterruptItems(
        hydratedApprovals,
        interrupts,
        resolvedToolCallIds,
        pendingInteraction?.toolCallId
      ),
    [hydratedApprovals, interrupts, resolvedToolCallIds, pendingInteraction?.toolCallId]
  );

  if (pendingItems.length === 0) {
    if (pendingInteraction) {
      return (
        <InteractionUI
          key={`${agentName}:${sessionId}:${pendingInteraction.interactionId}:${pendingInteraction.requestSeq}`}
          agentName={agentName}
          sessionId={sessionId}
          interaction={pendingInteraction}
          onResolved={(id, seq) => {
            if (clearPendingInteractionIfMatch) {
              clearPendingInteractionIfMatch(id, seq);
            } else {
              setPendingInteraction?.((prev) =>
                prev && prev.interactionId === id && prev.requestSeq === seq ? null : prev
              );
            }
          }}
        />
      );
    }
    return null;
  }

  const currentItem = pendingItems[0];

  const handleDecision = async (approved: boolean) => {
    setErrorText(null);
    setSubmitting(true);
    try {
      const result = await submitHitlDecision(agentName, sessionId, {
        toolCallId: currentItem.toolCallId,
        approved,
        note: note.trim() || undefined
      });
      if (result && result.applied === false) {
        setStatusText('This approval was already resolved elsewhere.');
      }
      removeHydratedApproval(currentItem.toolCallId);
      setResolvedToolCallIds((prev) => new Set(prev).add(currentItem.toolCallId));
      setNote('');
    } catch (err) {
      handleHitlDecisionError(err, setErrorText);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="aui-interrupts-batch">
      <h4 className="aui-interrupts-title">Action Required: Approve Tool Call</h4>
      <div className="aui-interrupt" data-testid="hydrated-pending-approval">
        <p className="aui-interrupt-tool-name">
          Tool: <strong>{currentItem.summary}</strong>
        </p>
        
        <div style={{ marginTop: '10px' }}>
          <label htmlFor="hitl-optional-note" style={{ display: 'block', fontSize: '0.9em', marginBottom: '4px' }}>
            Optional Note:
          </label>
          <input
            id="hitl-optional-note"
            type="text"
            value={note}
            onChange={(e) => setNote(e.target.value)}
            disabled={submitting}
            placeholder="Reason for approval or denial..."
            style={{ width: '100%', padding: '6px', boxSizing: 'border-box' }}
          />
        </div>

        <div className="aui-interrupt-actions" style={{ marginTop: '10px', display: 'flex', gap: '10px' }}>
          <button
            type="button"
            disabled={submitting}
            onClick={() => handleDecision(true)}
            className="aui-interrupt-submit"
            style={{ backgroundColor: '#2e7d32', color: 'white', padding: '6px 12px', border: 'none', borderRadius: '4px', cursor: 'pointer' }}
          >
            Approve
          </button>
          <button
            type="button"
            disabled={submitting}
            onClick={() => handleDecision(false)}
            className="aui-interrupt-submit"
            style={{ backgroundColor: '#c62828', color: 'white', padding: '6px 12px', border: 'none', borderRadius: '4px', cursor: 'pointer' }}
          >
            Deny
          </button>
        </div>
        
        {pendingItems.length > 1 && (
          <p className="aui-interrupt-note" style={{ fontSize: '0.85em', color: '#666', marginTop: '10px' }}>
            {pendingItems.length - 1} more tool call{pendingItems.length - 1 !== 1 ? 's' : ''} awaiting approval
          </p>
        )}
      </div>
    </div>
  );
};

const MyThread = ({
  agentName,
  sessionId,
  isUnread,
  onMarkRead,
  isFreshSession,
  markSessionNotFresh,
  onRunFinish,
  onSwitchAgent,
  onSwitchSession,
  switchAgentHref,
  switchSessionHref,
  pendingState,
  updatePendingState,
}: {
  agentName: string;
  sessionId: string;
  isUnread?: boolean;
  onMarkRead?: () => void;
  isFreshSession: boolean;
  markSessionNotFresh: (sessionId: string) => void;
  onRunFinish: () => void;
  onSwitchAgent: () => void;
  onSwitchSession: () => void;
  switchAgentHref: string;
  switchSessionHref: string;
  pendingState: PendingPromptsState;
  updatePendingState: (update: (current: PendingPromptsState) => PendingPromptsState) => void;
}) => {
  const threadMessages = useAuiState(s => s.thread.messages);
  const { unattachedSurfaces } = useA2uiSurfaces();
  const isEmpty = threadMessages.length === 0;
  const userMessageIds = useMemo(
    () => pendingUserMessageIds(pendingState, threadMessages),
    [pendingState, threadMessages],
  );
  const reconciled = useMemo(
    () => reconcilePendingPrompts(pendingState, userMessageIds),
    [pendingState, userMessageIds],
  );
  useEffect(() => {
    // The transcript is external runtime state; retire acknowledged rows when it advances.
    // eslint-disable-next-line react/set-state-in-effect
    updatePendingState((current) => reconcilePendingPrompts(current, userMessageIds));
  }, [pendingState, userMessageIds, updatePendingState]);
  const onPromptQueued = useCallback((prompt: PendingPrompt) => {
    updatePendingState((current) => ({ prompts: [...current.prompts, prompt] }));
  }, [updatePendingState]);

  return (
    <ThreadPrimitive.Root className={`aui-thread ${isEmpty && reconciled.prompts.length === 0 && unattachedSurfaces.length === 0 ? 'aui-thread-empty' : ''}`}>
      <ThreadPrimitive.ViewportProvider>
        <RunStateMonitor onRunFinish={onRunFinish} />
        <div role="log" aria-label="Queued messages" aria-live="polite" aria-relevant="additions" className="aui-visually-hidden">
          {reconciled.prompts.map((prompt) => <div key={prompt.id}>Message accepted and queued.</div>)}
        </div>

        {(!isEmpty || reconciled.prompts.length > 0 || unattachedSurfaces.length > 0) && (
          <ThreadPrimitive.Viewport className="aui-thread-viewport" scrollToBottomOnRunStart={false}>
            <ThreadMessages />
            {unattachedSurfaces.map((surface) => (
              <A2uiSurfaceCard
                key={`${surface.surfaceId}:${surface.publishSeq}`}
                surface={surface}
                agentName={agentName}
                sessionId={sessionId}
              />
            ))}
            {reconciled.prompts.map((prompt) => (
              <div key={prompt.id} className="aui-message aui-user-message aui-queued-message">
                <div className="aui-message-content">{prompt.text}</div>
                {prompt.attachmentNames.map((name, index) => <div key={index}>{name}</div>)}
                <span className="aui-queued-label">Queued</span>
              </div>
            ))}
          </ThreadPrimitive.Viewport>
        )}

        <div className="aui-thread-bottom">
          <StatusBar />
          <BatchInterruptUI agentName={agentName} sessionId={sessionId} />
          <NoticeList />
          <SendErrorIndicator />
          <div className="aui-composer-container">
            <MyComposer
              agentName={agentName}
              sessionId={sessionId}
              isUnread={isUnread}
              onMarkRead={onMarkRead}
              isFreshSession={isFreshSession}
              markSessionNotFresh={markSessionNotFresh}
              onSwitchAgent={onSwitchAgent}
              onSwitchSession={onSwitchSession}
              switchAgentHref={switchAgentHref}
              switchSessionHref={switchSessionHref}
              onPromptQueued={onPromptQueued}
            />
          </div>
        </div>
      </ThreadPrimitive.ViewportProvider>
    </ThreadPrimitive.Root>
  );
};

export const AgentPickerConnecting = () => {
  const { nextRetryAt } = useConnectionStatus();
  const countdown = useRetryCountdownSeconds(nextRetryAt);

  const message =
    nextRetryAt != null && countdown != null
      ? `Reconnecting… retrying in ${countdown}s`
      : 'Connecting to server…';

  return (
    <div className="agents-connecting" role="status" data-testid="agents-connecting">
      <div className="aui-spinner" aria-hidden="true"><span /></div>
      <span>{message}</span>
    </div>
  );
};

export const AgentPicker = ({
  agents,
  agentsError,
  hasLoadedAgents,
  onSelect
}: {
  agents: Agent[];
  agentsError: string | null;
  hasLoadedAgents: boolean;
  onSelect: (agent: string) => void;
}) => (
  <div className="picker-container">
    <h2>Select an Agent</h2>
    {agentsError ? (
      <div role="alert" className="aui-error" data-testid="agents-error">{agentsError}</div>
    ) : !hasLoadedAgents ? (
      <AgentPickerConnecting />
    ) : agents.length === 0 ? (
      <p className="no-agents-msg">No agents found.</p>
    ) : (
      <div className="grid-list">
        {agents.map(a => (
          <div
            key={a.name}
            className="grid-item"
            role="button"
            tabIndex={0}
            onClick={() => onSelect(a.name)}
            onKeyDown={(e) => activateOnKey(e, () => onSelect(a.name))}
          >
            <h3>{a.name}</h3>
            {a.description && <p>{a.description}</p>}
          </div>
        ))}
      </div>
    )}
  </div>
);

export interface SessionPickerProps {
  agentName: string;
  sessions: SessionRef[];
  sessionsError: string | null;
  sessionsLoading: boolean;
  hasLoadedSessions: boolean;
  onRetry: () => void;
  onSelect: (id: string) => void;
  onNewChat: () => void;
  onBack: () => void;
  onToggleUnread?: (sessionId: string, currentUnread: boolean) => void;
  hasMore?: boolean;
  isLoadingMore?: boolean;
  loadMoreError?: string | null;
  onLoadMore?: () => void;
}

export const SessionPicker = ({
  agentName,
  sessions,
  sessionsError,
  sessionsLoading,
  hasLoadedSessions,
  onRetry,
  onSelect,
  onNewChat,
  onBack,
  onToggleUnread,
  hasMore,
  isLoadingMore,
  loadMoreError,
  onLoadMore,
}: SessionPickerProps) => {
  const sortedSessions = useMemo(() => {
    return [...sessions].sort(compareSessionsUnreadFirst);
  }, [sessions]);

  const containerRef = useRef<HTMLDivElement | null>(null);
  const showLoadMore = sortedSessions.length > 0 && Boolean(hasMore);

  return (
    <div className="picker-container" ref={containerRef}>
      <button className="back-button" onClick={onBack}>&larr; Back to agents</button>
      <h2>Sessions for {agentName}</h2>
      <div className="actions-bar">
        <button className="new-chat-button" onClick={onNewChat}>New Chat</button>
      </div>
      {sessionsLoading && !hasLoadedSessions ? (
        <p className="sessions-loading" role="status">Loading sessions…</p>
      ) : sessionsError ? (
        <div role="alert" className="aui-error" data-testid="sessions-error">
          <span>{sessionsError}</span>
          <button type="button" onClick={onRetry}>Retry</button>
        </div>
      ) : (
        <>
          <div className="grid-list sessions-grid">
            {sortedSessions.length === 0 ? (
              <p className="no-sessions-msg">No existing sessions found.</p>
            ) : (
              sortedSessions.map((s) => (
                <SessionCard
                  key={s.session_id}
                  session={s}
                  onSelect={onSelect}
                  onToggleUnread={onToggleUnread}
                />
              ))
            )}
          </div>
          {showLoadMore ? (
            <SessionLoadMore
              containerRef={containerRef}
              hasMore={hasMore}
              isLoadingMore={isLoadingMore}
              loadMoreError={loadMoreError}
              onLoadMore={onLoadMore}
            />
          ) : null}
        </>
      )}
    </div>
  );
};

export default function App() {
  const {
    agents,
    agentsError,
    hasLoadedAgents,
    sessions,
    sessionsError,
    sessionsLoading,
    hasLoadedSessions,
    hasMore,
    isLoadingMore,
    loadMoreError,
    loadMore,
    selectedAgent,
    selectedSessionId,
    refreshSessions,
    setSessionUnread,
    selectAgent,
    selectSession,
    newChat,
    clearAgent,
    clearSession,
    isFreshSession,
    markSessionNotFresh,
    navigateSession,
  } = useAgentSessions();
  const handleHandoff = useCallback((agent: string, sessionId: string) => {
    navigateSession(agent, sessionId);
  }, [navigateSession]);

  const handleToggleUnread = useCallback((sessionId: string, currentUnread: boolean) => {
    const nextUnread = !currentUnread;
    // Optimistically update local session unread state
    setSessionUnread(sessionId, nextUnread);
    const rpc = nextUnread ? markUnread(selectedAgent, sessionId) : markRead(selectedAgent, sessionId);
    rpc
      .then(() => {
        refreshSessions();
      })
      .catch((err) => {
        console.error('Failed to toggle unread state', err);
        // Rollback on error
        setSessionUnread(sessionId, currentUnread);
      });
  }, [selectedAgent, setSessionUnread, refreshSessions]);

  const currentSession = selectedSessionId
    ? sessions.find((s) => s.session_id === selectedSessionId)
    : undefined;
  const isCurrentSessionUnread = Boolean(currentSession?.unread);
  const pendingPrompts = usePendingSessionPrompts(selectedAgent, selectedSessionId);

  const handleCurrentMarkRead = useCallback(() => {
    if (selectedSessionId) {
      setSessionUnread(selectedSessionId, false);
      refreshSessions();
    }
  }, [selectedSessionId, setSessionUnread, refreshSessions]);

  // Suppress banner on initial AgentPicker without loaded data (blocking state handles it)
  const suppressBanner = !selectedAgent && !hasLoadedAgents;

  return (
    <ArchivedHistoryProvider>
      <CidDocumentProvider>
        <div className="app-container">
        <ConnectionBanner suppress={suppressBanner} />
        {!selectedAgent ? (
          <AgentPicker
            agents={agents}
            agentsError={agentsError}
            hasLoadedAgents={hasLoadedAgents}
            onSelect={selectAgent}
          />
        ) : !selectedSessionId ? (
          <SessionPicker
            agentName={selectedAgent}
            sessions={sessions}
            sessionsError={sessionsError}
            sessionsLoading={sessionsLoading}
            hasLoadedSessions={hasLoadedSessions}
            hasMore={hasMore}
            isLoadingMore={isLoadingMore}
            loadMoreError={loadMoreError}
            onLoadMore={loadMore}
            onRetry={refreshSessions}
            onSelect={selectSession}
            onNewChat={newChat}
            onBack={clearAgent}
            onToggleUnread={handleToggleUnread}
          />
        ) : (
          <div className="chat-layout">
            <div className="chat-main">
              <ChatProvider
                key={`${selectedAgent}:${selectedSessionId}`}
                agentName={selectedAgent}
                sessionId={selectedSessionId}
                isFreshSession={isFreshSession}
                onHandoff={handleHandoff}
                onOpenSubAgent={navigateSession}
                onNavigateSession={navigateSession}
                onReadUpdated={refreshSessions}
              >
                <MyThread
                  agentName={selectedAgent}
                  sessionId={selectedSessionId}
                  isUnread={isCurrentSessionUnread}
                  onMarkRead={handleCurrentMarkRead}
                  isFreshSession={isFreshSession}
                  markSessionNotFresh={markSessionNotFresh}
                  onRunFinish={refreshSessions}
                  onSwitchAgent={clearAgent}
                  onSwitchSession={clearSession}
                  switchAgentHref="/"
                  switchSessionHref={`/agents/${encodeURIComponent(selectedAgent)}`}
                  {...pendingPrompts}
                />
              </ChatProvider>
            </div>
          </div>
        )}
        </div>
      </CidDocumentProvider>
    </ArchivedHistoryProvider>
  );
}
