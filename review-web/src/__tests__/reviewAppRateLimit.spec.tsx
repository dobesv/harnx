// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import type { DiffLineAnnotation, SelectedLineRange } from '@pierre/diffs';

vi.mock('@pierre/diffs/react', () => ({
  WorkerPoolContextProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  FileDiff: ({
    options,
    lineAnnotations,
    renderAnnotation,
  }: {
    options?: { onLineSelectionEnd?: (range: SelectedLineRange | null) => void };
    lineAnnotations?: DiffLineAnnotation<unknown>[];
    renderAnnotation?: (annotation: DiffLineAnnotation<unknown>) => ReactNode;
  }) => (
    <div data-testid="mock-pierre-diff">
      <button
        type="button"
        onClick={() =>
          options?.onLineSelectionEnd?.({
            side: 'additions',
            endSide: 'additions',
            start: 1,
            end: 1,
          })
        }
      >
        Select line 1
      </button>
      <div data-testid="mock-inline-annotations">
        {(lineAnnotations ?? []).map((ann, idx) => (
          <div key={idx}>{renderAnnotation?.(ann)}</div>
        ))}
      </div>
    </div>
  ),
}));

import App from '../App.tsx';
import {
  MAX_TIMER_SLICE_MS,
  createCooldownSchedule,
  formatCooldownDuration,
  nextTimerSliceMs,
  parseRetryAfterSeconds,
  scheduleCooldownExpiry,
} from '../lib/rateLimit.ts';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  ReviewComment,
  ReviewDoc,
  ReviewVersion,
  ViewedVersion,
} from '../types.ts';

class MockEventSource {
  static instances: MockEventSource[] = [];
  url: string;
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  closed = false;
  private listeners = new Map<string, ((event: MessageEvent<string>) => void)[]>();

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
    queueMicrotask(() => {
      if (!this.closed) {
        this.onopen?.();
      }
    });
  }

  addEventListener(type: string, listener: (event: MessageEvent<string>) => void): void {
    const existing = this.listeners.get(type) ?? [];
    existing.push(listener);
    this.listeners.set(type, existing);
  }

  emit(type: string, data: unknown): void {
    const event = { data: JSON.stringify(data) } as MessageEvent<string>;
    for (const listener of this.listeners.get(type) ?? []) {
      listener(event);
    }
  }

  close(): void {
    this.closed = true;
  }
}

function jsonResponse(body: unknown, status = 200, headers?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

function rateLimitResponse(retryAfterSeconds = 5, headerValue = String(retryAfterSeconds)): Response {
  return jsonResponse(
    {
      error: 'github_rate_limited',
      message: 'GitHub rate limit reached; wait before explicitly retrying',
      retry_after_seconds: retryAfterSeconds,
    },
    429,
    { 'Retry-After': headerValue },
  );
}

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);
const generation = 'd'.repeat(32);

function makeComment(overrides: Partial<ReviewComment> & { id: string; body: string }): ReviewComment {
  const { id, body, ...rest } = overrides;
  return {
    id,
    version: 1,
    content_version: 1,
    author: { kind: 'github', github_user_id: 7, login: 'alice' },
    anchor: {
      snapshot: {
        repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        source: 'github',
        base_sha: baseSha,
        head_sha: headSha,
        merge_base_sha: mergeBaseSha,
        worktree: null,
      },
      file: {
        status: 'M',
        old_path: 'edit.txt',
        new_path: 'edit.txt',
        old_id: '1'.repeat(40),
        new_id: '2'.repeat(40),
        old_mode: '100644',
        new_mode: '100644',
        additions: 1,
        deletions: 1,
        binary: false,
        large: false,
      },
      quote: null,
      url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}#comment-${id}`,
    },
    body,
    completed: false,
    replies: [],
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
    ...rest,
  };
}

function makeReview(revision: number, comments: ReviewDoc['comments'] = []): ReviewVersion {
  return {
    revision,
    review: {
      repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      target: { kind: 'commit', repo_id: 42, head_sha: headSha },
      generation,
      url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
      comments,
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    },
  };
}

function makeComparison(review: ReviewVersion, extraFiles: FileEntry[] = []): ComparisonWithReview {
  return {
    snapshot: {
      repo: review.review.repository,
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    },
    target: review.review.target,
    files: [
      {
        status: 'M',
        old_path: 'edit.txt',
        new_path: 'edit.txt',
        old_id: '1'.repeat(40),
        new_id: '2'.repeat(40),
        old_mode: '100644',
        new_mode: '100644',
        additions: 1,
        deletions: 1,
        binary: false,
        large: false,
      },
      ...extraFiles,
    ],
    url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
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

function makeViewed(revision: number): ViewedVersion {
  return {
    revision,
    viewed: {
      generation,
      github_user_id: 7,
      files: {},
    },
  };
}

function makeFileContent(path = 'edit.txt'): FileContent {
  return {
    file: {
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
    },
    old_content: 'old\n',
    new_content: 'new\n',
    patch: '@@ -1 +1 @@\n-old\n+new\n',
    placeholder: null,
  };
}

const compareUrl = `/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}`;

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe('App HTTP 429 github_rate_limited cooldown and draft preservation', () => {
  const originalEventSource = globalThis.EventSource;
  const originalFetch = globalThis.fetch;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-12T10:00:00Z'));
    MockEventSource.instances = [];
    vi.stubGlobal('EventSource', MockEventSource);
    window.history.replaceState(null, '', compareUrl);
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
    globalThis.EventSource = originalEventSource;
    globalThis.fetch = originalFetch;
  });

  it('preserves unsaved create, edit, and reply drafts across mutation 429, blocks premature retries, and does not auto-replay after cooldown', async () => {
    const existing = makeComment({ id: 'c1', body: 'Saved comment body' });
    let currentReview = makeReview(1, [existing]);
    let patchAttempts = 0;
    let createAttempts = 0;
    let replyAttempts = 0;
    let rateLimited = true;

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        return jsonResponse({
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: 'csrf-1',
          expires_at: '2026-12-13T00:00:00Z',
        });
      }
      if (url.includes('/api/compare')) {
        return jsonResponse(makeComparison(currentReview));
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        return jsonResponse(makeFileContent());
      }
      if (url.includes('/replies') && method === 'POST') {
        replyAttempts += 1;
        if (rateLimited) {
          return rateLimitResponse(5);
        }
        const parsed = JSON.parse(String(init?.body)) as { body: string };
        currentReview = makeReview(currentReview.revision + 1, [
          {
            ...currentReview.review.comments[0],
            version: 2,
            replies: [
              {
                id: 'r1',
                author: { kind: 'github', github_user_id: 7, login: 'alice' },
                body: parsed.body,
                created_at: '2026-12-12T10:00:10Z',
              },
            ],
          },
        ]);
        return jsonResponse(currentReview);
      }
      if (url.includes('/comments/c1') && method === 'PATCH') {
        patchAttempts += 1;
        if (rateLimited) {
          return rateLimitResponse(5);
        }
        const parsed = JSON.parse(String(init?.body)) as { body: string };
        currentReview = makeReview(currentReview.revision + 1, [
          {
            ...currentReview.review.comments[0],
            content_version: 2,
            body: parsed.body,
          },
        ]);
        return jsonResponse(currentReview);
      }
      if (url.includes('/comments') && method === 'POST') {
        createAttempts += 1;
        if (rateLimited) {
          return rateLimitResponse(5);
        }
        const parsed = JSON.parse(String(init?.body)) as { body: string };
        currentReview = makeReview(currentReview.revision + 1, [
          ...currentReview.review.comments,
          makeComment({ id: 'c2', body: parsed.body }),
        ]);
        return jsonResponse(currentReview);
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${method} ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText('Saved comment body')).toBeInTheDocument();

    // Open and type unsaved create, edit, and reply drafts simultaneously
    fireEvent.click(screen.getByRole('button', { name: 'Comment on file' }));
    const createBox = screen.getByLabelText('File comment on edit.txt');
    fireEvent.change(createBox, { target: { value: 'Unsaved create draft' } });

    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    const editBox = screen.getByLabelText('Edit comment');
    fireEvent.change(editBox, { target: { value: 'Unsaved edit draft' } });

    fireEvent.click(screen.getByRole('button', { name: 'Reply' }));
    const replyBox = screen.getByLabelText('Write a reply');
    fireEvent.change(replyBox, { target: { value: 'Unsaved reply draft' } });

    // Submit edit -> hits 429 with Retry-After: 5
    fireEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    await flushMicrotasks();

    expect(patchAttempts).toBe(1);
    expect(screen.queryByRole('heading', { name: 'Access denied' })).not.toBeInTheDocument();
    expect(screen.getByLabelText('File comment on edit.txt')).toHaveValue('Unsaved create draft');
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Unsaved edit draft');
    expect(screen.getByLabelText('Write a reply')).toHaveValue('Unsaved reply draft');

    // During active cooldown: mutation buttons must be disabled and clicking cannot fire requests
    expect(screen.getByRole('button', { name: 'Save edit' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Save comment' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Add reply' })).toBeDisabled();

    const fetchCountDuringCooldown = fetchMock.mock.calls.length;
    fireEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    await flushMicrotasks();
    expect(fetchMock.mock.calls.length).toBe(fetchCountDuringCooldown);

    // Advance past 5s cooldown: NO automatic replay may occur!
    rateLimited = false;
    await act(async () => {
      vi.advanceTimersByTime(5_100);
    });
    await flushMicrotasks();

    expect(patchAttempts).toBe(1);
    expect(createAttempts).toBe(0);
    expect(replyAttempts).toBe(0);
    expect(screen.getByRole('button', { name: 'Save edit' })).toBeEnabled();

    // Explicit user retry succeeds for edit, create, and reply
    fireEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    await flushMicrotasks();
    expect(patchAttempts).toBe(2);
    expect(screen.getByText('Unsaved edit draft')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await flushMicrotasks();
    expect(createAttempts).toBe(1);
    expect(screen.getByText('Unsaved create draft')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Add reply' }));
    await flushMicrotasks();
    expect(replyAttempts).toBe(1);
    expect(screen.getByText('Unsaved reply draft')).toBeInTheDocument();
  });

  it('hides protected payloads, stops SSE hot loop, and preserves drafts across background SSE reread 429 until explicit post-cooldown retry', async () => {
    const existing = makeComment({ id: 'c1', body: 'Protected server comment' });
    const review1 = makeReview(1, [existing]);
    let rereadRateLimited = true;
    let compareRequests = 0;
    let reviewRequests = 0;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        return jsonResponse({
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: 'csrf-1',
          expires_at: '2026-12-13T00:00:00Z',
        });
      }
      if (url.includes('/api/compare')) {
        compareRequests += 1;
        return jsonResponse(makeComparison(review1));
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        return jsonResponse(makeFileContent());
      }
      if (url.includes('/api/reviews/')) {
        reviewRequests += 1;
        if (rereadRateLimited) {
          return rateLimitResponse(5);
        }
        return jsonResponse(review1);
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText('Protected server comment')).toBeInTheDocument();
    expect(MockEventSource.instances).toHaveLength(1);

    // Prepare unsaved create, edit, and reply drafts
    fireEvent.click(screen.getByRole('button', { name: 'Comment on file' }));
    fireEvent.change(screen.getByLabelText('File comment on edit.txt'), {
      target: { value: 'Draft create across reread 429' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    fireEvent.change(screen.getByLabelText('Edit comment'), {
      target: { value: 'Draft edit across reread 429' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Reply' }));
    fireEvent.change(screen.getByLabelText('Write a reply'), {
      target: { value: 'Draft reply across reread 429' },
    });

    // Simulate SSE fail-closed / invalidate triggering authoritative background reread -> 429
    const sse = MockEventSource.instances[0]!;
    await act(async () => {
      sse.emit('invalidate', { reason: 'review' });
    });
    await flushMicrotasks();

    expect(reviewRequests).toBe(1);
    // Protected payloads MUST be hidden/cleared and Access denied must NOT be shown
    expect(screen.queryByText('Protected server comment')).not.toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Access denied' })).not.toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'GitHub rate limit reached' })).toBeInTheDocument();

    // SSE must be closed and NOT reconnect in a hot loop
    expect(sse.closed).toBe(true);
    const sseCountAt429 = MockEventSource.instances.length;
    const fetchCountAt429 = fetchMock.mock.calls.length;
    const retryBtn = screen.getByRole('button', { name: 'Retry' });
    expect(retryBtn).toBeDisabled();

    // Advance 3s (still within 5s cooldown): zero network/SSE retries
    await act(async () => {
      vi.advanceTimersByTime(3_000);
    });
    await flushMicrotasks();
    expect(fetchMock.mock.calls.length).toBe(fetchCountAt429);
    expect(MockEventSource.instances.length).toBe(sseCountAt429);
    expect(screen.getByRole('button', { name: 'Retry' })).toBeDisabled();

    // Advance past 5s cooldown: button enables, STILL zero automatic network retries
    rereadRateLimited = false;
    await act(async () => {
      vi.advanceTimersByTime(2_100);
    });
    await flushMicrotasks();
    expect(fetchMock.mock.calls.length).toBe(fetchCountAt429);
    expect(MockEventSource.instances.length).toBe(sseCountAt429);
    expect(screen.getByRole('button', { name: 'Retry' })).toBeEnabled();

    // Explicit Retry recovers review & diff AND restores all 3 preserved drafts intact
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await flushMicrotasks();

    expect(compareRequests).toBe(2);
    expect(screen.getByRole('article', { name: 'Comment by @alice' })).toBeInTheDocument();
    expect(screen.getByLabelText('File comment on edit.txt')).toHaveValue('Draft create across reread 429');
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Draft edit across reread 429');
    expect(screen.getByLabelText('Write a reply')).toHaveValue('Draft reply across reread 429');
  });

  it('3. fetchSingleFile 429 aborts remaining file fetches, preserves drafts, enforces cooldown, and recovers on explicit Retry', async () => {
    let secondFileAborted = false;
    let firstFileRateLimited = true;
    let firstFileCalls = 0;

    const secondFile: FileEntry = {
      status: 'M',
      old_path: 'second.txt',
      new_path: 'second.txt',
      old_id: '3'.repeat(40),
      new_id: '4'.repeat(40),
      old_mode: '100644',
      new_mode: '100644',
      additions: 1,
      deletions: 1,
      binary: false,
      large: false,
    };
    const twoFileComparison = makeComparison(
      makeReview(1, [makeComment({ id: 'c1', body: 'Existing server comment' })]),
      [secondFile],
    );

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        return jsonResponse({
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: 'csrf-1',
          expires_at: '2026-12-13T00:00:00Z',
        });
      }
      if (url.includes('/api/compare')) {
        return jsonResponse(twoFileComparison);
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
        const reqPath = payload.file.new_path ?? payload.file.old_path;
        if (reqPath === 'edit.txt') {
          firstFileCalls += 1;
          if (firstFileRateLimited) {
            return rateLimitResponse(8);
          }
          return jsonResponse(makeFileContent('edit.txt'));
        }
        return await new Promise<Response>((resolve, reject) => {
          const signal = init?.signal;
          if (signal?.aborted) {
            secondFileAborted = true;
            reject(new DOMException('Aborted', 'AbortError'));
            return;
          }
          signal?.addEventListener('abort', () => {
            secondFileAborted = true;
            reject(new DOMException('Aborted', 'AbortError'));
          });
          setTimeout(() => {
            resolve(jsonResponse(makeFileContent('second.txt')));
          }, 500);
        });
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();

    // Wait for first file 429 to land and abort parallel second file worker
    expect(firstFileCalls).toBe(1);
    expect(secondFileAborted).toBe(true);
    expect(screen.queryByText('Loading file diff...')).not.toBeInTheDocument();
    expect(screen.getAllByText(/GitHub rate limit reached/).length).toBeGreaterThan(0);

    // Unsaved draft remains editable during file 429 cooldown
    fireEvent.click(screen.getAllByRole('button', { name: 'Comment on file' })[0]!);
    const draftBox = screen.getByLabelText('File comment on edit.txt');
    fireEvent.change(draftBox, { target: { value: 'Draft surviving file 429' } });

    const fileRetryButtons = screen.getAllByRole('button', { name: 'Retry' });
    expect(fileRetryButtons.length).toBeGreaterThan(0);
    for (const btn of fileRetryButtons) {
      expect(btn).toBeDisabled();
    }

    // Advance 7s (<8s cooldown): still disabled, zero extra file fetches
    await act(async () => {
      vi.advanceTimersByTime(7_000);
    });
    await flushMicrotasks();
    expect(firstFileCalls).toBe(1);
    for (const btn of screen.getAllByRole('button', { name: 'Retry' })) {
      expect(btn).toBeDisabled();
    }

    // Advance past 8s cooldown: Retry enabled, zero automatic file retry
    firstFileRateLimited = false;
    await act(async () => {
      vi.advanceTimersByTime(1_100);
    });
    await flushMicrotasks();
    expect(firstFileCalls).toBe(1);
    for (const btn of screen.getAllByRole('button', { name: 'Retry' })) {
      expect(btn).toBeEnabled();
    }

    // Explicit Retry fetches file and preserves unsaved draft
    fireEvent.click(screen.getAllByRole('button', { name: 'Retry' })[0]!);
    await flushMicrotasks();

    expect(firstFileCalls).toBe(2);
    expect(screen.getByLabelText('File comment on edit.txt')).toHaveValue('Draft surviving file 429');
  });

  it('4. 429 during session check / CSRF recovery preserves actor & drafts without false Access denied', async () => {
    let csrfRejectedOnce = true;
    let sessionRateLimited = true;
    let sessionRequests = 0;

    const currentReview = makeReview(1, [makeComment({ id: 'c1', body: 'Existing server comment' })]);

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        sessionRequests += 1;
        if (sessionRateLimited && sessionRequests >= 2) {
          return rateLimitResponse(6);
        }
        return jsonResponse({
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: 'csrf-1',
          expires_at: '2026-12-13T00:00:00Z',
        });
      }
      if (url.includes('/api/compare')) {
        return jsonResponse(makeComparison(currentReview));
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        return jsonResponse(makeFileContent());
      }
      if (url.includes('/comments') && method === 'POST') {
        if (csrfRejectedOnce) {
          csrfRejectedOnce = false;
          return jsonResponse({ error: 'csrf_rejected', message: 'Invalid CSRF token' }, 403);
        }
        return jsonResponse(currentReview);
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();

    // Prepare create draft & submit -> triggers CSRF recovery -> /api/auth/session returns 429
    fireEvent.click(screen.getByRole('button', { name: 'Comment on file' }));
    fireEvent.change(screen.getByLabelText('File comment on edit.txt'), {
      target: { value: 'Draft surviving CSRF->429 session check' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await flushMicrotasks();

    expect(sessionRequests).toBe(2);
    expect(screen.queryByRole('heading', { name: 'Access denied' })).not.toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Session verification unavailable' })).toBeInTheDocument();
    const retrySessionBtn = screen.getByRole('button', { name: 'Retry session check' });
    expect(retrySessionBtn).toBeDisabled();

    // Wait past 6s cooldown -> Retry session check enables, no auto network retry
    sessionRateLimited = false;
    await act(async () => {
      vi.advanceTimersByTime(6_100);
    });
    await flushMicrotasks();
    expect(sessionRequests).toBe(2);
    expect(screen.getByRole('button', { name: 'Retry session check' })).toBeEnabled();

    // Explicit Retry session check verifies same actor (@alice) and restores draft
    fireEvent.click(screen.getByRole('button', { name: 'Retry session check' }));
    await flushMicrotasks();

    expect(sessionRequests).toBe(3);
    expect(screen.getByLabelText('File comment on edit.txt')).toHaveValue('Draft surviving CSRF->429 session check');
  });

  it('5. 429 followed by genuine 403 repository_access_denied scrubs drafts and shows Access denied', async () => {
    let phase: 'ok' | 'rate_limit' | 'denied' = 'ok';
    const currentReview = makeReview(1, [makeComment({ id: 'c1', body: 'Protected comment' })]);

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        return jsonResponse({
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: 'csrf-1',
          expires_at: '2026-12-13T00:00:00Z',
        });
      }
      if (url.includes('/api/compare')) {
        if (phase === 'rate_limit') {
          return rateLimitResponse(3);
        }
        if (phase === 'denied') {
          return jsonResponse({ error: 'repository_access_denied', message: 'Repository access denied' }, 403);
        }
        return jsonResponse(makeComparison(currentReview));
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        return jsonResponse(makeFileContent());
      }
      if (url.includes('/comments') && method === 'POST') {
        return rateLimitResponse(3);
      }
      if (url.includes('/api/review')) {
        if (phase === 'denied') {
          return jsonResponse({ error: 'repository_access_denied', message: 'Repository access denied' }, 403);
        }
        return jsonResponse(currentReview);
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();

    // Create draft and hit 429 on mutation -> draft preserved
    fireEvent.click(screen.getByRole('button', { name: 'Comment on file' }));
    fireEvent.change(screen.getByLabelText('File comment on edit.txt'), {
      target: { value: 'Secret draft before genuine denial' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await flushMicrotasks();
    expect(screen.getByLabelText('File comment on edit.txt')).toHaveValue('Secret draft before genuine denial');

    // Wait past 3s cooldown, then dismiss cooldown banner so SSE reconnects and hits genuine 403 repository_access_denied
    await act(async () => {
      vi.advanceTimersByTime(3_100);
    });
    await flushMicrotasks();

    phase = 'denied';
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    await flushMicrotasks();

    const latestSse = MockEventSource.instances[MockEventSource.instances.length - 1]!;
    await act(async () => {
      latestSse.emit('invalidate', { reason: 'review' });
    });
    await flushMicrotasks();

    expect(screen.getByRole('heading', { name: 'Access denied' })).toBeInTheDocument();
    expect(screen.queryByLabelText('File comment on edit.txt')).not.toBeInTheDocument();
    expect(screen.queryByText('Secret draft before genuine denial')).not.toBeInTheDocument();
  });

  it('6. 429 followed by 401 and account switch to actor B scrubs actor A drafts and clears rate limit state', async () => {
    let authUser = {
      actor: { github_user_id: 7, login: 'alice' },
      csrf_token: 'csrf-1',
      expires_at: '2026-12-13T00:00:00Z',
    };
    let nextMutationStatus: 'rate_limit' | 'unauthorized' = 'rate_limit';
    const currentReview = makeReview(1, [makeComment({ id: 'c1', body: 'Server comment' })]);

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        return jsonResponse(authUser);
      }
      if (url.includes('/api/compare')) {
        return jsonResponse(makeComparison(currentReview));
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        return jsonResponse(makeFileContent());
      }
      if (url.includes('/comments') && method === 'POST') {
        if (nextMutationStatus === 'rate_limit') {
          return rateLimitResponse(4);
        }
        return jsonResponse({ error: 'unauthorized', message: 'Sign in required' }, 401);
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();

    // Alice writes draft and hits 429
    fireEvent.click(screen.getByRole('button', { name: 'Comment on file' }));
    fireEvent.change(screen.getByLabelText('File comment on edit.txt'), {
      target: { value: 'Alice private draft' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await flushMicrotasks();

    // Wait out 4s cooldown, then submit again -> 401 Unauthorized -> Bob logs in
    await act(async () => {
      vi.advanceTimersByTime(4_100);
    });
    await flushMicrotasks();

    nextMutationStatus = 'unauthorized';
    fireEvent.click(screen.getByRole('button', { name: 'Save comment' }));
    await flushMicrotasks();

    expect(screen.getByRole('heading', { name: 'GitHub sign-in required' })).toBeInTheDocument();

    // Account switches to actor B (@bob)
    authUser = {
      actor: { github_user_id: 2002, login: 'bob' },
      csrf_token: 'csrf-2',
      expires_at: '2026-12-13T00:00:00Z',
    };
    fireEvent.click(screen.getByRole('button', { name: 'Resume session' }));
    await flushMicrotasks();

    expect(screen.getByText('@bob')).toBeInTheDocument();
    expect(screen.queryByLabelText('File comment on edit.txt')).not.toBeInTheDocument();
    expect(screen.queryByText('Alice private draft')).not.toBeInTheDocument();
    expect(screen.queryByText(/GitHub rate limit reached/)).not.toBeInTheDocument();
  });

  it('7. discards a delayed reconnect session for actor B after throttle cleanup and never submits actor A reply drafts with B credentials', async () => {
    const sessionA = {
      actor: { github_user_id: 7, login: 'alice' },
      csrf_token: 'csrf-alice',
      expires_at: '2026-12-13T00:00:00Z',
    };
    const sessionB = {
      actor: { github_user_id: 8, login: 'bob' },
      csrf_token: 'csrf-bob',
      expires_at: '2026-12-13T00:00:00Z',
    };
    // Models the shared browser cookie: whichever account signed in last owns it.
    let serverSession = sessionA;
    let deferNextSession = false;
    let releaseSession: (() => void) | null = null;
    let releaseEdit: (() => void) | null = null;
    const currentReview = makeReview(1, [makeComment({ id: 'c1', body: 'Server comment' })]);
    const replyRequests: { token: string; body: string }[] = [];
    const writtenReplies: { actorId: number; body: string }[] = [];

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = (init?.method ?? 'GET').toUpperCase();
      const token = new Headers(init?.headers).get('X-CSRF-Token') ?? '';

      if (url.endsWith('/api/config')) {
        return jsonResponse({
          public_base: 'http://localhost:3000/review/',
          api_base: 'http://localhost:3000/review/api/',
          auth_required: true,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        if (deferNextSession) {
          deferNextSession = false;
          const answered = serverSession;
          await new Promise<void>((resolve) => {
            releaseSession = resolve;
          });
          return jsonResponse(answered);
        }
        return jsonResponse(serverSession);
      }
      if (url.includes('/api/compare')) {
        return jsonResponse(makeComparison(currentReview));
      }
      if (url.includes('/viewed')) {
        return jsonResponse(makeViewed(1));
      }
      if (url.includes('/api/file')) {
        return jsonResponse(makeFileContent());
      }
      if (url.includes('/comments/c1') && method === 'PATCH') {
        // Dispatched under A before the switch; the 429 reaches the tab late.
        await new Promise<void>((resolve) => {
          releaseEdit = resolve;
        });
        return rateLimitResponse(5);
      }
      if (url.includes('/replies') && method === 'POST') {
        const parsed = JSON.parse(String(init?.body)) as { body: string };
        replyRequests.push({ token, body: parsed.body });
        if (token !== serverSession.csrf_token) {
          return jsonResponse({ error: 'csrf_rejected', message: 'CSRF token mismatch' }, 403);
        }
        writtenReplies.push({ actorId: serverSession.actor.github_user_id, body: parsed.body });
        return jsonResponse(currentReview);
      }
      return jsonResponse({ error: 'not_found', message: `Unhandled ${method} ${url}` }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);

    render(<App />);
    await flushMicrotasks();
    expect(screen.getByText('Server comment')).toBeInTheDocument();
    expect(MockEventSource.instances).toHaveLength(1);

    // Alice leaves an unsaved reply and starts an edit save that will be throttled.
    fireEvent.click(screen.getByRole('button', { name: 'Reply' }));
    fireEvent.change(screen.getByLabelText('Write a reply'), {
      target: { value: 'Alice private reply' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    fireEvent.change(screen.getByLabelText('Edit comment'), {
      target: { value: 'Alice private edit' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    await flushMicrotasks();
    expect(releaseEdit).not.toBeNull();

    // Another tab signs in as Bob; the shared cookie now belongs to Bob and Alice's SSE drops.
    serverSession = sessionB;
    deferNextSession = true;
    await act(async () => {
      MockEventSource.instances[0]!.onerror?.();
    });
    await act(async () => {
      vi.advanceTimersByTime(1_000);
    });
    await flushMicrotasks();
    expect(releaseSession).not.toBeNull();

    // Alice's in-flight edit gets its 429 first: mutation cooldown closes the SSE effect.
    await act(async () => {
      releaseEdit?.();
    });
    await flushMicrotasks();
    expect(screen.getByLabelText('Write a reply')).toHaveValue('Alice private reply');

    // Bob's delayed session response finishes after the effect cleanup.
    await act(async () => {
      releaseSession?.();
    });
    await flushMicrotasks();

    // Cooldown elapses without any automatic replay.
    await act(async () => {
      vi.advanceTimersByTime(5_100);
    });
    await flushMicrotasks();
    expect(replyRequests).toHaveLength(0);

    // A deliberate reply click must never post Alice's text with Bob's credentials.
    expect(screen.getByLabelText('Write a reply')).toHaveValue('Alice private reply');
    expect(screen.getByRole('button', { name: 'Add reply' })).toBeEnabled();
    fireEvent.click(screen.getByRole('button', { name: 'Add reply' }));
    await flushMicrotasks();
    await flushMicrotasks();

    expect(writtenReplies).toEqual([]);
    expect(replyRequests.filter((request) => request.token === sessionB.csrf_token)).toEqual([]);
    // The write stays bound to Alice's accepted session, so the server rejects it as a CSRF mismatch.
    expect(replyRequests).toEqual([{ token: sessionA.csrf_token, body: 'Alice private reply' }]);
    // Same-origin CSRF recovery then discovers the account switch and scrubs Alice's drafts.
    expect(screen.queryByDisplayValue('Alice private reply')).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Alice private edit')).not.toBeInTheDocument();
    expect(screen.getAllByText('@bob').length).toBeGreaterThan(0);
  });
});

describe('rateLimit helpers', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-04-20T00:00:00Z'));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('parses Retry-After and body retry_after_seconds with 1s floor and 60s fallback', () => {
    expect(parseRetryAfterSeconds('0', 0)).toBe(1);
    expect(parseRetryAfterSeconds('42', undefined)).toBe(42);
    expect(parseRetryAfterSeconds('12', 99)).toBe(99);
    expect(parseRetryAfterSeconds('Wed, 21 Oct 2015 07:28:00 GMT', undefined)).toBe(60);
    expect(parseRetryAfterSeconds(null, null)).toBe(60);
    expect(parseRetryAfterSeconds('18446744073709551615', undefined)).toBeGreaterThan(1_000_000);
  });

  it('bounds chained setTimeout slices across > 2_147_483_647 ms without 32-bit overflow firing early', () => {
    const thirtyDaysSeconds = 2_592_000; // 2_592_000_000 ms > MAX_TIMER_SLICE_MS (2_147_483_647 ms)
    const schedule = createCooldownSchedule(thirtyDaysSeconds, Date.now());
    expect(nextTimerSliceMs(thirtyDaysSeconds * 1000)).toBe(MAX_TIMER_SLICE_MS);

    const onExpire = vi.fn();
    const cancel = scheduleCooldownExpiry(schedule.untilMs, onExpire);

    // Advance first max 32-bit slice: must NOT fire early
    vi.advanceTimersByTime(MAX_TIMER_SLICE_MS);
    expect(onExpire).not.toHaveBeenCalled();

    // Advance remaining 444,516,352 ms: still 1ms left
    vi.advanceTimersByTime(thirtyDaysSeconds * 1000 - MAX_TIMER_SLICE_MS - 1);
    expect(onExpire).not.toHaveBeenCalled();

    // Final 1ms triggers expiry
    vi.advanceTimersByTime(1);
    expect(onExpire).toHaveBeenCalledTimes(1);
    cancel();
  });

  it('treats u64::MAX / oversized cooldowns as non-expiring finite-slice waits without overflow', () => {
    const u64Schedule = createCooldownSchedule(Number('18446744073709551615'), Date.now());
    expect(u64Schedule.untilMs).toBe(Number.POSITIVE_INFINITY);

    const onExpire = vi.fn();
    const cancel = scheduleCooldownExpiry(u64Schedule.untilMs, onExpire);

    vi.advanceTimersByTime(MAX_TIMER_SLICE_MS);
    expect(onExpire).not.toHaveBeenCalled();
    expect(formatCooldownDuration(2_592_000)).toBe('30d');
    cancel();
  });
});
