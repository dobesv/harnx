import { type SubAgentPendingInteraction, parseSubAgentPendingInteraction, getPendingInteractionKey } from './subAgentPendingInteraction';
export type SubAgentNoteStatus =
  | 'running'
  | 'done'
  | 'failed'
  | 'cancelling'
  | 'cancelled'
  | 'unconfirmed'
  | 'awaiting_approval';

export interface SubAgentNote {
  id: string;
  invocationId?: string;
  toolCallId?: string;
  agent: string;
  title?: string;
  sessionId: string;
  parentMessageId: string;
  status: SubAgentNoteStatus;
  elapsedMs: number;
  inputTokens: number;
  outputTokens: number;
  cachedTokens: number;
  toolCallCount: number;
  updatedAtMs: number;
  startedAtMs?: number;
  pendingInteraction?: SubAgentPendingInteraction;
  progressSeq?: number;
}

export interface SubAgentNotesState {
  notes: SubAgentNote[];
  latestParentMessageId: string | null;
  parentByToolCall: Map<string, string>;
  /**
   * Order in which tool calls appeared (snapshot order, then live starts), so
   * a note can move to a later call that watches the same invocation but
   * never back to an earlier one.
   */
  toolCallOrder?: Map<string, number>;
}

export const INITIAL_SUB_AGENT_NOTES_STATE: SubAgentNotesState = {
  notes: [],
  latestParentMessageId: null,
  parentByToolCall: new Map(),
};

type EventRecord = Record<string, unknown>;

interface SubAgentIdentity {
  agent: string;
  sessionId: string;
  invocationId?: string;
  toolCallId?: string;
  startedAtMs?: number;
}

interface SubAgentProgressValue extends SubAgentIdentity {
  title?: string;
  invocationId: string;
  status: SubAgentNoteStatus;
  elapsedMs: number;
  inputTokens: number;
  outputTokens: number;
  cachedTokens: number;
  toolCallCount: number;
  pendingInteraction?: SubAgentPendingInteraction;
}

type ProgressMetrics = Pick<
  SubAgentProgressValue,
  'elapsedMs' | 'inputTokens' | 'outputTokens' | 'cachedTokens' | 'toolCallCount'
>;

type EventReducer = (
  state: SubAgentNotesState,
  event: EventRecord,
) => SubAgentNotesState;

function record(value: unknown): EventRecord | undefined {
  return value !== null && typeof value === 'object' ? value as EventRecord : undefined;
}

function nonBlankString(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim().length > 0 ? value : undefined;
}

function nonNegativeNumber(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0
    ? value
    : undefined;
}

function eventType(event: unknown): string | undefined {
  return nonBlankString(record(event)?.type);
}

function eventRecords(value: unknown): EventRecord[] {
  if (!Array.isArray(value)) return [];
  return value
    .map(record)
    .filter((entry): entry is EventRecord => entry !== undefined);
}

function subAgentIdentity(
  agentValue: unknown,
  sessionIdValue: unknown,
  invocationIdValue?: unknown,
  toolCallIdValue?: unknown,
  startedAtValue?: unknown,
): SubAgentIdentity | undefined {
  const agent = nonBlankString(agentValue);
  if (!agent) return undefined;
  const sessionId = nonBlankString(sessionIdValue);
  if (!sessionId) return undefined;
  
  const startedAtString = nonBlankString(startedAtValue);
  const startedAtMs = typeof startedAtValue === 'number' && Number.isFinite(startedAtValue)
    ? startedAtValue
    : startedAtString
      ? new Date(startedAtString).getTime()
      : undefined;

  return {
    agent,
    sessionId,
    invocationId: nonBlankString(invocationIdValue),
    toolCallId: nonBlankString(toolCallIdValue),
    startedAtMs: startedAtMs && !isNaN(startedAtMs) ? startedAtMs : undefined,
  };
}

function subAgentMarker(value: unknown): SubAgentIdentity | undefined {
  const marker = record(record(value)?.sub_agent);
  return subAgentIdentity(marker?.agent, marker?.session_id);
}

function progressStatus(value: unknown): SubAgentNoteStatus | undefined {
  if (typeof value !== 'string') return undefined;
  if (!['running', 'done', 'failed', 'cancelling', 'cancelled', 'unconfirmed', 'awaiting_approval'].includes(value)) return undefined;
  return value as SubAgentNoteStatus;
}

function progressMetrics(progress: EventRecord): ProgressMetrics | undefined {
  const usage = record(progress.usage);
  const values = [
    nonNegativeNumber(progress.elapsed_ms),
    nonNegativeNumber(usage?.input_tokens),
    nonNegativeNumber(usage?.output_tokens),
    nonNegativeNumber(usage?.cached_tokens),
    nonNegativeNumber(progress.tool_call_count),
  ];
  if (values.some((value) => value === undefined)) return undefined;
  const [elapsedMs, inputTokens, outputTokens, cachedTokens, toolCallCount] = values as number[];
  return { elapsedMs, inputTokens, outputTokens, cachedTokens, toolCallCount };
}

function subAgentProgress(value: unknown): SubAgentProgressValue | undefined {
  const progress = record(value);
  if (!progress) return undefined;
  const identity = subAgentIdentity(
    progress.agent,
    progress.session_id,
    progress.invocation_id,
    progress.tool_call_id,
    progress.started_at ?? progress.started_at_ms,
  );
  if (!identity?.invocationId) return undefined;
  const status = progressStatus(progress.status);
  if (!status) return undefined;
  const metrics = progressMetrics(progress);
  if (!metrics) return undefined;
  const pendingInteraction = parseSubAgentPendingInteraction(
    progress.pending_interaction ?? progress.pendingInteraction,
  );
  return {
    ...identity,
    ...metrics,
    title: typeof progress.title === 'string' ? progress.title : undefined,
    invocationId: identity.invocationId,
    status,
    pendingInteraction,
  };
}

function resultValue(content: unknown): EventRecord | undefined {
  if (typeof content !== 'string') return record(content);
  try {
    return record(JSON.parse(content));
  } catch {
    return undefined;
  }
}

function resultMarker(content: unknown): SubAgentIdentity | undefined {
  return subAgentMarker(resultValue(content));
}

function resultProgress(content: unknown): SubAgentProgressValue | undefined {
  return subAgentProgress(resultValue(content)?.sub_agent_progress);
}

function resultPartialMarker(content: unknown): SubAgentIdentity | undefined {
  return subAgentMarker(resultValue(content)?.partial_result);
}

function toolCalls(message: EventRecord): EventRecord[] {
  return eventRecords(message.toolCalls ?? message.tool_calls);
}

function toolCallId(value: EventRecord): string | undefined {
  return nonBlankString(value.toolCallId ?? value.tool_call_id ?? value.id);
}

function parentEntry(
  parentMessageId: string,
  call: EventRecord,
): Array<[string, string]> {
  const id = toolCallId(call);
  return id ? [[id, parentMessageId]] : [];
}

function parentEntries(message: EventRecord): Array<[string, string]> {
  if (nonBlankString(message.role) !== 'assistant') return [];
  const parentMessageId = nonBlankString(message.id);
  if (!parentMessageId) return [];
  return toolCalls(message).flatMap((call) => parentEntry(parentMessageId, call));
}

function snapshotNote(
  message: EventRecord,
  parentByToolCall: Map<string, string>,
): SubAgentNote | undefined {
  const context = snapshotContext(message, parentByToolCall);
  if (!context) return undefined;
  const progress = resultProgress(message.content);
  const marker = progress ?? resultMarker(message.content);
  // A call that failed after its child was bound names the child in its
  // partial result.
  const failedChild = marker ? undefined : resultPartialMarker(message.content);
  const identity = marker ?? failedChild;
  if (!identity) return undefined;
  const metrics = restoredMetrics(progress);
  return {
    id: `snapshot:${context.parentMessageId}:${context.callId}`,
    invocationId: progress?.invocationId,
    toolCallId: context.callId,
    agent: identity.agent,
    title: progress?.title,
    sessionId: identity.sessionId,
    parentMessageId: context.parentMessageId,
    status: progress?.status ?? (failedChild ? 'failed' : 'done'),
    ...metrics,
    updatedAtMs: Date.now(),
    pendingInteraction: progress?.pendingInteraction,
  };
}

function snapshotContext(
  message: EventRecord,
  parentByToolCall: Map<string, string>,
): { callId: string; parentMessageId: string } | undefined {
  if (nonBlankString(message.role) !== 'tool') return undefined;
  const callId = toolCallId(message);
  if (!callId) return undefined;
  const parentMessageId = parentByToolCall.get(callId);
  return parentMessageId ? { callId, parentMessageId } : undefined;
}

function restoredMetrics(progress: SubAgentProgressValue | undefined): ProgressMetrics {
  if (!progress) {
    return { elapsedMs: 0, inputTokens: 0, outputTokens: 0, cachedTokens: 0, toolCallCount: 0 };
  }
  const { elapsedMs, inputTokens, outputTokens, cachedTokens, toolCallCount } = progress;
  return { elapsedMs, inputTokens, outputTokens, cachedTokens, toolCallCount };
}

function optionalNote(note: SubAgentNote | undefined): SubAgentNote[] {
  return note ? [note] : [];
}
function uniqueNotes(notes: SubAgentNote[]): SubAgentNote[] {
  const byId = new Map(notes.map((note) => [note.id, note]));
  return [...byId.values()];
}

function notesFromSnapshot(messages: unknown): { notes: SubAgentNote[]; parentByToolCall: Map<string, string> } {
  const entries = eventRecords(messages);
  const parentByToolCall = new Map(entries.flatMap(parentEntries));
  const notes = entries.flatMap((message) => (
    optionalNote(snapshotNote(message, parentByToolCall))
  ));
  return { notes: uniqueNotes(notes), parentByToolCall };
}

function sameIdentity(note: SubAgentNote, identity: SubAgentIdentity): boolean {
  if (note.agent !== identity.agent) return false;
  return note.sessionId === identity.sessionId;
}

function isMatchingNote(
  note: SubAgentNote,
  identity: SubAgentIdentity,
): boolean {
  if (identity.invocationId) return note.invocationId === identity.invocationId;
  return sameIdentity(note, identity);
}

// The child's attach waits out a startup grace measured from this, so that a
// run it finds already over before the child's prompt is admitted does not
// end the note. The reporter's running snapshots carry no start time, but the
// first one's elapsed time dates the start closely enough. A note already
// shown keeps the start it has.
function noteStartedAtMs(
  progress: SubAgentProgressValue,
  existingNote: SubAgentNote | undefined,
): number | undefined {
  if (progress.startedAtMs !== undefined) return progress.startedAtMs;
  if (existingNote) return existingNote.startedAtMs;
  return Date.now() - progress.elapsedMs;
}

function noteFromProgress(
  progress: SubAgentProgressValue,
  parentMessageId: string,
  existingNote?: SubAgentNote,
): SubAgentNote {
  return {
    id: existingNote?.id ?? `live:${progress.invocationId}`,
    invocationId: progress.invocationId,
    toolCallId: progress.toolCallId ?? existingNote?.toolCallId,
    agent: progress.agent,
    title: progress.title ?? existingNote?.title,
    sessionId: progress.sessionId,
    parentMessageId,
    status: progress.status,
    elapsedMs: progress.elapsedMs,
    inputTokens: progress.inputTokens,
    outputTokens: progress.outputTokens,
    cachedTokens: progress.cachedTokens,
    toolCallCount: progress.toolCallCount,
    updatedAtMs: Date.now(),
    startedAtMs: noteStartedAtMs(progress, existingNote),
    pendingInteraction: progress.pendingInteraction,
    progressSeq: (existingNote?.progressSeq ?? 0) + 1,
  };
}

function progressCanReplace(
  current: SubAgentNoteStatus,
  incoming: SubAgentNoteStatus,
): boolean {
  if (current === 'done' || current === 'cancelled') return false;
  if (current === 'failed') return incoming === 'done';
  return true;
}

function noteMatchesProgress(
  note: SubAgentNote,
  progress: SubAgentProgressValue,
): boolean {
  if (note.invocationId === progress.invocationId) return true;
  return !note.invocationId && Boolean(progress.toolCallId) && note.toolCallId === progress.toolCallId;
}

function canReplaceNote(
  existing: SubAgentNote,
  progress: SubAgentProgressValue,
): boolean {
  return (
    progressCanReplace(existing.status, progress.status) ||
    (!existing.invocationId && progress.status === existing.status)
  );
}

// A snapshot's assistant messages say exactly which one launched a call, so
// they beat the latest started tool call, which is only a guess and is unset
// right after a snapshot.
function launchingMessage(
  state: SubAgentNotesState,
  toolCallId: string | undefined,
): string | undefined {
  return toolCallId ? state.parentByToolCall.get(toolCallId) : undefined;
}

// True when `incoming` started after `current`. A call this client never saw
// start counts as later, since progress only arrives for calls in flight.
function isLaterCall(
  state: SubAgentNotesState,
  current: string | undefined,
  incoming: string,
): boolean {
  if (current === undefined) return true;
  if (current === incoming) return false;
  const currentOrder = state.toolCallOrder?.get(current);
  const incomingOrder = state.toolCallOrder?.get(incoming);
  if (currentOrder === undefined || incomingOrder === undefined) return true;
  return incomingOrder > currentOrder;
}

// Repeated session waits report the same invocation under each wait's call.
// The note follows the latest of them, as the TUI's status row does, so it
// stays on the visible card when those waits fold into one run. That holds
// even once the child is done and the status itself can't change.
function updateMatchedNote(
  state: SubAgentNotesState,
  existing: SubAgentNote,
  progress: SubAgentProgressValue,
): SubAgentNote | undefined {
  const moves = progress.toolCallId !== undefined &&
    isLaterCall(state, existing.toolCallId, progress.toolCallId);
  const toolCallId = moves ? progress.toolCallId : existing.toolCallId;
  const parentMessageId = moves
    ? launchingMessage(state, progress.toolCallId) ?? state.latestParentMessageId ?? existing.parentMessageId
    : existing.parentMessageId;
  if (canReplaceNote(existing, progress)) {
    return { ...noteFromProgress(progress, parentMessageId, existing), toolCallId };
  }
  if (!moves) return undefined;
  return { ...existing, toolCallId, parentMessageId };
}

function applyProgress(
  state: SubAgentNotesState,
  value: unknown,
): SubAgentNotesState {
  const progress = subAgentProgress(value);
  if (!progress) return state;
  const index = state.notes.findLastIndex((note) => noteMatchesProgress(note, progress));
  if (index >= 0) {
    const updated = updateMatchedNote(state, state.notes[index], progress);
    if (!updated) return state;
    return {
      ...state,
      notes: state.notes.map((note, noteIndex) => (noteIndex === index ? updated : note)),
    };
  }
  const parentMessageId = launchingMessage(state, progress.toolCallId) ?? state.latestParentMessageId;
  if (!parentMessageId) return state;
  return {
    ...state,
    notes: [...state.notes, noteFromProgress(progress, parentMessageId)],
  };
}

function completeNote(
  state: SubAgentNotesState,
  content: unknown,
  fallbackToolCallId?: string,
): SubAgentNotesState {
  const progress = resultProgress(content);
  if (progress) return applyProgress(state, {
    invocation_id: progress.invocationId,
    tool_call_id: progress.toolCallId ?? fallbackToolCallId,
    agent: progress.agent,
    title: progress.title,
    session_id: progress.sessionId,
    status: progress.status,
    elapsed_ms: progress.elapsedMs,
    usage: {
      input_tokens: progress.inputTokens,
      output_tokens: progress.outputTokens,
      cached_tokens: progress.cachedTokens,
    },
    tool_call_count: progress.toolCallCount,
  });
  const marker = resultMarker(content);
  if (!marker) return state;

  const index = state.notes.findLastIndex((note) => (
    isMatchingNote(note, marker)
  ));
  if (index < 0) return state;

  return {
    ...state,
    notes: state.notes.map((note, noteIndex) => (
      noteIndex === index ? freezeNote(note, 'done') : note
    )),
  };
}

function freezeNote(note: SubAgentNote, status: Exclude<SubAgentNoteStatus, 'running' | 'awaiting_approval'>): SubAgentNote {
  const localElapsed = note.status === 'running'
    ? (note.startedAtMs
        ? Math.max(0, Date.now() - note.startedAtMs)
        : note.elapsedMs + Math.max(0, Date.now() - note.updatedAtMs))
    : note.elapsedMs;
  return {
    ...note,
    status,
    elapsedMs: localElapsed,
    updatedAtMs: Date.now(),
    pendingInteraction: undefined,
  };
}

function failRunningNote(note: SubAgentNote): SubAgentNote {
  return (note.status === 'running' || note.status === 'awaiting_approval') ? freezeNote(note, 'failed') : note;
}

function failUnresolvedNotes(state: SubAgentNotesState): SubAgentNotesState {
  const hasUnresolvedNotes = state.notes.some((note) => note.status === 'running' || note.status === 'awaiting_approval');
  if (!hasUnresolvedNotes && state.latestParentMessageId === null) return state;
  return {
    ...state,
    latestParentMessageId: null,
    notes: hasUnresolvedNotes
      ? state.notes.map(failRunningNote)
      : state.notes,
  };
}

function resetNotes(): SubAgentNotesState {
  return INITIAL_SUB_AGENT_NOTES_STATE;
}

function startRun(state: SubAgentNotesState): SubAgentNotesState {
  if (state.latestParentMessageId === null) return state;
  return { ...state, latestParentMessageId: null };
}

function startToolCall(
  state: SubAgentNotesState,
  event: EventRecord,
): SubAgentNotesState {
  const parentMessageId = nonBlankString(
    event.parentMessageId ?? event.parent_message_id,
  );
  if (!parentMessageId) return state;
  const callId = toolCallId(event);
  if (callId && !state.parentByToolCall.has(callId)) {
    const parentByToolCall = new Map(state.parentByToolCall);
    parentByToolCall.set(callId, parentMessageId);
    const toolCallOrder = new Map(state.toolCallOrder);
    toolCallOrder.set(callId, toolCallOrder.size);
    return { ...state, latestParentMessageId: parentMessageId, parentByToolCall, toolCallOrder };
  }
  if (parentMessageId === state.latestParentMessageId) return state;
  return { ...state, latestParentMessageId: parentMessageId };
}

function applyCustomEvent(
  state: SubAgentNotesState,
  event: EventRecord,
): SubAgentNotesState {
  if (event.name === 'sub_agent_progress') return applyProgress(state, event.value);
  return state;
}

function completeFromToolResult(
  state: SubAgentNotesState,
  event: EventRecord,
): SubAgentNotesState {
  return completeNote(state, event.content, toolCallId(event));
}

function restoreSnapshot(
  state: SubAgentNotesState,
  event: EventRecord,
): SubAgentNotesState {
  const { notes, parentByToolCall } = notesFromSnapshot(event.messages);
  if (
    notes.length === 0 &&
    state.notes.length === 0 &&
    parentByToolCall.size === 0 &&
    state.parentByToolCall.size === 0 &&
    state.latestParentMessageId === null &&
    (state.toolCallOrder?.size ?? 0) === 0
  ) {
    return state;
  }
  return {
    notes,
    latestParentMessageId: null,
    parentByToolCall,
    toolCallOrder: new Map([...parentByToolCall.keys()].map((id, index) => [id, index])),
  };
}

function findChildNoteIndex(
  state: SubAgentNotesState,
  event: EventRecord,
  statusPredicate: (status: SubAgentNoteStatus) => boolean,
): number {
  const invocationId = event.invocationId as string | undefined;
  const toolCallId = event.toolCallId as string | undefined;

  if (invocationId) {
    const idx = state.notes.findIndex((n) => n.invocationId === invocationId && statusPredicate(n.status));
    if (idx !== -1) return idx;
  }
  if (toolCallId) {
    return state.notes.findIndex((n) => n.toolCallId === toolCallId && statusPredicate(n.status));
  }
  return -1;
}

function toTerminalStatus(status: unknown): Exclude<SubAgentNoteStatus, 'running' | 'awaiting_approval'> {
  if (status === 'failed') return 'failed';
  if (status === 'cancelled') return 'cancelled';
  return 'done';
}

function computeAwaitingElapsed(target: SubAgentNote): number {
  return target.startedAtMs
    ? Math.max(0, Date.now() - target.startedAtMs)
    : target.elapsedMs + Math.max(0, Date.now() - target.updatedAtMs);
}

function childTerminal(state: SubAgentNotesState, event: EventRecord): SubAgentNotesState {
  const targetIndex = findChildNoteIndex(
    state,
    event,
    (s) => s === 'running' || s === 'awaiting_approval',
  );
  if (targetIndex === -1) return state;

  const terminalStatus = toTerminalStatus(event.status);
  const newNotes = [...state.notes];
  newNotes[targetIndex] = freezeNote(newNotes[targetIndex], terminalStatus);
  return { ...state, notes: newNotes };
}

function childAwaitingApproval(state: SubAgentNotesState, event: EventRecord): SubAgentNotesState {
  const targetIndex = findChildNoteIndex(state, event, (s) => s === 'running');
  if (targetIndex === -1) return state;

  const newNotes = [...state.notes];
  const target = newNotes[targetIndex];
  newNotes[targetIndex] = {
    ...target,
    status: 'awaiting_approval',
    elapsedMs: computeAwaitingElapsed(target),
    updatedAtMs: Date.now(),
  };

  return { ...state, notes: newNotes };
}

function childRunning(state: SubAgentNotesState, event: EventRecord): SubAgentNotesState {
  const targetIndex = findChildNoteIndex(state, event, (s) => s === 'awaiting_approval');
  if (targetIndex === -1) return state;

  const newNotes = [...state.notes];
  newNotes[targetIndex] = {
    ...newNotes[targetIndex],
    status: 'running',
    updatedAtMs: Date.now(),
    pendingInteraction: undefined,
  };

  return { ...state, notes: newNotes };
}

function clearPendingInteraction(state: SubAgentNotesState, event: EventRecord): SubAgentNotesState {
  const targetIndex = findChildNoteIndex(
    state,
    event,
    (s) => s === 'running' || s === 'awaiting_approval',
  );
  if (targetIndex === -1) return state;

  const currentNote = state.notes[targetIndex];
  if (!currentNote.pendingInteraction) return state;

  const expectedPendingKey = event.expectedPendingKey;
  if (typeof expectedPendingKey !== 'string' ||
      getPendingInteractionKey(currentNote.pendingInteraction) !== expectedPendingKey) {
    return state;
  }

  const newNotes = [...state.notes];
  newNotes[targetIndex] = {
    ...currentNote,
    pendingInteraction: undefined,
  };

  return { ...state, notes: newNotes };
}

const EVENT_REDUCERS: Record<string, EventReducer> = {
  RESET: resetNotes,
  RUN_STARTED: startRun,
  TOOL_CALL_START: startToolCall,
  CUSTOM: applyCustomEvent,
  TOOL_CALL_RESULT: completeFromToolResult,
  MESSAGES_SNAPSHOT: restoreSnapshot,
  RUN_FINISHED: failUnresolvedNotes,
  RUN_ERROR: failUnresolvedNotes,
  CHILD_TERMINAL: childTerminal,
  CHILD_AWAITING_APPROVAL: childAwaitingApproval,
  CHILD_RUNNING: childRunning,
  CLEAR_PENDING_INTERACTION: clearPendingInteraction,
};

export function reduceSubAgentNotes(
  state: SubAgentNotesState,
  event: unknown,
): SubAgentNotesState {
  const value = record(event);
  if (!value) return state;
  const reducer = EVENT_REDUCERS[eventType(event) ?? ''];
  return reducer ? reducer(state, value) : state;
}
