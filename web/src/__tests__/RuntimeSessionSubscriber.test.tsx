import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render } from '@testing-library/react';
import { RuntimeSessionSubscriber } from '../RuntimeSessionSubscriber';

let mockThreadState: { isRunning: boolean; messages: Array<{ id: string }> } = {
  isRunning: false,
  messages: [],
};
let mockStartRun = vi.fn(async (_args?: unknown) => {});

vi.mock('@assistant-ui/react', () => ({
  useAui: () => ({
    thread: {
      getState: () => mockThreadState,
      startRun: (args: unknown) => mockStartRun(args),
    },
  }),
}));

type MockEventSourceListener = (event: MessageEvent) => void;

class ControllableMockEventSource {
  static instances: ControllableMockEventSource[] = [];
  readonly url: string;
  readonly listeners = new Map<string, Set<MockEventSourceListener>>();
  onopen: ((event: Event) => void) | null = null;
  closed = false;

  constructor(url: string) {
    this.url = url;
    ControllableMockEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: MockEventSourceListener) {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: MockEventSourceListener) {
    this.listeners.get(type)?.delete(listener);
  }

  emit(type: string, data = '{}') {
    if (this.closed) return;
    const evt = new MessageEvent(type, { data });
    for (const listener of this.listeners.get(type) ?? []) {
      listener(evt);
    }
  }

  close() {
    this.closed = true;
  }
}

describe('RuntimeSessionSubscriber', () => {
  const originalEventSource = globalThis.EventSource;

  beforeEach(() => {
    ControllableMockEventSource.instances = [];
    (globalThis as any).EventSource = ControllableMockEventSource;
    mockThreadState = { isRunning: false, messages: [] };
    mockStartRun = vi.fn(async (_args?: unknown) => {});
  });

  afterEach(() => {
    vi.useRealTimers();
    cleanup();
    (globalThis as any).EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('does not let a disposed setup startRun finally cancel or mutate a replacement subscription schedule', async () => {
    vi.useFakeTimers();

    let resolveOldRun!: () => void;
    let rejectOldRun!: (err: unknown) => void;
    let runCall = 0;
    mockStartRun = vi.fn(() => {
      const idx = runCall++;
      if (idx === 0) {
        return new Promise<void>((resolve) => {
          resolveOldRun = resolve;
        });
      }
      if (idx === 1) {
        return new Promise<void>((_resolve, reject) => {
          rejectOldRun = reject;
        });
      }
      return Promise.resolve();
    });

    let syncBlocked = false;
    const onRefreshStart = vi.fn();
    const onRefreshEnd = vi.fn();

    const { rerender } = render(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        isSyncBlocked={() => syncBlocked}
        onRefreshStart={onRefreshStart}
        onRefreshEnd={onRefreshEnd}
      />,
    );

    // Advance 250ms -> old setup enters in-flight startRun #0
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(1);
    expect(onRefreshStart).toHaveBeenCalledTimes(1);
    expect(onRefreshEnd).toHaveBeenCalledTimes(0);

    // Switch eventsUrl -> old setup disposes, replacement setup schedules its own 250ms hydration.
    // Cleanup balances onRefreshStart before replacement runs.
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s2/events"
        isSyncBlocked={() => syncBlocked}
        onRefreshStart={onRefreshStart}
        onRefreshEnd={onRefreshEnd}
      />,
    );
    expect(onRefreshEnd).toHaveBeenCalledTimes(1);

    // Even when syncBlocked is briefly true as the disposed old startRun settles,
    // its finally MUST NOT cancel the replacement setup's pending hydration timer!
    syncBlocked = true;
    await act(async () => {
      resolveOldRun();
      await Promise.resolve();
    });
    syncBlocked = false;
    expect(onRefreshEnd).toHaveBeenCalledTimes(1);

    // Replacement setup's 250ms timer fires -> startRun #1 executes normally!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(2);
    expect(onRefreshStart).toHaveBeenCalledTimes(2);

    // Same isolation when a disposed setup's startRun rejects AFTER a newer setup schedules
    const consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s3/events"
        isSyncBlocked={() => syncBlocked}
        onRefreshStart={onRefreshStart}
        onRefreshEnd={onRefreshEnd}
      />,
    );
    expect(onRefreshEnd).toHaveBeenCalledTimes(2);

    await act(async () => {
      rejectOldRun(new Error('old session aborted'));
      await Promise.resolve();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(3);
    expect(onRefreshStart).toHaveBeenCalledTimes(3);
    expect(onRefreshEnd).toHaveBeenCalledTimes(3);
    consoleErrorSpy.mockRestore();
  });

  it('retains session-updated wakeups during temporary sync block and coalesces into one refresh on unblock, while dropping wakeups when exhausted', async () => {
    vi.useFakeTimers();

    let blocked = false;
    let exhausted = false;
    const listeners = new Set<() => void>();
    const notify = () => {
      for (const listener of [...listeners]) listener();
    };

    render(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        isSyncBlocked={() => blocked || exhausted}
        isSyncExhausted={() => exhausted}
        subscribeSyncState={(listener) => {
          listeners.add(listener);
          return () => listeners.delete(listener);
        }}
      />,
    );

    // Initial hydration
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(1);

    // Temporary sync block opens (e.g., active explicit unit / recovery)
    blocked = true;
    const es = ControllableMockEventSource.instances[0]!;
    await act(async () => {
      es.emit('session-updated', '{}');
      es.emit('session-updated', '{}');
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(500);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(1);

    // Unblock cleanly -> emits ONE coalesced refresh after 250ms debounce
    blocked = false;
    await act(async () => {
      notify();
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(2);

    // Wakeup while temporarily blocked followed by exhaustion -> MUST NOT fire!
    blocked = true;
    await act(async () => {
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });
    blocked = false;
    exhausted = true;
    await act(async () => {
      notify();
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(500);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(2);
  });

  it('rebinds sync state on same-URL agent replacement without recreating EventSource, preserves coalesced wakeup, drops on exhaustion, and isolates across session URLs', async () => {
    vi.useFakeTimers();

    const makeOwner = (initialBlocked = false) => {
      let blocked = initialBlocked;
      let exhausted = false;
      const listeners = new Set<() => void>();
      return {
        isBlocked: () => blocked || exhausted,
        isExhausted: () => exhausted,
        setBlocked: (v: boolean) => {
          blocked = v;
        },
        setExhausted: (v: boolean) => {
          exhausted = v;
        },
        subscribe: (listener: () => void) => {
          listeners.add(listener);
          return () => listeners.delete(listener);
        },
        notify: () => {
          for (const listener of [...listeners]) listener();
        },
      };
    };

    const ownerA = makeOwner(false);
    const { rerender } = render(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        syncOwner={ownerA}
        isSyncBlocked={() => ownerA.isBlocked()}
        isSyncExhausted={() => ownerA.isExhausted()}
        subscribeSyncState={(l) => ownerA.subscribe(l)}
      />,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(1);
    expect(ControllableMockEventSource.instances).toHaveLength(1);
    const es = ControllableMockEventSource.instances[0]!;

    // Re-render with SAME syncOwner and new inline callbacks -> MUST NOT recreate EventSource
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        syncOwner={ownerA}
        isSyncBlocked={() => ownerA.isBlocked()}
        isSyncExhausted={() => ownerA.isExhausted()}
        subscribeSyncState={(l) => ownerA.subscribe(l)}
      />,
    );
    expect(ControllableMockEventSource.instances).toHaveLength(1);
    expect(es.closed).toBe(false);

    // Block ownerA and queue session-updated wakeups
    ownerA.setBlocked(true);
    await act(async () => {
      es.emit('session-updated', '{}');
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(350);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(1);

    // Same-URL replacement: ownerB (initially blocked) replaces ownerA without closing EventSource
    const ownerB = makeOwner(true);
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        syncOwner={ownerB}
        isSyncBlocked={() => ownerB.isBlocked()}
        isSyncExhausted={() => ownerB.isExhausted()}
        subscribeSyncState={(l) => ownerB.subscribe(l)}
      />,
    );
    expect(ControllableMockEventSource.instances).toHaveLength(1);
    expect(es.closed).toBe(false);

    // Old ownerA unblocking/notifying MUST NOT trigger refresh
    ownerA.setBlocked(false);
    await act(async () => {
      ownerA.notify();
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(1);

    // New ownerB unblocking triggers ONE coalesced refresh
    ownerB.setBlocked(false);
    await act(async () => {
      ownerB.notify();
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(2);

    // Case 2: ownerB blocked with wakeup -> replaced by ALREADY-unblocked ownerC -> fires ONE coalesced refresh immediately
    ownerB.setBlocked(true);
    await act(async () => {
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });
    const ownerC = makeOwner(false);
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        syncOwner={ownerC}
        isSyncBlocked={() => ownerC.isBlocked()}
        isSyncExhausted={() => ownerC.isExhausted()}
        subscribeSyncState={(l) => ownerC.subscribe(l)}
      />,
    );
    expect(ControllableMockEventSource.instances).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(3);

    // Case 3: ownerC blocked with wakeup -> replaced by ownerD which becomes exhausted -> wakeup dropped
    ownerC.setBlocked(true);
    await act(async () => {
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });
    const ownerD = makeOwner(true);
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        syncOwner={ownerD}
        isSyncBlocked={() => ownerD.isBlocked()}
        isSyncExhausted={() => ownerD.isExhausted()}
        subscribeSyncState={(l) => ownerD.subscribe(l)}
      />,
    );
    ownerD.setBlocked(false);
    ownerD.setExhausted(true);
    await act(async () => {
      ownerD.notify();
      await vi.advanceTimersByTimeAsync(400);
    });
    expect(mockStartRun).toHaveBeenCalledTimes(3);

    // Case 4: deferred wakeup on s1 MUST NOT carry across session URL change to s2
    const ownerE = makeOwner(true);
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s1/events"
        syncOwner={ownerE}
        isSyncBlocked={() => ownerE.isBlocked()}
        isSyncExhausted={() => ownerE.isExhausted()}
        subscribeSyncState={(l) => ownerE.subscribe(l)}
      />,
    );
    await act(async () => {
      es.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });
    const ownerF = makeOwner(false);
    rerender(
      <RuntimeSessionSubscriber
        enabled={true}
        eventsUrl="/v1/agents/alpha/sessions/s2/events"
        syncOwner={ownerF}
        isSyncBlocked={() => ownerF.isBlocked()}
        isSyncExhausted={() => ownerF.isExhausted()}
        subscribeSyncState={(l) => ownerF.subscribe(l)}
      />,
    );
    expect(ControllableMockEventSource.instances).toHaveLength(2);
    expect(es.closed).toBe(true);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    // Exactly 1 refresh for s2's own mount hydration, zero carried from s1
    expect(mockStartRun).toHaveBeenCalledTimes(4);
  });
});
