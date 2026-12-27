import { describe, expect, it } from 'vitest';
import {
  INITIAL_ERROR_BANNER_STATE,
  isRunOutputStartEvent,
  reduceErrorBanner,
  selectVisibleError,
  type ErrorBannerAction,
} from './errorBannerState';

function apply(actions: readonly ErrorBannerAction[]) {
  return actions.reduce(reduceErrorBanner, INITIAL_ERROR_BANNER_STATE);
}

describe('reduceErrorBanner', () => {
  it('shows a request error and clears it on request clear without affecting other origins', () => {
    const withRequest = apply([{ type: 'SET', origin: 'request', message: 'HTTP 503' }]);
    expect(selectVisibleError(withRequest)).toBe('HTTP 503');

    const cleared = reduceErrorBanner(withRequest, { type: 'CLEAR', origin: 'request' });
    expect(selectVisibleError(cleared)).toBeNull();
    expect(reduceErrorBanner(cleared, { type: 'CLEAR', origin: 'request' })).toBe(cleared);
  });

  it('keeps request errors above run, compaction, and action errors, restoring the earlier error once cleared', () => {
    const withRun = apply([
      { type: 'SET', origin: 'run', message: 'rate limit' },
      { type: 'SET', origin: 'request', message: 'HTTP 503' },
    ]);
    expect(selectVisibleError(withRun)).toBe('HTTP 503');
    expect(selectVisibleError(reduceErrorBanner(withRun, { type: 'CLEAR', origin: 'request' }))).toBe(
      'rate limit',
    );

    const withAction = apply([
      { type: 'SET', origin: 'action', message: 'decision failed' },
      { type: 'SET', origin: 'request', message: 'network error' },
    ]);
    expect(selectVisibleError(withAction)).toBe('network error');
    expect(
      selectVisibleError(reduceErrorBanner(withAction, { type: 'CLEAR', origin: 'request' })),
    ).toBe('decision failed');
  });

  it('keeps an active request error visible when a run or compaction error arrives, then reveals the newer error on clear', () => {
    const runWhileRequest = apply([
      { type: 'SET', origin: 'request', message: 'HTTP 503' },
      { type: 'SET', origin: 'run', message: 'model failed' },
    ]);
    expect(selectVisibleError(runWhileRequest)).toBe('HTTP 503');
    expect(
      selectVisibleError(reduceErrorBanner(runWhileRequest, { type: 'CLEAR', origin: 'request' })),
    ).toBe('model failed');

    const compactionWhileRequest = apply([
      { type: 'SET', origin: 'request', message: 'HTTP 503' },
      { type: 'SET', origin: 'compaction', message: 'compact failed' },
    ]);
    expect(selectVisibleError(compactionWhileRequest)).toBe('HTTP 503');
    expect(
      selectVisibleError(
        reduceErrorBanner(compactionWhileRequest, { type: 'CLEAR', origin: 'request' }),
      ),
    ).toBe('compact failed');
  });

  it('shows a new action error immediately even while a request error is visible', () => {
    const state = apply([
      { type: 'SET', origin: 'request', message: 'HTTP 503' },
      { type: 'SET', origin: 'action', message: 'composer clear failed' },
    ]);
    expect(selectVisibleError(state)).toBe('composer clear failed');
    // Clearing request later does not hide the action error.
    expect(selectVisibleError(reduceErrorBanner(state, { type: 'CLEAR', origin: 'request' }))).toBe(
      'composer clear failed',
    );
  });

  it('orders non-request origins by recency, moves updated older origins to top, and clears each independently', () => {
    const state = apply([
      { type: 'SET', origin: 'run', message: 'run failed' },
      { type: 'SET', origin: 'compaction', message: 'compact failed' },
    ]);
    expect(selectVisibleError(state)).toBe('compact failed');

    const afterCompactClear = reduceErrorBanner(state, { type: 'CLEAR', origin: 'compaction' });
    expect(selectVisibleError(afterCompactClear)).toBe('run failed');

    const updatedOlder = reduceErrorBanner(state, {
      type: 'SET',
      origin: 'run',
      message: 'run failed again',
    });
    expect(selectVisibleError(updatedOlder)).toBe('run failed again');
    expect(
      selectVisibleError(reduceErrorBanner(updatedOlder, { type: 'CLEAR', origin: 'run' })),
    ).toBe('compact failed');
  });

  it('ranks history warnings below other errors when several are replayed, and clears them only on CLEAR_ALL', () => {
    const withHistoryThenRun = apply([
      { type: 'SET', origin: 'history', message: 'corrupt entry' },
      { type: 'SET', origin: 'history', message: 'different corrupt entry' },
      { type: 'SET', origin: 'run', message: 'model failed' },
    ]);
    expect(selectVisibleError(withHistoryThenRun)).toBe('model failed');

    const replayed = reduceErrorBanner(withHistoryThenRun, {
      type: 'SET',
      origin: 'history',
      message: 'corrupt entry',
    });
    expect(selectVisibleError(replayed)).toBe('model failed');

    const changedWarning = reduceErrorBanner(replayed, {
      type: 'SET',
      origin: 'history',
      message: 'different corrupt entry',
    });
    expect(selectVisibleError(changedWarning)).toBe('model failed');
    expect(
      reduceErrorBanner(changedWarning, {
        type: 'SET',
        origin: 'history',
        message: 'different corrupt entry',
      }),
    ).toBe(changedWarning);

    const afterOtherClears = (['request', 'run', 'compaction'] as const).reduce(
      (s, origin) => reduceErrorBanner(s, { type: 'CLEAR', origin }),
      changedWarning,
    );
    expect(selectVisibleError(afterOtherClears)).toBe('different corrupt entry');

    expect(selectVisibleError(reduceErrorBanner(afterOtherClears, { type: 'CLEAR_ALL' }))).toBeNull();
  });

  it('clears every stored origin on CLEAR_ALL', () => {
    const state = apply([
      { type: 'SET', origin: 'history', message: 'corrupt log' },
      { type: 'SET', origin: 'run', message: 'run failed' },
      { type: 'SET', origin: 'compaction', message: 'compact failed' },
      { type: 'SET', origin: 'action', message: 'action failed' },
      { type: 'SET', origin: 'request', message: 'HTTP 503' },
    ]);
    const cleared = reduceErrorBanner(state, { type: 'CLEAR_ALL' });
    expect(cleared).toBe(INITIAL_ERROR_BANNER_STATE);
    expect(selectVisibleError(cleared)).toBeNull();
    expect(reduceErrorBanner(cleared, { type: 'CLEAR_ALL' })).toBe(cleared);
  });

  it('preserves reference identity on no-op actions', () => {
    const state = apply([{ type: 'SET', origin: 'run', message: 'boom' }]);
    expect(reduceErrorBanner(state, { type: 'SET', origin: 'run', message: 'boom' })).toBe(state);
    expect(reduceErrorBanner(state, { type: 'CLEAR', origin: 'compaction' })).toBe(state);
  });
});

describe('isRunOutputStartEvent', () => {
  it('matches text, tool call, reasoning, and legacy thinking start events only', () => {
    for (const type of [
      'TEXT_MESSAGE_START',
      'TOOL_CALL_START',
      'REASONING_START',
      'REASONING_MESSAGE_START',
      'THINKING_START',
      'THINKING_TEXT_MESSAGE_START',
    ]) {
      expect(isRunOutputStartEvent(type)).toBe(true);
    }

    for (const type of [
      'RUN_STARTED',
      'RUN_FINISHED',
      'RUN_ERROR',
      'MESSAGES_SNAPSHOT',
      'CUSTOM',
      'TEXT_MESSAGE_CONTENT',
      undefined,
      null,
    ]) {
      expect(isRunOutputStartEvent(type)).toBe(false);
    }
  });
});
