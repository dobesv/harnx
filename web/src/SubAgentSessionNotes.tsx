import { Fragment, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import type { SubAgentNote } from './subAgentNotes';
import { SubAgentRow } from './SubAgentRow';
import { HarnxHttpAgent } from './ChatProvider';
import { SubAgentNotesContext } from './SubAgentNotesContext';
import { useAgUiRuntime } from '@assistant-ui/react-ag-ui';
import { AssistantRuntimeProvider } from '@assistant-ui/react';
import { RuntimeSessionSubscriber } from './RuntimeSessionSubscriber';

export interface SubAgentSessionNotesProps {
  notes: SubAgentNote[];
  onOpen: (agent: string, sessionId: string) => void;
}

function computeStartupDelay(startedAtMs?: number): number {
  if (!startedAtMs) return 0;
  return Math.max(0, 5000 - (Date.now() - startedAtMs));
}

function computeUsageElapsed(current: SubAgentNote): number {
  if (current.status === 'awaiting_approval') return current.elapsedMs;
  return current.startedAtMs
    ? Math.max(0, Date.now() - current.startedAtMs)
    : current.elapsedMs + Math.max(0, Date.now() - current.updatedAtMs);
}

function ChildMetricsSubscriber({
  note,
  dispatch,
  onObserverError,
}: {
  note: SubAgentNote;
  dispatch: (event: unknown) => void;
  onObserverError: (noteId: string, message: string | null) => void;
}) {
  const noteRef = useRef(note);
  const dispatchRef = useRef(dispatch);
  const onObserverErrorRef = useRef(onObserverError);
  const toolCallCountRef = useRef(note.toolCallCount || 0);
  const terminalTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const interruptedRef = useRef(false);
  const childTerminalPendingRef = useRef(false);
  const pendingFailureRef = useRef(false);
  const disposedRef = useRef(false);

  useEffect(() => {
    noteRef.current = note;
    dispatchRef.current = dispatch;
    onObserverErrorRef.current = onObserverError;
    if (note.toolCallCount > toolCallCountRef.current) toolCallCountRef.current = note.toolCallCount;
  }, [note, dispatch, onObserverError]);

  useEffect(() => {
    disposedRef.current = false;
    return () => {
      disposedRef.current = true;
      if (terminalTimerRef.current !== null) {
        clearTimeout(terminalTimerRef.current);
        terminalTimerRef.current = null;
      }
      onObserverErrorRef.current(noteRef.current.id, null);
    };
  }, []);

  const clearTerminalTimer = () => {
    if (terminalTimerRef.current !== null) {
      clearTimeout(terminalTimerRef.current);
      terminalTimerRef.current = null;
    }
  };

  const handleAwaitingApproval = () => {
    clearTerminalTimer();
    const current = noteRef.current;
    dispatchRef.current({
      type: 'CHILD_AWAITING_APPROVAL',
      invocationId: current.invocationId,
      toolCallId: current.toolCallId,
    });
  };

  const handleTurnInterrupted = () => {
    interruptedRef.current = true;
    clearTerminalTimer();
    const current = noteRef.current;
    dispatchRef.current({
      type: 'CHILD_TERMINAL',
      invocationId: current.invocationId,
      toolCallId: current.toolCallId,
      status: 'cancelled',
    });
  };

  const handleRunStarted = () => {
    clearTerminalTimer();
    interruptedRef.current = false;
    const current = noteRef.current;
    if (current.status === 'awaiting_approval') {
      dispatchRef.current({
        type: 'CHILD_RUNNING',
        invocationId: current.invocationId,
        toolCallId: current.toolCallId,
      });
    }
  };

  const scheduleTerminal = (status: 'cancelled' | 'failed' | 'done') => {
    const current = noteRef.current;
    const dispatchTerminal = () => {
      terminalTimerRef.current = null;
      if (disposedRef.current) return;
      dispatchRef.current({
        type: 'CHILD_TERMINAL',
        invocationId: current.invocationId,
        toolCallId: current.toolCallId,
        status,
      });
    };

    const delay = status === 'cancelled' ? 0 : computeStartupDelay(current.startedAtMs);
    if (delay > 0) {
      clearTerminalTimer();
      terminalTimerRef.current = setTimeout(dispatchTerminal, delay);
    } else {
      dispatchTerminal();
    }
  };

  const handleLifecycleTerminal = (event: any) => {
    const failed = event?.type === 'RUN_ERROR' || event?.result?.status === 'failed';
    const status = interruptedRef.current ? 'cancelled' : failed ? 'failed' : 'done';
    scheduleTerminal(status);
  };

  const handleUsage = (usage: any) => {
    const current = noteRef.current;
    dispatchRef.current({
      type: 'CUSTOM',
      name: 'sub_agent_progress',
      value: {
        invocation_id: current.invocationId,
        tool_call_id: current.toolCallId,
        agent: current.agent,
        session_id: current.sessionId,
        started_at: current.startedAtMs,
        elapsed_ms: computeUsageElapsed(current),
        tool_call_count: toolCallCountRef.current,
        status: current.status,
        usage: {
          input_tokens: usage.input,
          output_tokens: usage.output,
          cached_tokens: usage.cached ?? 0,
        },
      },
    });
  };

  const agentEntry = useMemo(() => {
    let active = true;
    const isCurrentAgent = () => active;
    const agentInstance: HarnxHttpAgent = new HarnxHttpAgent({
      url: `/v1/agents/${encodeURIComponent(note.agent)}/sessions/${encodeURIComponent(note.sessionId)}`,
      onStatus: () => {},
      onRunFailed: (message) => {
        if (!isCurrentAgent()) return;
        if (!childTerminalPendingRef.current && !pendingFailureRef.current) {
          onObserverErrorRef.current(
            noteRef.current.id,
            message || 'Failed to observe sub-agent session',
          );
        }
      },
      isForeground: false,
      onHitlPendingApproval: () => {
        if (!isCurrentAgent()) return;
        onObserverErrorRef.current(noteRef.current.id, null);
        handleAwaitingApproval();
      },
      onTurnInterrupted: () => {
        if (!isCurrentAgent()) return;
        childTerminalPendingRef.current = true;
        onObserverErrorRef.current(noteRef.current.id, null);
        handleTurnInterrupted();
      },
      onUsage: (usageData) => {
        if (!isCurrentAgent()) return;
        onObserverErrorRef.current(noteRef.current.id, null);
        handleUsage(usageData);
      },
      onToolSummary: () => {
        if (!isCurrentAgent()) return;
        onObserverErrorRef.current(noteRef.current.id, null);
        toolCallCountRef.current++;
      },
      onSubAgentEvent: (event: any) => {
        if (!isCurrentAgent()) return;
        if (event?.type === 'RUN_STARTED') {
          if (pendingFailureRef.current) {
            return;
          }
          childTerminalPendingRef.current = false;
          onObserverErrorRef.current(noteRef.current.id, null);
          handleRunStarted();
        } else if (event?.type === 'MESSAGES_SNAPSHOT') {
          onObserverErrorRef.current(noteRef.current.id, null);
        } else if (event?.type === 'RUN_FINISHED' || event?.type === 'RUN_ERROR') {
          if (pendingFailureRef.current) {
            return;
          }
          if (event?.type === 'RUN_ERROR' || event?.result?.status === 'failed') {
            pendingFailureRef.current = true;
          }
          childTerminalPendingRef.current = true;
          onObserverErrorRef.current(noteRef.current.id, null);
          handleLifecycleTerminal(event);
        }
      },
    });
    return {
      agent: agentInstance,
      activate: () => {
        active = true;
      },
      dispose: () => {
        active = false;
      },
    };
  }, [note.agent, note.sessionId]);

  useEffect(() => {
    agentEntry.activate();
    return () => {
      agentEntry.dispose();
      pendingFailureRef.current = false;
      childTerminalPendingRef.current = false;
      clearTerminalTimer();
      onObserverErrorRef.current(noteRef.current.id, null);
      agentEntry.agent.abortActiveRuns?.();
    };
  }, [agentEntry]);

  const runtime = useAgUiRuntime({ agent: agentEntry.agent });
  return (
    <AssistantRuntimeProvider runtime={runtime}>
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl={`/v1/agents/${encodeURIComponent(note.agent)}/sessions/${encodeURIComponent(note.sessionId)}/events`}
        syncOwner={agentEntry.agent}
        isSyncBlocked={() => agentEntry.agent.isSyncBlocked()}
        isSyncExhausted={() => agentEntry.agent.isSyncExhausted?.() ?? false}
        subscribeSyncState={(listener) => agentEntry.agent.subscribeSyncState?.(listener) ?? (() => {})}
      />
    </AssistantRuntimeProvider>
  );
}

export function SubAgentSessionNotes({ notes, onOpen }: SubAgentSessionNotesProps) {
  const { dispatch } = useContext(SubAgentNotesContext);
  const [clockMs, setClockMs] = useState(0);
  const [observerErrors, setObserverErrors] = useState<Record<string, { instanceKey: string; message: string }>>({});
  const getObserverInstanceKey = (note: SubAgentNote) =>
    `${note.agent}:${note.sessionId}:${note.startedAtMs ?? 0}`;
  const noteInstanceKeys = useMemo(() => {
    const map = new Map<string, string>();
    for (const note of notes) {
      map.set(note.id, getObserverInstanceKey(note));
    }
    return map;
  }, [notes]);
  const noteInstanceKeysRef = useRef(noteInstanceKeys);
  useEffect(() => {
    noteInstanceKeysRef.current = noteInstanceKeys;
  }, [noteInstanceKeys]);
  const handleObserverError = useCallback((noteId: string, message: string | null) => {
    const instanceKey = noteInstanceKeysRef.current.get(noteId) ?? '';
    setObserverErrors((prev) => {
      if (!message) {
        if (!(noteId in prev)) return prev;
        const { [noteId]: _removed, ...rest } = prev;
        return rest;
      }
      const existing = prev[noteId];
      if (existing && existing.instanceKey === instanceKey && existing.message === message) return prev;
      return { ...prev, [noteId]: { instanceKey, message } };
    });
  }, []);
  const hasRunning = notes.some((note) => note.status === 'running');
  useEffect(() => {
    if (!hasRunning) return undefined;
    const timer = window.setInterval(() => setClockMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [hasRunning]);
  const nowMs = clockMs || Math.max(0, ...notes.map((note) => note.updatedAtMs));

  if (notes.length === 0) return null;

  return (
    <div className="aui-sub-agent-notes" aria-label="Sub-agent sessions">
      {notes.map((note) => {
        const instanceKey = getObserverInstanceKey(note);
        const isLive = note.status === 'running' || note.status === 'awaiting_approval';
        const entry = isLive ? observerErrors[note.id] : undefined;
        const observerError = entry && entry.instanceKey === instanceKey ? entry.message : undefined;
        return (
          <Fragment key={note.id}>
            <SubAgentRow
              note={note}
              nowMs={nowMs}
              onOpen={onOpen}
              observerError={observerError}
            />
            {isLive && (
              <ChildMetricsSubscriber
                key={instanceKey}
                note={note}
                dispatch={dispatch}
                onObserverError={handleObserverError}
              />
            )}
          </Fragment>
        );
      })}
    </div>
  );
}
