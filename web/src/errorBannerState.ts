export type ErrorOrigin = 'request' | 'run' | 'history' | 'compaction' | 'action';

export interface ErrorEntry {
  origin: Exclude<ErrorOrigin, 'request'>;
  message: string;
}

export interface ErrorBannerState {
  /** Transient request/stream failure. Shown while present; clears on RUN_STARTED. */
  request: string | null;
  /** Non-request errors; the last one wins. `history` stays first, the rest are oldest-to-newest. */
  others: readonly ErrorEntry[];
}

export type ErrorBannerAction =
  | { type: 'SET'; origin: ErrorOrigin; message: string }
  | { type: 'CLEAR'; origin: ErrorOrigin }
  | { type: 'CLEAR_ALL' };

export const INITIAL_ERROR_BANNER_STATE: ErrorBannerState = {
  request: null,
  others: [],
};

const RUN_OUTPUT_START_EVENTS = new Set([
  'TEXT_MESSAGE_START',
  'TOOL_CALL_START',
  'REASONING_START',
  'REASONING_MESSAGE_START',
  'THINKING_START',
  'THINKING_TEXT_MESSAGE_START',
]);

/**
 * True for AG-UI events that prove a run is actively producing output.
 * Idle session attaches only emit RUN_STARTED, snapshots, CUSTOM events and RUN_FINISHED.
 *
 * Limit: if a later run finishes before the client attaches, only a snapshot and
 * RUN_FINISHED arrive, so an earlier `run` or `compaction` error stays visible.
 */
export function isRunOutputStartEvent(type: unknown): boolean {
  return typeof type === 'string' && RUN_OUTPUT_START_EVENTS.has(type);
}

/**
 * Tracks active error banner entries by origin so each clears when the
 * condition it reports has passed.
 *
 * Precedence:
 * - While a `request` error is present, it is shown above unresolved `run`,
 *   `history`, `compaction`, and `action` errors; clearing `request` reveals
 *   the latest unresolved error underneath.
 * - Setting a new `action` error (via non-empty `setErrorText`) clears `request`
 *   so the user immediately sees the error from their action.
 * - A `history` warning ranks below every other origin. Each attach replays all
 *   of a session's warnings, so ranking them by recency would hide a `run` error.
 * - `CLEAR_ALL` (used by `setErrorText(null)` and session switch) clears every origin.
 */
export function reduceErrorBanner(
  state: ErrorBannerState,
  action: ErrorBannerAction,
): ErrorBannerState {
  switch (action.type) {
    case 'CLEAR_ALL':
      if (state.request === null && state.others.length === 0) return state;
      return INITIAL_ERROR_BANNER_STATE;
    case 'SET': {
      if (action.origin === 'request') {
        if (state.request === action.message) return state;
        return { ...state, request: action.message };
      }
      if (action.origin === 'history') {
        const current = state.others.find((entry) => entry.origin === 'history');
        if (current?.message === action.message) return state;
        const rest = state.others.filter((entry) => entry.origin !== 'history');
        return {
          ...state,
          others: [{ origin: action.origin, message: action.message }, ...rest],
        };
      }
      const nextRequest = action.origin === 'action' ? null : state.request;
      const last = state.others.at(-1);
      if (
        nextRequest === state.request &&
        last?.origin === action.origin &&
        last.message === action.message
      ) {
        return state;
      }
      const nextOthers = state.others.filter((entry) => entry.origin !== action.origin);
      nextOthers.push({ origin: action.origin, message: action.message });
      return { request: nextRequest, others: nextOthers };
    }
    case 'CLEAR': {
      if (action.origin === 'request') {
        if (state.request === null) return state;
        return { ...state, request: null };
      }
      const nextOthers = state.others.filter((entry) => entry.origin !== action.origin);
      if (nextOthers.length === state.others.length) return state;
      return { ...state, others: nextOthers };
    }
  }
}

export function selectVisibleError(state: ErrorBannerState): string | null {
  if (state.request !== null) return state.request;
  return state.others.at(-1)?.message ?? null;
}
