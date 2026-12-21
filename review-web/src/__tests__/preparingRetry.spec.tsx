// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import type { ReactNode } from 'react';

vi.mock('@pierre/diffs/react', () => ({
  WorkerPoolContextProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  FileDiff: ({
    fileDiff,
  }: {
    fileDiff?: { name?: string; hunks?: Array<{ hunkContent?: Array<{ lines?: string[] }> }> };
  }) => (
    <div data-testid="mock-pierre-diff" data-file-name={fileDiff?.name ?? ''}>
      {fileDiff?.name ?? 'rendered'}
    </div>
  ),
}));

import App from '../App.tsx';
import {
  ApiError,
  PREPARING_MAX_WAIT_MS,
  ReviewApiClient,
  retryWhenReady,
} from '../lib/api.ts';
import { FILE_FETCH_TIMEOUT_MS, FileFetchScheduler } from '../lib/fileScheduler.ts';
import { fileKey } from '../lib/reviewState.ts';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  Repository,
  ReviewVersion,
  Snapshot,
} from '../types.ts';

class MockEventSource {
  static instances: MockEventSource[] = [];
  url: string;
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  private listeners = new Map<string, ((event: MessageEvent<string>) => void)[]>();

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
    queueMicrotask(() => {
      this.onopen?.();
    });
  }

  addEventListener(type: string, listener: (event: MessageEvent<string>) => void): void {
    const existing = this.listeners.get(type) ?? [];
    existing.push(listener);
    this.listeners.set(type, existing);
  }

  emit(type: string, data: unknown): void {
    const event = new MessageEvent(type, { data: JSON.stringify(data) });
    for (const listener of this.listeners.get(type) ?? []) {
      listener(event);
    }
  }

  close(): void {
    // no-op
  }
}

function jsonResponse(body: unknown, status = 200, extraHeaders?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...extraHeaders },
  });
}

function preparingResponse(retryAfterSeconds?: number, useHeaderOnly = false): Response {
  const body: Record<string, unknown> = {
    error: 'preparing',
    message: 'cloning repository; retry shortly',
  };
  if (retryAfterSeconds !== undefined && !useHeaderOnly) {
    body.retry_after_seconds = retryAfterSeconds;
  }
  const headers =
    retryAfterSeconds !== undefined ? { 'Retry-After': String(retryAfterSeconds) } : undefined;
  return jsonResponse(body, 503, headers);
}

async function settleFakeTimersUntil(condition: () => boolean, maxTicks = 60): Promise<void> {
  for (let i = 0; i < maxTicks; i += 1) {
    if (condition()) {
      return;
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
  }
  throw new Error('Timed out waiting for condition under fake timers');
}

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const headSha2 = 'e'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);
const generation = 'd'.repeat(32);

function makeFile(path: string): FileEntry {
  return {
    status: 'M',
    old_path: path,
    new_path: path,
    old_id: '1'.repeat(40),
    new_id: '2'.repeat(40),
    old_mode: '100644',
    new_mode: '100644',
    additions: 1,
    deletions: 1,
    binary: false,
    large: false,
  };
}

const repository: Repository = {
  id: 42,
  name: { owner: 'owner', name: 'repo' },
  default_branch: 'main',
};

function commitHead(review: ReviewVersion): string {
  const target = review.review.target;
  if (target.kind !== 'commit') throw new Error('expected a commit review');
  return target.head_sha;
}

function makeReview(head = headSha, comments: ReviewVersion['review']['comments'] = []): ReviewVersion {
  return {
    revision: 1,
    review: {
      repository,
      target: { kind: 'commit', repo_id: 42, head_sha: head },
      generation,
      url: `http://localhost/review/owner/repo/compare/${baseSha}...${head}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
      comments,
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    },
  };
}

function makeComparison(
  review: ReviewVersion,
  files: FileEntry[] = [makeFile('src/app.ts')],
): ComparisonWithReview {
  return {
    snapshot: {
      repo: repository,
      source: 'github',
      base_sha: baseSha,
      head_sha: commitHead(review),
      merge_base_sha: mergeBaseSha,
      worktree: null,
    },
    target: review.review.target,
    files,
    url: review.review.url,
    branches: {
      base: 'main',
      head: 'feature/name',
      remote_head_matches_pin: true,
    },
    pr: {
      pull_request: null,
      open_url: null,
      unavailable: false,
    },
    review,
  };
}

function makeFileContent(file: FileEntry, text = 'hello\n'): FileContent {
  return {
    file,
    old_content: 'old\n',
    new_content: text,
    patch: null,
    placeholder: null,
  };
}

const configBody = {
  public_base: 'http://localhost/review/',
  api_base: 'http://localhost/review/api/',
  auth_required: true,
};

const sessionBody = {
  actor: { github_user_id: 7, login: 'alice' },
  csrf_token: 'csrf-token',
  expires_at: '2026-12-18T00:00:00Z',
};

describe('503 preparing retry and UI waiting state (T4)', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-12T10:00:00Z'));
    MockEventSource.instances = [];
    vi.stubGlobal('EventSource', MockEventSource);
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/review/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(
      null,
      '',
      `/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
    );
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    window.history.replaceState(null, '', '/review/');
  });

  it('honours retryAfterSeconds and header-only Retry-After via ReviewApiClient.compareWhenReady', async () => {
    const expected = makeComparison(makeReview());
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(preparingResponse(5))
      .mockResolvedValueOnce(preparingResponse(3, true))
      .mockResolvedValueOnce(jsonResponse(expected));
    vi.stubGlobal('fetch', fetchMock);

    const client = new ReviewApiClient(configBody);
    const delays: number[] = [];
    let resolved: ComparisonWithReview | null = null;
    const promise = client
      .compareWhenReady(
        {
          owner: 'owner',
          repo: 'repo',
          base: baseSha,
          head: headSha,
          repo_id: 42,
          merge_base_sha: mergeBaseSha,
        },
        {
          onPreparing: (_err, _attempt, delayMs) => {
            delays.push(delayMs);
          },
        },
      )
      .then((value) => {
        resolved = value;
      });

    await settleFakeTimersUntil(() => delays.length === 1);
    expect(delays).toEqual([5000]);

    // 4999ms is still before the 5s Retry-After deadline
    await vi.advanceTimersByTimeAsync(4999);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // 1ms later -> second attempt fires and gets Retry-After: 3 header-only (backoff 2s < 3s -> 3s)
    await vi.advanceTimersByTimeAsync(1);
    await settleFakeTimersUntil(() => delays.length === 2);
    expect(delays).toEqual([5000, 3000]);

    await vi.advanceTimersByTimeAsync(2999);
    expect(fetchMock).toHaveBeenCalledTimes(2);

    await vi.advanceTimersByTimeAsync(1);
    await promise;
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(resolved).toEqual(expected);
  });

  it('parseErrorResponse extracts retryAfterSeconds on 503 preparing and stops when maxWaitMs is reached', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(preparingResponse(5)));
    vi.stubGlobal('fetch', fetchMock);

    const client = new ReviewApiClient(configBody);
    const params = {
      owner: 'owner',
      repo: 'repo',
      base: baseSha,
      head: headSha,
      repo_id: 42,
      merge_base_sha: mergeBaseSha,
    };

    let settledError: unknown = null;
    const pending = client
      .compareWhenReady(params, { maxWaitMs: 12_000 })
      .catch((error: unknown) => {
        settledError = error;
        return error;
      });

    // t=0: attempt 1 -> retry_after_seconds=5 (5s)
    await settleFakeTimersUntil(() => fetchMock.mock.calls.length === 1);
    // t=5s: attempt 2 -> retry_after_seconds=5 (5s)
    await vi.advanceTimersByTimeAsync(5_000);
    await settleFakeTimersUntil(() => fetchMock.mock.calls.length === 2);
    // t=10s: attempt 3 -> remainingMs=2000 < retryAfterMs=5000, so retryWhenReady stops immediately.
    await vi.advanceTimersByTimeAsync(5_000);
    await settleFakeTimersUntil(() => settledError !== null);
    const err = await pending;
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).code).toBe('preparing');
    expect((err as ApiError).retryAfterSeconds).toBe(5);
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(PREPARING_MAX_WAIT_MS).toBeGreaterThanOrEqual(30 * 60 * 1000);
  });

  it('compare: shows cloning message across two preparing responses, honours retryAfterSeconds, then renders comparison', async () => {
    const file = makeFile('src/app.ts');
    const review = makeReview(headSha);
    const comparison = makeComparison(review, [file]);
    let compareCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) {
          compareCalls += 1;
          if (compareCalls <= 2) {
            return preparingResponse(4);
          }
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(makeFileContent(file, 'loaded compare line\n'));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => compareCalls === 1);
    expect(screen.getByRole('status')).toHaveTextContent(
      "Cloning repository. Large repositories can take a few minutes; this page will update when it's ready.",
    );

    // Honours retry_after_seconds: 4 (must not retry at 3999ms)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3999);
    });
    expect(compareCalls).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await settleFakeTimersUntil(() => compareCalls === 2);
    expect(screen.getByRole('status')).toHaveTextContent(
      "Cloning repository. Large repositories can take a few minutes; this page will update when it's ready.",
    );

    // Second retry honours retry_after_seconds: 4 (4s >= 2s backoff)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000);
    });
    await settleFakeTimersUntil(() => screen.queryAllByText('src/app.ts').length > 0);
    expect(compareCalls).toBe(3);
    expect(screen.queryByText(/Cloning repository\./)).not.toBeInTheDocument();
  });

  it('snapshot reopen: retries preparing on both POST /api/snapshot and POST /api/reviews/open with cloning message', async () => {
    const file = makeFile('src/snap.ts');
    const worktreeTarget = {
      kind: 'worktree' as const,
      repo_id: 42,
      mapping: 'main',
      head_sha: headSha,
      fingerprint: 'fp-1',
    };
    const baseReview = makeReview(headSha);
    const review: ReviewVersion = {
      ...baseReview,
      review: {
        ...baseReview.review,
        target: worktreeTarget,
      },
    };
    const snapshot: Snapshot = {
      repo: repository,
      source: 'local',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: { mapping: 'main', fingerprint: 'fp-1' },
    };

    window.history.replaceState(
      null,
      '',
      `/review/owner/repo/compare/main...WORKTREE?snapshot=${encodeURIComponent(JSON.stringify(snapshot))}&base_label=main&head_label=WORKTREE`,
    );

    let snapshotCalls = 0;
    let openCalls = 0;
    const viewedUrls: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.endsWith('/review/api/snapshot') && method === 'POST') {
          snapshotCalls += 1;
          if (snapshotCalls === 1) {
            return preparingResponse(2);
          }
          return jsonResponse({
            snapshot,
            target: worktreeTarget,
            files: [file],
          });
        }
        if (url.endsWith('/review/api/reviews/open') && method === 'POST') {
          openCalls += 1;
          if (openCalls <= 2) {
            return preparingResponse(3);
          }
          return jsonResponse(review);
        }
        if (url.includes('/viewed')) {
          viewedUrls.push(url);
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(makeFileContent(file));
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => snapshotCalls === 1);
    expect(screen.getByRole('status')).toHaveTextContent(
      "Cloning repository. Large repositories can take a few minutes; this page will update when it's ready.",
    );

    // Advance 2s -> snapshot succeeds -> openReview starts and gets 503 preparing
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await settleFakeTimersUntil(() => openCalls === 1);
    expect(snapshotCalls).toBe(2);
    expect(screen.getByRole('status')).toHaveTextContent(
      "Cloning repository. Large repositories can take a few minutes; this page will update when it's ready.",
    );

    // Advance 3s -> openReview second attempt still preparing
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await settleFakeTimersUntil(() => openCalls === 2);

    // Advance 3s -> openReview succeeds
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await settleFakeTimersUntil(() => screen.queryAllByText('src/snap.ts').length > 0);
    expect(openCalls).toBe(3);
    expect(viewedUrls).toHaveLength(1);
    const viewedUrl = new URL(viewedUrls[0], 'http://localhost');
    expect(viewedUrl.pathname).toBe(`/review/api/reviews/42/${headSha}/viewed`);
    expect(viewedUrl.searchParams.get('mapping')).toBe('main');
    expect(viewedUrl.searchParams.get('fingerprint')).toBe('fp-1');
    expect(screen.queryByText(/Cloning repository\./)).not.toBeInTheDocument();
  });

  it('compare: stops retrying on a non-preparing error and uses existing error handling', async () => {
    let compareCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) {
          compareCalls += 1;
          if (compareCalls === 1) {
            return preparingResponse(2);
          }
          return jsonResponse({ error: 'compare_failed', message: 'Diff engine failed.' }, 500);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => compareCalls === 1);
    expect(screen.getByRole('status')).toHaveTextContent(/Cloning repository\./);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await settleFakeTimersUntil(() => screen.queryByRole('alert') !== null);

    expect(compareCalls).toBe(2);
    expect(screen.getByRole('alert')).toHaveTextContent('compare_failed: Diff engine failed.');
    expect(screen.queryByText(/Cloning repository\./)).not.toBeInTheDocument();

    // No further retries happen
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(compareCalls).toBe(2);
  });

  it('navigating away aborts preparing retries and a stale retry cannot update a newer route', async () => {
    const file2 = makeFile('src/new-route.ts');
    const review2 = makeReview(headSha2);
    const comparison2 = makeComparison(review2, [file2]);

    const compareRequests: Array<{ head: string; signal?: AbortSignal }> = [];
    const staleCompareHolder: { resolve: ((response: Response) => void) | null } = { resolve: null };

    vi.stubGlobal(
      'fetch',
      vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return Promise.resolve(jsonResponse(configBody));
        if (url.endsWith('/review/api/auth/session')) return Promise.resolve(jsonResponse(sessionBody));
        if (url.includes('/review/api/compare')) {
          const parsed = new URL(url);
          const head = parsed.searchParams.get('head') ?? '';
          compareRequests.push({ head, signal: init?.signal ?? undefined });
          if (head === headSha) {
            if (compareRequests.filter((r) => r.head === headSha).length === 1) {
              return Promise.resolve(preparingResponse(2));
            }
            return new Promise<Response>((resolve) => {
              staleCompareHolder.resolve = resolve;
            });
          }
          return Promise.resolve(jsonResponse(comparison2));
        }
        if (url.includes('/viewed')) {
          return Promise.resolve(
            jsonResponse({
              revision: 1,
              viewed: { generation, github_user_id: 7, files: {} },
            }),
          );
        }
        if (url.endsWith('/review/api/file')) {
          return Promise.resolve(jsonResponse(makeFileContent(file2, 'new route diff\n')));
        }
        return Promise.resolve(jsonResponse({ error: 'unexpected', message: url }, 500));
      }),
    );

    render(<App />);

    // Wait for first route's attempt 1 (503 preparing) -> retry scheduled for 2s
    await settleFakeTimersUntil(() => compareRequests.length === 1);
    expect(compareRequests[0].head).toBe(headSha);

    // Advance 2s -> attempt 2 is now in-flight (unresolved)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await settleFakeTimersUntil(() => compareRequests.length === 2);
    const staleSignal = compareRequests[1].signal;
    expect(staleSignal?.aborted).toBe(false);

    // Navigate to a newer compare route
    await act(async () => {
      window.history.pushState(
        null,
        '',
        `/review/owner/repo/compare/${baseSha}...${headSha2}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
      );
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    await settleFakeTimersUntil(() => screen.queryAllByText('src/new-route.ts').length > 0);
    expect(staleSignal?.aborted).toBe(true);

    // Even if the stale request somehow resolves later with headSha's data, it must not overwrite route 2
    const staleFile = makeFile('src/stale-route.ts');
    const staleReview = makeReview(headSha);
    staleCompareHolder.resolve?.(jsonResponse(makeComparison(staleReview, [staleFile])));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });

    expect(screen.getAllByText('src/new-route.ts').length).toBeGreaterThan(0);
    expect(screen.queryByText('src/stale-route.ts')).not.toBeInTheDocument();
    expect(compareRequests.filter((r) => r.head === headSha)).toHaveLength(2);

    // Navigating away to landing page also aborts any active preparing retry loop
    await act(async () => {
      window.history.pushState(null, '', '/review/');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    await settleFakeTimersUntil(
      () => screen.queryByRole('heading', { name: /Open a GitHub diff review/i }) !== null,
    );
  });

  it('file scheduler: another file starts during preparing backoff and no duplicate request goes out for the waiting file', async () => {
    const fileA = makeFile('a.ts');
    const fileB = makeFile('b.ts');
    const snapshot: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    const calls: string[] = [];
    const loaded = new Set<string>();
    let aAttempts = 0;

    const scheduler = new FileFetchScheduler(
      {
        canDispatch: () => true,
        isEligible: (key) => !loaded.has(key),
        startFetch: async (_snap, file) => {
          const path = file.new_path ?? '';
          calls.push(path);
          if (path === 'a.ts') {
            aAttempts += 1;
            if (aAttempts === 1) {
              return {
                status: 'preparing',
                error: new ApiError(503, 'preparing', 'cloning repository; retry shortly', 5),
              };
            }
          }
          loaded.add(fileKey(file));
          return { status: 'done' };
        },
      },
      1, // maxConcurrent = 1 proves backoff sleep does not hold a concurrency slot
    );

    scheduler.setComparisonContext({ snapshot, files: [fileA, fileB] });
    scheduler.updateVisibility([
      { key: fileKey(fileA), visible: true },
      { key: fileKey(fileB), visible: true },
    ]);

    // a.ts starts, returns preparing (5s), frees slot -> b.ts starts immediately during a.ts backoff!
    await settleFakeTimersUntil(() => calls.length === 2);
    expect(calls).toEqual(['a.ts', 'b.ts']);

    // Duplicate visibility or priority events while a.ts is waiting must not dispatch a duplicate request
    scheduler.updateVisibility([{ key: fileKey(fileA), visible: true }]);
    scheduler.syncEligibleVisible();
    scheduler.enqueuePriority(snapshot, fileA);
    await vi.advanceTimersByTimeAsync(4999);
    expect(calls).toEqual(['a.ts', 'b.ts']);

    // Once the 5s backoff expires, a.ts retries and completes
    await vi.advanceTimersByTimeAsync(1);
    await settleFakeTimersUntil(() => calls.length === 3);
    expect(calls).toEqual(['a.ts', 'b.ts', 'a.ts']);
  });

  it('file reads: repeated preparing responses spanning >60s keep retrying and then load without cloning panel', async () => {
    const file = makeFile('src/large-file.ts');
    const review = makeReview(headSha);
    const comparison = makeComparison(review, [file]);
    let fileCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) return jsonResponse(comparison);
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          fileCalls += 1;
          // 7 preparing responses x 10s = 70s (> FILE_FETCH_TIMEOUT_MS = 60s)
          if (fileCalls <= 7) {
            return preparingResponse(10);
          }
          return jsonResponse(makeFileContent(file, 'eventually-loaded-line\n'));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => fileCalls === 1);
    expect(screen.queryByText(/Cloning repository\./)).not.toBeInTheDocument();
    expect(screen.getByText('Loading file diff...')).toBeInTheDocument();

    for (let attempt = 2; attempt <= 8; attempt += 1) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000);
      });
      await settleFakeTimersUntil(() => fileCalls === attempt);
    }

    await settleFakeTimersUntil(() => screen.queryByTestId('mock-pierre-diff') !== null);
    expect(fileCalls).toBe(8);
    expect(screen.queryByText('Loading file diff...')).not.toBeInTheDocument();
    expect(screen.getByTestId('mock-pierre-diff')).toHaveAttribute(
      'data-file-name',
      'src/large-file.ts',
    );
  });

  it('file reads: a single attempt that hangs to the 60s timer is terminal', async () => {
    const file = makeFile('src/hung-file.ts');
    const review = makeReview(headSha);
    const comparison = makeComparison(review, [file]);
    let fileCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) return jsonResponse(comparison);
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          fileCalls += 1;
          return await new Promise<Response>((_resolve, reject) => {
            init?.signal?.addEventListener(
              'abort',
              () => reject(new DOMException('Aborted', 'AbortError')),
              { once: true },
            );
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => fileCalls === 1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(FILE_FETCH_TIMEOUT_MS);
    });
    await settleFakeTimersUntil(
      () => screen.queryByText(/Timed out loading file diff\./) !== null,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(fileCalls).toBe(1);
    expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument();
  });

  it('file reads: once the preparing wait cap is reached, the per-file error shows', async () => {
    const file = makeFile('src/capped-file.ts');
    const review = makeReview(headSha);
    const comparison = makeComparison(review, [file]);
    let fileCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) return jsonResponse(comparison);
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          fileCalls += 1;
          return preparingResponse(600);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => fileCalls === 1);

    // 35 minutes cap with 10-minute (600s) retry-after: 0m, 10m, 20m, 30m -> at 30m remaining is 5m < 10m -> stops!
    for (let step = 0; step < 3; step += 1) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(600_000);
      });
    }
    await settleFakeTimersUntil(
      () => screen.queryByText(/cloning repository; retry shortly/) !== null,
    );

    const callsAtCap = fileCalls;
    expect(callsAtCap).toBe(4);
    expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_200_000);
    });
    expect(fileCalls).toBe(callsAtCap);
  });

  it('uses capped exponential backoff when 503 preparing omits retry_after_seconds', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(preparingResponse()));
    vi.stubGlobal('fetch', fetchMock);

    const delays: number[] = [];
    const client = new ReviewApiClient(configBody);
    const params = {
      owner: 'owner',
      repo: 'repo',
      base: baseSha,
      head: headSha,
      repo_id: 42,
      merge_base_sha: mergeBaseSha,
    };

    let caught: unknown = null;
    const pending = client
      .compareWhenReady(params, {
        maxWaitMs: 36_000,
        onPreparing: (_err, _attempt, delayMs) => {
          delays.push(delayMs);
        },
      })
      .catch((error: unknown) => {
        caught = error;
        return error;
      });

    // t=0 -> 1s, t=1s -> 2s, t=3s -> 4s, t=7s -> 8s, t=15s -> 10s, t=25s -> 10s, t=35s -> 1s remaining -> stops at t=36s
    const expectedDelays = [1000, 2000, 4000, 8000, 10_000, 10_000, 1000];
    for (let idx = 0; idx < expectedDelays.length; idx += 1) {
      await settleFakeTimersUntil(() => delays.length === idx + 1);
      await vi.advanceTimersByTimeAsync(expectedDelays[idx]);
    }
    await settleFakeTimersUntil(() => caught !== null);
    const err = await pending;
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).retryAfterSeconds).toBeNull();
    expect(delays).toEqual(expectedDelays);
  });

  it('file scheduler: abortForCooldown cancels preparing backoff timers cleanly and resumes priority/visible after cooldown', async () => {
    const fileA = makeFile('a.ts');
    const fileB = makeFile('b.ts');
    const snapshot: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    let cooldownActive = false;
    const cancelled: string[] = [];
    const calls: string[] = [];
    const loaded = new Set<string>();
    let aCalls = 0;

    const scheduler = new FileFetchScheduler({
      canDispatch: () => !cooldownActive,
      isEligible: (key) => !loaded.has(key),
      startFetch: async (_snap, file) => {
        const path = file.new_path ?? '';
        calls.push(path);
        if (path === 'a.ts') {
          aCalls += 1;
          if (aCalls === 1) {
            return {
              status: 'preparing',
              error: new ApiError(503, 'preparing', 'cloning repository; retry shortly', 5),
            };
          }
        }
        loaded.add(fileKey(file));
        return { status: 'done' };
      },
      onPreparingCancelled: (_snap, file) => {
        cancelled.push(file.new_path ?? '');
      },
    });

    scheduler.setComparisonContext({ snapshot, files: [fileA, fileB] });
    scheduler.enqueuePriority(snapshot, fileA);
    await settleFakeTimersUntil(() => calls.length === 1);

    // Rate-limit cooldown interrupts while a.ts is sleeping in preparing backoff
    cooldownActive = true;
    scheduler.abortForCooldown();
    expect(cancelled).toEqual(['a.ts']);

    // Old backoff timer does not fire
    await vi.advanceTimersByTimeAsync(10_000);
    expect(calls).toEqual(['a.ts']);

    // Cooldown clears -> priority item a.ts dispatches again and succeeds
    cooldownActive = false;
    scheduler.syncEligibleVisible();
    await settleFakeTimersUntil(() => calls.length === 2);
    expect(calls).toEqual(['a.ts', 'a.ts']);
  });

  it('comment creation on preparing shows retryable message and sends exactly one request', async () => {
    const file = makeFile('src/comment.ts');
    const review = makeReview(headSha);
    const comparison = makeComparison(review, [file]);
    let commentPosts = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) return jsonResponse(comparison);
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(makeFileContent(file, 'commentable line\n'));
        }
        if (url.includes('/comments') && method === 'POST') {
          commentPosts += 1;
          return preparingResponse(3);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);

    await settleFakeTimersUntil(() => screen.queryByTestId('mock-pierre-diff') !== null);

    fireEvent.click(screen.getByRole('button', { name: /Comment on file/i }));
    const textarea = screen.getByPlaceholderText('Write feedback...');
    fireEvent.change(textarea, { target: { value: 'Check edge case here' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));

    await settleFakeTimersUntil(
      () => screen.queryByText('Repository is updating; try again in a moment') !== null,
    );

    expect(commentPosts).toBe(1);
    expect(textarea).toHaveValue('Check edge case here');
    expect(screen.getByRole('button', { name: 'Save comment' })).toBeEnabled();

    // Must never auto-replay
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(commentPosts).toBe(1);
  });

  it('retryWhenReady checks preparation deadline before dispatch when Retry-After reaches budget or timer wakes late', async () => {
    // Subcase A: 2s remaining and Retry-After: 2 -> stops immediately without sleeping to deadline or dispatching again
    let callsA = 0;
    let settledA: unknown = null;
    const delaysA: number[] = [];
    const pendingA = retryWhenReady(
      async () => {
        callsA += 1;
        if (callsA === 1) {
          throw new ApiError(503, 'preparing', 'cloning repository; retry shortly', 8);
        }
        throw new ApiError(503, 'preparing', 'cloning repository; retry shortly', 2);
      },
      {
        maxWaitMs: 10_000,
        onPreparing: (_err, _attempt, delayMs) => {
          delaysA.push(delayMs);
        },
      },
    ).catch((e: unknown) => {
      settledA = e;
      return e;
    });

    await settleFakeTimersUntil(() => delaysA.length === 1);
    expect(delaysA).toEqual([8000]);
    await vi.advanceTimersByTimeAsync(8000);
    await settleFakeTimersUntil(() => settledA !== null);
    const errA = await pendingA;
    expect(errA).toBeInstanceOf(ApiError);
    expect((errA as ApiError).code).toBe('preparing');
    expect(callsA).toBe(2);
    expect(delaysA).toEqual([8000]);

    // Subcase B: a delayed timer wakes after deadlineMs -> does not dispatch another request
    let callsB = 0;
    let settledB: unknown = null;
    const startMs = Date.now();
    const pendingB = retryWhenReady(
      async () => {
        callsB += 1;
        throw new ApiError(503, 'preparing', 'cloning repository; retry shortly', 1);
      },
      { deadlineMs: startMs + 5_000 },
    ).catch((e: unknown) => {
      settledB = e;
      return e;
    });

    await settleFakeTimersUntil(() => callsB === 1);
    // Simulate event-loop / timer delay jumping past the deadline
    vi.setSystemTime(startMs + 5_500);
    await vi.advanceTimersByTimeAsync(1_000);
    await settleFakeTimersUntil(() => settledB !== null);
    const errB = await pendingB;
    expect(errB).toBeInstanceOf(ApiError);
    expect((errB as ApiError).code).toBe('preparing');
    expect(callsB).toBe(1);
  });

  it('compareWhenReady, reopenSnapshotWhenReady, and openReviewWhenReady abort active requests and stalled bodies at preparation deadline while preserving epoch cancellation', async () => {
    const snapshot: Snapshot = {
      repo: repository,
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };
    const params = {
      owner: 'owner',
      repo: 'repo',
      base: baseSha,
      head: headSha,
      repo_id: 42,
      merge_base_sha: mergeBaseSha,
    };
    const observedSignals: Array<AbortSignal | undefined> = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        observedSignals.push(init?.signal ?? undefined);
        if (url.includes('/review/api/compare')) {
          return await new Promise<Response>((_resolve, reject) => {
            init?.signal?.addEventListener(
              'abort',
              () => reject(new DOMException('Aborted', 'AbortError')),
              { once: true },
            );
          });
        }
        // Stalled response body on snapshot and reviews/open (never resolves .json())
        return {
          ok: true,
          status: 200,
          type: 'basic',
          headers: new Headers({ 'content-type': 'application/json' }),
          json: () => new Promise<unknown>(() => {}),
        } as unknown as Response;
      }),
    );

    const client = new ReviewApiClient(configBody);

    // 1. compareWhenReady active request stalls until deadline
    let compareErr: unknown = null;
    const comparePending = client
      .compareWhenReady(params, { maxWaitMs: 5_000 })
      .catch((e: unknown) => {
        compareErr = e;
        return e;
      });
    await settleFakeTimersUntil(() => observedSignals.length === 1);
    expect(observedSignals[0]?.aborted).toBe(false);
    await vi.advanceTimersByTimeAsync(5_000);
    await settleFakeTimersUntil(() => compareErr !== null);
    expect(observedSignals[0]?.aborted).toBe(true);
    expect(compareErr).toBeInstanceOf(ApiError);
    expect((compareErr as ApiError).code).toBe('request_timeout');

    // 2. reopenSnapshotWhenReady response body stalls until deadline
    let reopenErr: unknown = null;
    const reopenPending = client
      .reopenSnapshotWhenReady(snapshot, { csrfToken: 'csrf-1' }, { maxWaitMs: 4_000 })
      .catch((e: unknown) => {
        reopenErr = e;
        return e;
      });
    await settleFakeTimersUntil(() => observedSignals.length === 2);
    await vi.advanceTimersByTimeAsync(4_000);
    await settleFakeTimersUntil(() => reopenErr !== null);
    expect(observedSignals[1]?.aborted).toBe(true);
    expect(reopenErr).toBeInstanceOf(ApiError);
    expect((reopenErr as ApiError).code).toBe('request_timeout');

    // 3. openReviewWhenReady response body stalls until deadline
    let openErr: unknown = null;
    const openPending = client
      .openReviewWhenReady(snapshot, { csrfToken: 'csrf-1' }, { maxWaitMs: 3_000 })
      .catch((e: unknown) => {
        openErr = e;
        return e;
      });
    await settleFakeTimersUntil(() => observedSignals.length === 3);
    await vi.advanceTimersByTimeAsync(3_000);
    await settleFakeTimersUntil(() => openErr !== null);
    expect(observedSignals[2]?.aborted).toBe(true);
    expect(openErr).toBeInstanceOf(ApiError);
    expect((openErr as ApiError).code).toBe('request_timeout');

    await Promise.all([comparePending, reopenPending, openPending]);

    // 4. Epoch cancellation still aborts compareWhenReady cleanly with the epoch signal
    const epochController = new AbortController();
    let epochErr: unknown = null;
    const epochReason = new DOMException('Epoch cancelled', 'AbortError');
    const epochPending = client
      .compareWhenReady(params, { maxWaitMs: 30_000, signal: epochController.signal })
      .catch((e: unknown) => {
        epochErr = e;
        return e;
      });
    await settleFakeTimersUntil(() => observedSignals.length === 4);
    epochController.abort(epochReason);
    await settleFakeTimersUntil(() => epochErr !== null);
    expect(observedSignals[3]?.aborted).toBe(true);
    expect(epochErr).toBe(epochReason);
    await epochPending;
  });

  it('App compare: stalled attempt after 503 preparing settles at 35m budget, clears cloning message, and surfaces comparison error', async () => {
    let compareCalls = 0;
    let secondCompareSignal: AbortSignal | undefined;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) {
          compareCalls += 1;
          if (compareCalls === 1) {
            return preparingResponse(5);
          }
          secondCompareSignal = init?.signal ?? undefined;
          // Stalled body / never resolves .json()
          return {
            ok: true,
            status: 200,
            type: 'basic',
            headers: new Headers({ 'content-type': 'application/json' }),
            json: () => new Promise<unknown>(() => {}),
          } as unknown as Response;
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(() => compareCalls === 1);
    expect(screen.getByRole('status')).toHaveTextContent(/Cloning repository\./);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    await settleFakeTimersUntil(() => compareCalls === 2);
    expect(secondCompareSignal?.aborted).toBe(false);

    // Advance to the end of the 35-minute budget -> active request aborts, cloning clears, error banner shows
    await act(async () => {
      await vi.advanceTimersByTimeAsync(PREPARING_MAX_WAIT_MS - 5_000);
    });
    await settleFakeTimersUntil(() => screen.queryByRole('alert') !== null);
    expect(secondCompareSignal?.aborted).toBe(true);
    expect(screen.queryByText(/Cloning repository\./)).not.toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent(
      'preparing: cloning repository; retry shortly',
    );
  });

  it('file scheduler: explicit priority file load waiting on preparing survives mutation cooldown even after scrolling away without dispatching during cooldown', async () => {
    const fileA = makeFile('a.ts');
    const snapshot: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    let cooldownActive = false;
    const calls: string[] = [];
    const loaded = new Set<string>();
    const cancelled: Array<{ path: string; reason: string }> = [];
    let aAttempts = 0;

    const scheduler = new FileFetchScheduler({
      canDispatch: () => !cooldownActive,
      isEligible: (key) => !loaded.has(key),
      startFetch: async (_snap, file) => {
        const path = file.new_path ?? '';
        calls.push(path);
        aAttempts += 1;
        if (aAttempts === 1) {
          return {
            status: 'preparing',
            error: new ApiError(503, 'preparing', 'cloning repository; retry shortly', 5),
          };
        }
        loaded.add(fileKey(file));
        return { status: 'done' };
      },
      onPreparingCancelled: (_snap, file, reason) => {
        cancelled.push({ path: file.new_path ?? '', reason });
      },
    });

    scheduler.setComparisonContext({ snapshot, files: [fileA] });
    scheduler.enqueuePriority(snapshot, fileA);
    await settleFakeTimersUntil(() => calls.length === 1);

    // Mutation 429 starts cooldown (abortForCooldown is NOT called) and user scrolls away
    cooldownActive = true;
    scheduler.updateVisibility([{ key: fileKey(fileA), visible: false }]);

    // Timer expires during cooldown: must NOT dispatch while canDispatch() is false
    await vi.advanceTimersByTimeAsync(5_000);
    expect(calls).toEqual(['a.ts']);
    expect(cancelled).toEqual([{ path: 'a.ts', reason: 'cooldown' }]);

    await vi.advanceTimersByTimeAsync(20_000);
    expect(calls).toEqual(['a.ts']);

    // Cooldown ends -> syncEligibleVisible drains retained priority request even though offscreen
    cooldownActive = false;
    scheduler.syncEligibleVisible();
    await settleFakeTimersUntil(() => calls.length === 2);
    expect(calls).toEqual(['a.ts', 'a.ts']);
    expect(loaded.has(fileKey(fileA))).toBe(true);
  });

  it('file scheduler: visibility preparing retry that scrolls out of view before timer expires is cancelled, while priority retry stays exempt', async () => {
    const fileA = makeFile('a.ts');
    const fileB = makeFile('b.ts');
    const snapshot: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    const calls: string[] = [];
    const loaded = new Set<string>();
    const cancelled: Array<{ path: string; reason: string }> = [];
    const attempts = new Map<string, number>();

    const scheduler = new FileFetchScheduler({
      canDispatch: () => true,
      isEligible: (key) => !loaded.has(key),
      startFetch: async (_snap, file) => {
        const path = file.new_path ?? '';
        const count = (attempts.get(path) ?? 0) + 1;
        attempts.set(path, count);
        calls.push(path);
        if (count === 1) {
          return {
            status: 'preparing',
            error: new ApiError(503, 'preparing', 'cloning repository; retry shortly', 5),
          };
        }
        loaded.add(fileKey(file));
        return { status: 'done' };
      },
      onPreparingCancelled: (_snap, file, reason) => {
        cancelled.push({ path: file.new_path ?? '', reason });
      },
    });

    scheduler.setComparisonContext({ snapshot, files: [fileA, fileB] });
    // fileA is visibility-driven; fileB is explicit priority
    scheduler.updateVisibility([
      { key: fileKey(fileA), visible: true },
      { key: fileKey(fileB), visible: true },
    ]);
    await settleFakeTimersUntil(() => calls.length === 2);
    scheduler.enqueuePriority(snapshot, fileB); // harmless if already inFlight/waiting, ensures fileB is priority
    // Actually fileB was already in preparingWait with reason 'visibility'; enqueuePriority promotes it to 'priority'!

    // Both scroll out of view during preparing backoff
    scheduler.updateVisibility([
      { key: fileKey(fileA), visible: false },
      { key: fileKey(fileB), visible: false },
    ]);

    // Timer expires: fileA (visibility) is cancelled; fileB (priority) is exempt and completes
    await vi.advanceTimersByTimeAsync(5_000);
    await settleFakeTimersUntil(() => calls.length === 3);
    expect(calls).toEqual(['a.ts', 'b.ts', 'b.ts']);
    expect(cancelled).toEqual([{ path: 'a.ts', reason: 'ineligible' }]);
    expect(loaded.has(fileKey(fileB))).toBe(true);
    expect(loaded.has(fileKey(fileA))).toBe(false);
  });

  it('file scheduler: queued retry dropped after timer clears loading/cancels/resets retry history across all queue-dropping paths', async () => {
    const snapshot: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    const createHarness = (maxWaitMs = 20_000) => {
      const fileA = makeFile('a.ts');
      const fileB = makeFile('b.ts');
      const fileC = makeFile('c.ts');
      const calls: string[] = [];
      const cancelled: Array<{ path: string; reason: string }> = [];
      const exhausted: string[] = [];
      const ineligibleKeys = new Set<string>();
      let cooldownActive = false;
      let aMode: 'preparing' | 'done' = 'preparing';
      let bResolver: (() => void) | null = null;
      let cMode: 'preparing' | 'done' = 'preparing';

      const scheduler = new FileFetchScheduler(
        {
          canDispatch: () => !cooldownActive,
          isEligible: (key) => !ineligibleKeys.has(key),
          startFetch: async (_snap, file) => {
            const path = file.new_path ?? '';
            calls.push(path);
            if (path === 'a.ts' && aMode === 'preparing') {
              return {
                status: 'preparing',
                error: new ApiError(503, 'preparing', 'cloning repository; retry shortly', 2),
              };
            }
            if (path === 'c.ts' && cMode === 'preparing') {
              return {
                status: 'preparing',
                error: new ApiError(503, 'preparing', 'cloning repository; retry shortly', 2),
              };
            }
            if (path === 'b.ts') {
              await new Promise<void>((resolve) => {
                bResolver = resolve;
              });
            }
            return { status: 'done' };
          },
          onPreparingCancelled: (_snap, file, reason) => {
            cancelled.push({ path: file.new_path ?? '', reason });
          },
          onPreparingExhausted: (_snap, file) => {
            exhausted.push(file.new_path ?? '');
          },
        },
        1,
        maxWaitMs,
      );
      scheduler.setComparisonContext({ snapshot, files: [fileA, fileB, fileC] });
      return {
        fileA,
        fileB,
        fileC,
        calls,
        cancelled,
        exhausted,
        ineligibleKeys,
        setCooldown: (value: boolean) => {
          cooldownActive = value;
        },
        setAMode: (value: 'preparing' | 'done') => {
          aMode = value;
        },
        setCMode: (value: 'preparing' | 'done') => {
          cMode = value;
        },
        releaseB: () => {
          const resolve = bResolver;
          bResolver = null;
          resolve?.();
        },
        scheduler,
      };
    };

    // 1. updateVisibility(visible: false) drops queued retry from visibilityQueue -> notifies & resets budget
    {
      const h = createHarness(20_000);
      h.scheduler.updateVisibility([
        { key: fileKey(h.fileA), visible: true },
        { key: fileKey(h.fileB), visible: true },
      ]);
      await settleFakeTimersUntil(() => h.calls.length === 2);
      // a.ts timer fires at 2s while b.ts holds the single slot -> a.ts enters visibilityQueue
      await vi.advanceTimersByTimeAsync(2_000);
      expect(h.cancelled).toEqual([]);

      // Scroll a.ts out of view while queued
      h.scheduler.updateVisibility([{ key: fileKey(h.fileA), visible: false }]);
      expect(h.cancelled).toEqual([{ path: 'a.ts', reason: 'ineligible' }]);

      // Advance past the original 20s maxWaitMs budget, release b.ts, and explicitly load a.ts
      await vi.advanceTimersByTimeAsync(25_000);
      h.releaseB();
      await settleFakeTimersUntil(() => true);
      h.scheduler.enqueuePriority(snapshot, h.fileA);
      await settleFakeTimersUntil(() => h.calls.length === 3);
      // Fresh budget: another 503 preparing schedules a retry instead of exhausting!
      expect(h.exhausted).toEqual([]);
      h.setAMode('done');
      await vi.advanceTimersByTimeAsync(2_000);
      await settleFakeTimersUntil(() => h.calls.length === 4);
      expect(h.calls).toEqual(['a.ts', 'b.ts', 'a.ts', 'a.ts']);
    }

    // 2. clearVisibleKeys() drops queued retry -> notifies & resets budget
    {
      const h = createHarness(20_000);
      h.scheduler.updateVisibility([
        { key: fileKey(h.fileA), visible: true },
        { key: fileKey(h.fileB), visible: true },
      ]);
      await settleFakeTimersUntil(() => h.calls.length === 2);
      await vi.advanceTimersByTimeAsync(2_000);
      h.scheduler.clearVisibleKeys();
      expect(h.cancelled).toEqual([{ path: 'a.ts', reason: 'ineligible' }]);

      await vi.advanceTimersByTimeAsync(25_000);
      h.releaseB();
      h.scheduler.enqueuePriority(snapshot, h.fileA);
      await settleFakeTimersUntil(() => h.calls.length === 3);
      expect(h.exhausted).toEqual([]);
    }

    // 3. syncEligibleVisible() drops queued retry when ineligible -> notifies & resets budget
    {
      const h = createHarness(20_000);
      h.scheduler.updateVisibility([
        { key: fileKey(h.fileA), visible: true },
        { key: fileKey(h.fileB), visible: true },
      ]);
      await settleFakeTimersUntil(() => h.calls.length === 2);
      await vi.advanceTimersByTimeAsync(2_000);
      h.ineligibleKeys.add(fileKey(h.fileA));
      h.scheduler.syncEligibleVisible();
      expect(h.cancelled).toEqual([{ path: 'a.ts', reason: 'ineligible' }]);

      await vi.advanceTimersByTimeAsync(25_000);
      h.ineligibleKeys.delete(fileKey(h.fileA));
      h.releaseB();
      h.scheduler.enqueuePriority(snapshot, h.fileA);
      await settleFakeTimersUntil(() => h.calls.length === 3);
      expect(h.exhausted).toEqual([]);
    }

    // 4. drain() eligibility skip drops queued retry -> notifies & resets budget
    {
      const h = createHarness(20_000);
      h.scheduler.updateVisibility([
        { key: fileKey(h.fileA), visible: true },
        { key: fileKey(h.fileB), visible: true },
      ]);
      await settleFakeTimersUntil(() => h.calls.length === 2);
      await vi.advanceTimersByTimeAsync(2_000);
      // Mark ineligible WITHOUT calling syncEligibleVisible(), then release b.ts so drain() skips a.ts
      h.ineligibleKeys.add(fileKey(h.fileA));
      h.releaseB();
      await settleFakeTimersUntil(() => h.cancelled.length === 1);
      expect(h.cancelled).toEqual([{ path: 'a.ts', reason: 'ineligible' }]);

      await vi.advanceTimersByTimeAsync(25_000);
      h.ineligibleKeys.delete(fileKey(h.fileA));
      h.scheduler.enqueuePriority(snapshot, h.fileA);
      await settleFakeTimersUntil(() => h.calls.length === 3);
      expect(h.exhausted).toEqual([]);
    }

    // 5. abortForCooldown() drops queued visibility retry and retains queued priority retry while notifying both
    {
      const h = createHarness(20_000);
      // First get c.ts into preparingWait as priority while slot is free, then occupy slot with b.ts
      h.scheduler.enqueuePriority(snapshot, h.fileC);
      await settleFakeTimersUntil(() => h.calls.length === 1); // c.ts -> preparingWait(2s)
      h.scheduler.updateVisibility([
        { key: fileKey(h.fileA), visible: true },
        { key: fileKey(h.fileB), visible: true },
      ]);
      await settleFakeTimersUntil(() => h.calls.length === 3); // a.ts -> preparingWait(2s), b.ts holds slot
      await vi.advanceTimersByTimeAsync(2_000); // c.ts -> priorityQueue, a.ts -> visibilityQueue

      h.setCooldown(true);
      h.scheduler.abortForCooldown();
      expect(h.cancelled).toEqual([
        { path: 'a.ts', reason: 'cooldown' },
        { path: 'c.ts', reason: 'cooldown' },
      ]);

      await vi.advanceTimersByTimeAsync(25_000);
      h.setCooldown(false);
      h.scheduler.updateVisibility([
        { key: fileKey(h.fileA), visible: false },
        { key: fileKey(h.fileB), visible: false },
      ]);
      // syncEligibleVisible drains retained priority c.ts (without visibility) and gets a fresh budget
      h.scheduler.syncEligibleVisible();
      await settleFakeTimersUntil(() => h.calls.length === 4);
      expect(h.calls[3]).toBe('c.ts');
      expect(h.exhausted).toEqual([]);
      h.setCMode('done');
      await vi.advanceTimersByTimeAsync(2_000);
      await settleFakeTimersUntil(() => h.calls.length === 5);
      expect(h.calls[4]).toBe('c.ts');
    }
  });

  it('App integration: queued visibility retry scrolled out while slots are busy clears loading and gets a fresh retry budget on later explicit load', async () => {
    class LocalControlledObserver implements IntersectionObserver {
      static latest: LocalControlledObserver | null = null;
      readonly root: Element | Document | null = null;
      readonly rootMargin: string = '0px';
      readonly scrollMargin: string = '0px';
      readonly thresholds: ReadonlyArray<number> = [0];
      private readonly cb: IntersectionObserverCallback;
      private readonly byPath = new Map<string, Element>();

      constructor(cb: IntersectionObserverCallback) {
        this.cb = cb;
        LocalControlledObserver.latest = this;
      }

      observe(target: Element): void {
        const path = target.getAttribute('data-file-path');
        if (path) this.byPath.set(path, target);
      }

      unobserve(target: Element): void {
        for (const [p, el] of this.byPath) {
          if (el === target) this.byPath.delete(p);
        }
      }

      disconnect(): void {
        this.byPath.clear();
      }

      takeRecords(): IntersectionObserverEntry[] {
        return [];
      }

      emit(updates: Array<{ path: string; isIntersecting: boolean }>): void {
        const rect = {
          bottom: 100,
          height: 100,
          left: 0,
          right: 100,
          top: 0,
          width: 100,
          x: 0,
          y: 0,
          toJSON: () => ({}),
        } as DOMRectReadOnly;
        const entries = updates.flatMap(({ path, isIntersecting }) => {
          const target = this.byPath.get(path);
          return target
            ? [
                {
                  boundingClientRect: rect,
                  intersectionRatio: isIntersecting ? 1 : 0,
                  intersectionRect: rect,
                  isIntersecting,
                  rootBounds: rect,
                  target,
                  time: Date.now(),
                } as IntersectionObserverEntry,
              ]
            : [];
        });
        if (entries.length > 0) this.cb(entries, this);
      }
    }

    vi.stubGlobal('IntersectionObserver', LocalControlledObserver);

    const files = [
      makeFile('src/file-a.ts'),
      makeFile('src/file-b.ts'),
      makeFile('src/file-c.ts'),
      makeFile('src/file-d.ts'),
      makeFile('src/file-e.ts'),
    ];
    const review = makeReview(headSha);
    const comparison = makeComparison(review, files);
    const pendingFiles = new Map<string, (resp: Response) => void>();
    const requested: string[] = [];
    let fileACalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) return jsonResponse(comparison);
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? '';
          requested.push(path);
          if (path === 'src/file-a.ts') {
            fileACalls += 1;
            if (fileACalls <= 2) {
              return preparingResponse(2);
            }
            return jsonResponse(makeFileContent(files[0], 'loaded a\n'));
          }
          return await new Promise<Response>((resolve) => {
            pendingFiles.set(path, resolve);
          });
        }
        if (url.includes('/comments') && method === 'POST') {
          return new Response(
            JSON.stringify({
              error: 'github_rate_limited',
              message: 'Rate limited',
              retry_after_seconds: 5,
            }),
            {
              status: 429,
              headers: { 'content-type': 'application/json', 'Retry-After': '5' },
            },
          );
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(
      () =>
        LocalControlledObserver.latest !== null &&
        screen.queryByLabelText('Diff for src/file-e.ts') !== null,
    );

    await act(async () => {
      LocalControlledObserver.latest!.emit(
        files.map((f) => ({ path: f.new_path!, isIntersecting: true })),
      );
      await Promise.resolve();
    });

    // file-a gets 503 preparing(2), freeing a slot for file-e -> all 4 slots (b,c,d,e) are busy!
    await settleFakeTimersUntil(() => requested.length === 5);
    const cardA = screen.getByLabelText('Diff for src/file-a.ts');
    expect(within(cardA).getByText('Loading file diff...')).toBeInTheDocument();

    // Advance 2s -> file-a's timer fires while slots b,c,d,e are busy -> moves to visibilityQueue
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(fileACalls).toBe(1);

    // User scrolls file-a out of view while it's waiting in visibilityQueue
    await act(async () => {
      LocalControlledObserver.latest!.emit([{ path: 'src/file-a.ts', isIntersecting: false }]);
      await Promise.resolve();
    });

    // Trigger a mutation 429 (which doesn't call abortForCooldown): because fileLoading[file-a]
    // was cleared when dropped from visibilityQueue, cardA shows Paused instead of stuck Loading!
    await act(async () => {
      fireEvent.click(within(cardA).getByRole('button', { name: /Comment on file/i }));
    });
    await act(async () => {
      fireEvent.change(within(cardA).getByPlaceholderText('Write feedback...'), {
        target: { value: 'probe cooldown' },
      });
      fireEvent.click(within(cardA).getByRole('button', { name: 'Save comment' }));
      await Promise.resolve();
    });
    await settleFakeTimersUntil(
      () => within(cardA).queryByText('Paused during rate-limit cooldown.') !== null,
    );
    expect(within(cardA).queryByText('Loading file diff...')).not.toBeInTheDocument();

    // Resolve busy files b..e, let cooldown expire, and advance past the entire 35m PREPARING_MAX_WAIT_MS
    await act(async () => {
      for (const f of files.slice(1)) {
        pendingFiles.get(f.new_path!)?.(jsonResponse(makeFileContent(f)));
      }
      await Promise.resolve();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(PREPARING_MAX_WAIT_MS + 1_000);
    });

    // User explicitly clicks file-a in FileTree -> gets a fresh 35m retry budget (not exhausted!)
    await act(async () => {
      fireEvent.click(
        within(screen.getByLabelText('Changed files')).getByRole('button', {
          name: /src\/file-a\.ts/i,
        }),
      );
      await Promise.resolve();
    });
    await settleFakeTimersUntil(() => fileACalls === 2);
    expect(within(cardA).getByText('Loading file diff...')).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    await settleFakeTimersUntil(() => fileACalls === 3);
    await settleFakeTimersUntil(
      () => within(cardA).queryByTestId('mock-pierre-diff') !== null,
    );
  });

  it('retryWhenReady: rejects a late success that settles at or after deadlineMs before the timer fires, while preserving epoch cancellation', async () => {
    const startMs = Date.now();

    // 1. Success resolving at/after deadlineMs before deadline timer runs is rejected with timeout/lastError
    {
      let resolveRun: ((value: string) => void) | null = null;
      const promise = retryWhenReady(
        () =>
          new Promise<string>((resolve) => {
            resolveRun = resolve;
          }),
        { deadlineMs: startMs + 5_000 },
      ).then(
        (value) => ({ status: 'resolved' as const, value }),
        (error: unknown) => ({ status: 'rejected' as const, error }),
      );

      await settleFakeTimersUntil(() => resolveRun !== null);
      // Advance wall clock past deadline WITHOUT firing the deadline timer (simulates delayed timer)
      vi.setSystemTime(startMs + 5_000);
      resolveRun!('late-ok');
      const outcome = await promise;
      expect(outcome.status).toBe('rejected');
      if (outcome.status === 'rejected') {
        expect(outcome.error).toBeInstanceOf(ApiError);
        expect((outcome.error as ApiError).code).toBe('request_timeout');
      }
    }

    // 2. Late success after an earlier preparing error preserves lastPreparingError
    {
      vi.setSystemTime(startMs);
      let attempt = 0;
      let resolveSecond: ((value: string) => void) | null = null;
      const promise = retryWhenReady(
        () => {
          attempt += 1;
          if (attempt === 1) {
            return Promise.reject(
              new ApiError(503, 'preparing', 'still cloning', 2),
            );
          }
          return new Promise<string>((resolve) => {
            resolveSecond = resolve;
          });
        },
        { deadlineMs: startMs + 5_000 },
      ).then(
        (value) => ({ status: 'resolved' as const, value }),
        (error: unknown) => ({ status: 'rejected' as const, error }),
      );

      await vi.advanceTimersByTimeAsync(2_000);
      await settleFakeTimersUntil(() => resolveSecond !== null);
      vi.setSystemTime(startMs + 5_000);
      resolveSecond!('late-ok-2');
      const outcome = await promise;
      expect(outcome.status).toBe('rejected');
      if (outcome.status === 'rejected') {
        expect(outcome.error).toBeInstanceOf(ApiError);
        expect((outcome.error as ApiError).code).toBe('preparing');
      }
    }

    // 3. Epoch cancellation still wins with caller signal reason even if Date.now() >= deadlineMs
    {
      vi.setSystemTime(startMs);
      const epochController = new AbortController();
      const abortReason = new DOMException('epoch changed', 'AbortError');
      let resolveRun: ((value: string) => void) | null = null;
      const promise = retryWhenReady(
        () =>
          new Promise<string>((resolve) => {
            resolveRun = resolve;
          }),
        { deadlineMs: startMs + 5_000, signal: epochController.signal },
      ).then(
        (value) => ({ status: 'resolved' as const, value }),
        (error: unknown) => ({ status: 'rejected' as const, error }),
      );

      await settleFakeTimersUntil(() => resolveRun !== null);
      vi.setSystemTime(startMs + 5_000);
      epochController.abort(abortReason);
      resolveRun!('late-after-epoch-abort');
      const outcome = await promise;
      expect(outcome.status).toBe('rejected');
      if (outcome.status === 'rejected') {
        expect(outcome.error).toBe(abortReason);
      }
    }

    // 4. Success strictly before deadlineMs is preserved
    {
      vi.setSystemTime(startMs);
      let resolveRun: ((value: string) => void) | null = null;
      const promise = retryWhenReady(
        () =>
          new Promise<string>((resolve) => {
            resolveRun = resolve;
          }),
        { deadlineMs: startMs + 5_000 },
      );

      await settleFakeTimersUntil(() => resolveRun !== null);
      vi.setSystemTime(startMs + 4_999);
      resolveRun!('timely-ok');
      await expect(promise).resolves.toBe('timely-ok');
    }
  });

  it('file scheduler: retains priority Retry-After across shorter and longer sibling 429 cooldowns even when offscreen', async () => {
    const snapshot: Snapshot = {
      repo: repository,
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    const runCooldownCase = async (retryAfterSec: number, cooldownMs: number) => {
      const fileA = makeFile('a.ts');
      const fileB = makeFile('b.ts');
      let cooldownActive = false;
      const calls: Array<{ path: string; at: number }> = [];
      const cancelled: Array<{ path: string; reason: string }> = [];
      let aMode: 'preparing' | 'done' = 'preparing';
      const t0 = Date.now();

      const scheduler = new FileFetchScheduler(
        {
          canDispatch: () => !cooldownActive,
          isEligible: () => true,
          startFetch: async (_snap, file) => {
            calls.push({ path: file.new_path!, at: Date.now() - t0 });
            if (file.new_path === 'a.ts' && aMode === 'preparing') {
              aMode = 'done';
              return {
                status: 'preparing',
                error: new ApiError(503, 'preparing', 'cloning', retryAfterSec),
              };
            }
            return { status: 'done' };
          },
          onPreparingCancelled: (_snap, file, reason) => {
            cancelled.push({ path: file.new_path!, reason });
          },
        },
        2,
        30_000,
      );
      scheduler.setComparisonContext({ snapshot, files: [fileA, fileB] });

      // Explicit priority click on a.ts -> 503 preparing(retryAfterSec)
      scheduler.enqueuePriority(snapshot, fileA);
      await settleFakeTimersUntil(() => calls.length === 1);
      expect(calls[0]).toEqual({ path: 'a.ts', at: 0 });

      // Sibling file hits 429 cooldown immediately and user scrolls a.ts offscreen
      cooldownActive = true;
      scheduler.abortForCooldown();
      scheduler.updateVisibility([{ key: fileKey(fileA), visible: false }]);
      expect(cancelled).toEqual([{ path: 'a.ts', reason: 'cooldown' }]);

      const expectedResumeMs = Math.max(retryAfterSec * 1000, cooldownMs);

      if (cooldownMs < retryAfterSec * 1000) {
        // Cooldown ends BEFORE Retry-After: must NOT dispatch a.ts yet!
        await vi.advanceTimersByTimeAsync(cooldownMs);
        cooldownActive = false;
        scheduler.syncEligibleVisible();
        await settleFakeTimersUntil(() => true);
        expect(calls).toHaveLength(1);

        // Just before Retry-After expires: still not dispatched
        await vi.advanceTimersByTimeAsync(expectedResumeMs - cooldownMs - 1);
        expect(calls).toHaveLength(1);

        // Exact Retry-After boundary -> dispatches offscreen retained priority a.ts
        await vi.advanceTimersByTimeAsync(1);
      } else {
        // Retry-After expires BEFORE cooldown: must NOT dispatch during cooldown!
        await vi.advanceTimersByTimeAsync(retryAfterSec * 1000);
        await settleFakeTimersUntil(() => true);
        expect(calls).toHaveLength(1);

        // Still inside cooldown: no dispatch
        await vi.advanceTimersByTimeAsync(cooldownMs - retryAfterSec * 1000 - 1);
        expect(calls).toHaveLength(1);

        // Cooldown ends -> dispatches offscreen retained priority a.ts immediately
        await vi.advanceTimersByTimeAsync(1);
        cooldownActive = false;
        scheduler.syncEligibleVisible();
      }

      await settleFakeTimersUntil(() => calls.length === 2);
      expect(calls[1]).toEqual({ path: 'a.ts', at: expectedResumeMs });
    };

    // Sibling 1s cooldown shorter than 5s Retry-After
    await runCooldownCase(5, 1_000);
    // Sibling 5s cooldown longer than 2s Retry-After
    await runCooldownCase(2, 5_000);
  });

  it('file scheduler: queued preparing retry waiting on a busy slot past deadline exhausts at drain instead of dispatching', async () => {
    const snapshot: Snapshot = {
      repo: repository,
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };

    // 1. Slot opens AT/AFTER preparingMaxWaitMs -> exhausts with lastError without calling startFetch
    {
      const fileA = makeFile('a.ts');
      const fileB = makeFile('b.ts');
      const calls: string[] = [];
      const exhausted: Array<{ path: string; code: string; retryAfter: number | null }> = [];
      let releaseB: (() => void) | null = null;

      const scheduler = new FileFetchScheduler(
        {
          canDispatch: () => true,
          isEligible: () => true,
          startFetch: async (_snap, file) => {
            calls.push(file.new_path!);
            if (file.new_path === 'a.ts') {
              return {
                status: 'preparing',
                error: new ApiError(503, 'preparing', 'cloning a', 4),
              };
            }
            await new Promise<void>((resolve) => {
              releaseB = resolve;
            });
            return { status: 'done' };
          },
          onPreparingExhausted: (_snap, file, error) => {
            exhausted.push({
              path: file.new_path!,
              code: error.code,
              retryAfter: error.retryAfterSeconds,
            });
          },
        },
        1,
        5_000,
      );
      scheduler.setComparisonContext({ snapshot, files: [fileA, fileB] });
      scheduler.enqueuePriority(snapshot, fileA);
      await settleFakeTimersUntil(() => calls.length === 1); // a.ts -> preparingWait(4s)

      scheduler.updateVisibility([{ key: fileKey(fileB), visible: true }]);
      await settleFakeTimersUntil(() => calls.length === 2 && releaseB !== null); // b.ts holds slot

      // At t=4s (1s before 5s deadline): a.ts timer fires -> moves to priorityQueue while b.ts holds slot
      await vi.advanceTimersByTimeAsync(4_000);
      expect(calls).toEqual(['a.ts', 'b.ts']);
      expect(exhausted).toEqual([]);

      // Advance past 5s deadline while b.ts still holds slot, then release b.ts
      await vi.advanceTimersByTimeAsync(1_500);
      releaseB!();
      await settleFakeTimersUntil(() => exhausted.length === 1);

      expect(calls).toEqual(['a.ts', 'b.ts']);
      expect(exhausted).toEqual([{ path: 'a.ts', code: 'preparing', retryAfter: 4 }]);
    }

    // 2. Slot opens BEFORE preparingMaxWaitMs -> queued retry dispatches normally
    {
      const fileA = makeFile('a.ts');
      const fileB = makeFile('b.ts');
      const calls: string[] = [];
      const exhausted: string[] = [];
      let aMode: 'preparing' | 'done' = 'preparing';
      let releaseB: (() => void) | null = null;

      const scheduler = new FileFetchScheduler(
        {
          canDispatch: () => true,
          isEligible: () => true,
          startFetch: async (_snap, file) => {
            calls.push(file.new_path!);
            if (file.new_path === 'a.ts' && aMode === 'preparing') {
              aMode = 'done';
              return {
                status: 'preparing',
                error: new ApiError(503, 'preparing', 'cloning a', 4),
              };
            }
            if (file.new_path === 'b.ts') {
              await new Promise<void>((resolve) => {
                releaseB = resolve;
              });
            }
            return { status: 'done' };
          },
          onPreparingExhausted: (_snap, file) => {
            exhausted.push(file.new_path!);
          },
        },
        1,
        5_000,
      );
      scheduler.setComparisonContext({ snapshot, files: [fileA, fileB] });
      scheduler.enqueuePriority(snapshot, fileA);
      await settleFakeTimersUntil(() => calls.length === 1);

      scheduler.updateVisibility([{ key: fileKey(fileB), visible: true }]);
      await settleFakeTimersUntil(() => calls.length === 2 && releaseB !== null);

      await vi.advanceTimersByTimeAsync(4_000);
      // Release slot at t=4.5s (< 5s deadline)
      await vi.advanceTimersByTimeAsync(500);
      releaseB!();
      await settleFakeTimersUntil(() => calls.length === 3);

      expect(calls).toEqual(['a.ts', 'b.ts', 'a.ts']);
      expect(exhausted).toEqual([]);
    }
  });

  it('file scheduler: enqueuePriority during in-flight visibility fetch promotes to priority without duplicate fetch and finishes offscreen after preparing', async () => {
    const snapshot: Snapshot = {
      repo: repository,
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };
    const fileA = makeFile('a.ts');
    const calls: string[] = [];
    const cancelled: string[] = [];
    let resolveInFlight: ((outcome: { status: 'preparing'; error: ApiError } | { status: 'done' }) => void) | null =
      null;

    const scheduler = new FileFetchScheduler(
      {
        canDispatch: () => true,
        isEligible: () => true,
        startFetch: async () => {
          calls.push('a.ts');
          if (calls.length === 1) {
            return await new Promise((resolve) => {
              resolveInFlight = resolve;
            });
          }
          return { status: 'done' };
        },
        onPreparingCancelled: (_snap, file) => {
          cancelled.push(file.new_path!);
        },
      },
      1,
      20_000,
    );

    scheduler.setComparisonContext({ snapshot, files: [fileA] });
    scheduler.updateVisibility([{ key: fileKey(fileA), visible: true }]);
    await settleFakeTimersUntil(() => resolveInFlight !== null);
    expect(calls).toEqual(['a.ts']);

    // User clicks file in FileTree while visibility request is still in-flight -> promotes without duplicate fetch
    scheduler.enqueuePriority(snapshot, fileA);
    expect(calls).toEqual(['a.ts']);

    // User scrolls away even before 503 preparing arrives, then in-flight request resolves with 503 preparing
    scheduler.updateVisibility([{ key: fileKey(fileA), visible: false }]);
    resolveInFlight!({
      status: 'preparing',
      error: new ApiError(503, 'preparing', 'cloning', 2),
    });

    await vi.advanceTimersByTimeAsync(2_000);
    await settleFakeTimersUntil(() => calls.length === 2);
    expect(calls).toEqual(['a.ts', 'a.ts']);
    expect(cancelled).toEqual([]);
  });

  it('App integration: selecting a file in FileTree during an in-flight visibility fetch preserves priority retry when scrolled offscreen', async () => {
    class LocalControlledObserver implements IntersectionObserver {
      static latest: LocalControlledObserver | null = null;
      private readonly cb: IntersectionObserverCallback;
      private readonly targets = new Map<string, Element>();

      constructor(cb: IntersectionObserverCallback) {
        this.cb = cb;
        LocalControlledObserver.latest = this;
      }
      observe(el: Element): void {
        const path = el.getAttribute('data-file-path');
        if (path) this.targets.set(path, el);
      }
      unobserve(el: Element): void {
        const path = el.getAttribute('data-file-path');
        if (path) this.targets.delete(path);
      }
      disconnect(): void {
        this.targets.clear();
      }
      takeRecords(): IntersectionObserverEntry[] {
        return [];
      }
      emit(entries: Array<{ path: string; isIntersecting: boolean }>): void {
        const records = entries
          .map(({ path, isIntersecting }) => {
            const target = this.targets.get(path);
            return target
              ? ({ target, isIntersecting } as IntersectionObserverEntry)
              : null;
          })
          .filter((item): item is IntersectionObserverEntry => item !== null);
        if (records.length > 0) {
          this.cb(records, this);
        }
      }
      readonly root = null;
      readonly rootMargin = '';
      readonly scrollMargin = '';
      readonly thresholds = [];
    }

    vi.stubGlobal('IntersectionObserver', LocalControlledObserver);

    const fileA = makeFile('src/file-a.ts');
    const review = makeReview(headSha);
    const comparison = makeComparison(review, [fileA]);
    window.history.replaceState(
      null,
      '',
      `/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
    );

    let fileACalls = 0;
    let resolveFirstFetch: ((res: Response) => void) | null = null;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) return jsonResponse(comparison);
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith('/review/api/file')) {
          fileACalls += 1;
          if (fileACalls === 1) {
            return await new Promise<Response>((resolve) => {
              resolveFirstFetch = resolve;
            });
          }
          return jsonResponse(makeFileContent(fileA));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(
      () =>
        LocalControlledObserver.latest !== null &&
        screen.queryByLabelText('Diff for src/file-a.ts') !== null,
    );

    // Visibility triggers automatic fetch
    await act(async () => {
      LocalControlledObserver.latest!.emit([{ path: 'src/file-a.ts', isIntersecting: true }]);
      await Promise.resolve();
    });
    await settleFakeTimersUntil(() => resolveFirstFetch !== null);
    expect(fileACalls).toBe(1);

    // Click file in FileTree while automatic visibility request is still in-flight (no duplicate fetch)
    await act(async () => {
      fireEvent.click(
        within(screen.getByLabelText('Changed files')).getByRole('button', {
          name: /src\/file-a\.ts/i,
        }),
      );
      await Promise.resolve();
    });
    expect(fileACalls).toBe(1);

    // First request resolves with 503 preparing(2), then user scrolls card offscreen
    await act(async () => {
      resolveFirstFetch!(preparingResponse(2));
      await Promise.resolve();
    });
    await act(async () => {
      LocalControlledObserver.latest!.emit([{ path: 'src/file-a.ts', isIntersecting: false }]);
      await Promise.resolve();
    });

    // Advance 2s -> priority retry still executes offscreen and renders diff
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    await settleFakeTimersUntil(() => fileACalls === 2);
    const cardA = screen.getByLabelText('Diff for src/file-a.ts');
    await settleFakeTimersUntil(
      () => within(cardA).queryByTestId('mock-pierre-diff') !== null,
    );
  });

  it('integrates compare/create/submit 503 preparing with unsettled-key retry and stale-GET-after-SSE Submit confirmation', async () => {
    const file = makeFile('src/combined.ts');
    const rev1 = makeReview(headSha);
    const comparison = makeComparison(rev1, [file]);
    const createdComment: ReviewVersion['review']['comments'][number] = {
      id: '1'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Combined integration note',
      anchor: {
        snapshot: comparison.snapshot,
        file,
        quote: null,
        url: rev1.review.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const rev2 = {
      ...makeReview(headSha, [createdComment]),
      revision: 2,
    };
    const rev3Stale = {
      ...makeReview(headSha, [createdComment]),
      revision: 3,
    };
    const rev4Sse = {
      ...makeReview(headSha, [createdComment]),
      revision: 4,
    };

    let currentReview: ReviewVersion = rev1;
    let compareCalls = 0;
    let viewedCalls = 0;
    const commentKeys: string[] = [];
    const submitPayloads: Array<{
      generation: string;
      expected_revision: number;
      selected: Array<{ id: string; content_version: number }>;
    }> = [];
    let submitCalls = 0;
    let resolveConflictGet: ((res: Response) => void) | null = null;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return jsonResponse(configBody);
        if (url.endsWith('/review/api/auth/session')) return jsonResponse(sessionBody);
        if (url.includes('/review/api/compare')) {
          compareCalls += 1;
          if (compareCalls === 1) {
            return preparingResponse(2);
          }
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          viewedCalls += 1;
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
            review: currentReview,
          });
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(makeFileContent(file, 'export const ok = true;\n'));
        }
        if (url.includes('/comments') && method === 'POST') {
          const key = new Headers(init?.headers).get('Idempotency-Key') ?? '';
          commentKeys.push(key);
          if (commentKeys.length === 1) {
            return preparingResponse(2);
          }
          currentReview = rev2;
          return jsonResponse(rev2);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return await new Promise<Response>((resolve) => {
            resolveConflictGet = resolve;
          });
        }
        if (url.includes('/submit') && method === 'POST') {
          submitCalls += 1;
          const body = JSON.parse(String(init?.body)) as {
            generation: string;
            expected_revision: number;
            selected: Array<{ id: string; content_version: number }>;
          };
          submitPayloads.push(body);
          if (submitCalls === 1) {
            return preparingResponse(2);
          }
          if (submitCalls === 2) {
            return jsonResponse({ error: 'review_conflict', message: 'Stale submit rev 2' }, 409);
          }
          currentReview = {
            ...rev4Sse,
            revision: 5,
            review: {
              ...rev4Sse.review,
              reviewers: {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: [{ id: createdComment.id, content_version: 1 }],
                },
              },
            },
          };
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);

    // 1. Compare hits 503 preparing -> shows cloning banner -> succeeds on retry
    await settleFakeTimersUntil(
      () =>
        screen.queryByText(
          "Cloning repository. Large repositories can take a few minutes; this page will update when it's ready.",
        ) !== null,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    await settleFakeTimersUntil(() => screen.queryByTestId('mock-pierre-diff') !== null);
    await settleFakeTimersUntil(() => MockEventSource.instances.length === 1);

    // 2. Create comment hits 503 preparing -> keeps draft + unsettled key -> manual retry reuses key
    fireEvent.click(screen.getByRole('button', { name: /Comment on file/i }));
    fireEvent.change(screen.getByPlaceholderText('Write feedback...'), {
      target: { value: 'Combined integration note' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await settleFakeTimersUntil(
      () => screen.queryByText('Repository is updating; try again in a moment') !== null,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await settleFakeTimersUntil(
      () => screen.queryByRole('button', { name: /Submit feedback \(1\)/i }) !== null,
    );
    expect(screen.getByText('Combined integration note')).toBeInTheDocument();
    expect(commentKeys).toHaveLength(2);
    expect(commentKeys[1]).toBe(commentKeys[0]);

    // 3. Submit hits 503 preparing -> surfaces retryable message without auto-replay
    fireEvent.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await settleFakeTimersUntil(
      () => screen.queryByText('Repository is updating; try again in a moment') !== null,
    );
    expect(submitCalls).toBe(1);

    // 4. Retry Submit -> 409 -> SSE advances to rev 4 -> stale conflict GET rev 3 resolves ->
    // UI offers confirmation against actual applied rev 4 (not hidden rev 3)
    fireEvent.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await settleFakeTimersUntil(() => resolveConflictGet !== null);

    const viewedBeforeSse = viewedCalls;
    currentReview = rev4Sse;
    await act(async () => {
      MockEventSource.instances[0].emit('invalidate', {
        reason: 'review',
        generation,
        review_revision: 4,
      });
      await Promise.resolve();
    });
    await settleFakeTimersUntil(() => viewedCalls === viewedBeforeSse + 1);

    await act(async () => {
      resolveConflictGet!(jsonResponse(rev3Stale));
      await Promise.resolve();
    });
    await settleFakeTimersUntil(
      () => screen.queryByText(/Submit conflict detected \(revision 2 → 4\)/i) !== null,
    );

    fireEvent.click(screen.getByRole('button', { name: /Confirm Submit feedback \(1\)/i }));
    await settleFakeTimersUntil(() => screen.queryByText(/Ready \(1 selected\)/i) !== null);
    expect(submitPayloads).toEqual([
      {
        generation,
        expected_revision: 2,
        selected: [{ id: createdComment.id, content_version: 1 }],
      },
      {
        generation,
        expected_revision: 2,
        selected: [{ id: createdComment.id, content_version: 1 }],
      },
      {
        generation,
        expected_revision: 4,
        selected: [{ id: createdComment.id, content_version: 1 }],
      },
    ]);
  });
});
