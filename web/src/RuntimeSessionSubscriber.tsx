import { useEffect, useLayoutEffect, useRef } from 'react';
import { useAui } from '@assistant-ui/react';

export const RuntimeSessionSubscriber = ({
  enabled,
  eventsUrl,
  onReadUpdated,
  syncOwner,
  isSyncBlocked,
  isSyncExhausted,
  subscribeSyncState,
  onRefreshStart,
  onRefreshEnd,
}: {
  enabled: boolean;
  eventsUrl: string;
  onReadUpdated?: () => void;
  syncOwner?: unknown;
  isSyncBlocked?: () => boolean;
  isSyncExhausted?: () => boolean;
  subscribeSyncState?: (listener: () => void) => () => void;
  onRefreshStart?: () => void;
  onRefreshEnd?: () => void;
}) => {
  const aui = useAui();
  const auiRef = useRef(aui);
  const onReadUpdatedRef = useRef(onReadUpdated);
  const isSyncBlockedRef = useRef(isSyncBlocked);
  const isSyncExhaustedRef = useRef(isSyncExhausted);
  const subscribeSyncStateRef = useRef(subscribeSyncState);
  const onRefreshStartRef = useRef(onRefreshStart);
  const onRefreshEndRef = useRef(onRefreshEnd);
  const syncControllerRef = useRef<{ evaluateSyncState: () => void } | null>(null);

  useLayoutEffect(() => {
    auiRef.current = aui;
    onReadUpdatedRef.current = onReadUpdated;
    isSyncBlockedRef.current = isSyncBlocked;
    isSyncExhaustedRef.current = isSyncExhausted;
    subscribeSyncStateRef.current = subscribeSyncState;
    onRefreshStartRef.current = onRefreshStart;
    onRefreshEndRef.current = onRefreshEnd;
  });

  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    let pending = false;
    let pendingWhileBlocked = false;
    let refreshing = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const clearTimer = () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    };

    const clearPendingAndTimer = () => {
      pending = false;
      clearTimer();
    };

    // SSE reconnect must refetch session list (via onReadUpdated callback)
    // This handles the reconnect re-snapshot requirement for client cache reconciliation
    const handleSseOpen = () => {
      onReadUpdatedRef.current?.();
    };

    const scheduleRefresh = () => {
      if (disposed) {
        pendingWhileBlocked = false;
        clearPendingAndTimer();
        return;
      }
      if (isSyncExhaustedRef.current?.()) {
        pendingWhileBlocked = false;
        clearPendingAndTimer();
        return;
      }
      if (isSyncBlockedRef.current?.()) {
        pendingWhileBlocked = true;
        clearPendingAndTimer();
        return;
      }
      pendingWhileBlocked = false;
      pending = true;
      if (timer !== null) return;
      timer = setTimeout(async () => {
        timer = null;
        if (disposed) {
          pending = false;
          pendingWhileBlocked = false;
          return;
        }
        if (isSyncExhaustedRef.current?.()) {
          pending = false;
          pendingWhileBlocked = false;
          return;
        }
        if (isSyncBlockedRef.current?.()) {
          if (pending) {
            pendingWhileBlocked = true;
            pending = false;
          }
          return;
        }
        if (!pending) {
          return;
        }
        if (refreshing || auiRef.current.thread.getState().isRunning) {
          scheduleRefresh();
          return;
        }

        pending = false;
        refreshing = true;
        onRefreshStartRef.current?.();
        try {
          await auiRef.current.thread.startRun({
            parentId: auiRef.current.thread.getState().messages.at(-1)?.id ?? null,
          });
        } catch (error) {
          // HarnxHttpAgent already surfaces the failure in the chat error UI.
          console.error('Failed to refresh session', error);
        } finally {
          if (refreshing) {
            refreshing = false;
            onRefreshEndRef.current?.();
          }
          if (!disposed) {
            if (isSyncExhaustedRef.current?.()) {
              pendingWhileBlocked = false;
              clearPendingAndTimer();
            } else if (isSyncBlockedRef.current?.()) {
              if (pending) {
                pendingWhileBlocked = true;
                pending = false;
              }
              clearTimer();
            } else if (pending || pendingWhileBlocked) {
              pendingWhileBlocked = false;
              scheduleRefresh();
            }
          }
        }
      }, 250);
    };

    const evaluateSyncState = () => {
      if (disposed) return;
      if (isSyncExhaustedRef.current?.()) {
        pendingWhileBlocked = false;
        clearPendingAndTimer();
        return;
      }
      if (!isSyncBlockedRef.current?.() && pendingWhileBlocked) {
        pendingWhileBlocked = false;
        scheduleRefresh();
      }
    };
    syncControllerRef.current = { evaluateSyncState };

    // Schedule on every effect setup. React StrictMode immediately cleans up
    // its first development setup (cancelling this timer) and then performs the
    // real setup, which must re-arm hydration rather than inherit a stale guard.
    scheduleRefresh();

    const events = typeof EventSource !== 'undefined' ? new EventSource(eventsUrl) : null;
    if (events) {
      // Reconnect re-snapshot: call onReadUpdated on SSE open
      events.addEventListener('session-updated', scheduleRefresh);
      events.addEventListener('read-updated', () => {
        onReadUpdatedRef.current?.();
      });

      // Handle SSE open (reconnect) - trigger list refresh
      events.onopen = handleSseOpen;
    }

    return () => {
      disposed = true;
      if (syncControllerRef.current?.evaluateSyncState === evaluateSyncState) {
        syncControllerRef.current = null;
      }
      events?.close();
      pendingWhileBlocked = false;
      clearPendingAndTimer();
      if (refreshing) {
        refreshing = false;
        onRefreshEndRef.current?.();
      }
    };
  }, [enabled, eventsUrl]);

  const syncBindingKey = syncOwner !== undefined ? syncOwner : subscribeSyncState;
  useEffect(() => {
    if (!enabled) return;
    let syncDisposed = false;
    const handleSyncChange = () => {
      if (syncDisposed) return;
      syncControllerRef.current?.evaluateSyncState();
    };
    const unsubscribeSync = subscribeSyncStateRef.current?.(handleSyncChange);
    handleSyncChange();
    return () => {
      syncDisposed = true;
      unsubscribeSync?.();
    };
  }, [enabled, eventsUrl, syncBindingKey]);

  return null;
};
