// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  ReviewDoc,
  ReviewVersion,
  ViewedVersion,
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
    const event = { data: JSON.stringify(data) } as MessageEvent<string>;
    for (const listener of this.listeners.get(type) ?? []) {
      listener(event);
    }
  }

  close(): void {
    // no-op
  }
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);
const generation = 'd'.repeat(32);

function makeFile(): FileEntry {
  return {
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
  };
}

function makeReview(revision: number, comments: ReviewDoc['comments'] = []): ReviewVersion {
  return {
    revision,
    review: {
      repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      target: { kind: 'commit', repo_id: 42, head_sha: headSha },
      generation,
      url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}&base_label=main&head_label=feature%2Fname`,
      comments,
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    },
  };
}

function makeComparison(review: ReviewVersion | null = makeReview(1)): ComparisonWithReview {
  const file = makeFile();
  return {
    snapshot: {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    },
    target: { kind: 'commit', repo_id: 42, head_sha: headSha },
    files: [file],
    url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}&base_label=main&head_label=feature%2Fname`,
    branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: true },
    pr: { pull_request: null, open_url: null, unavailable: false },
    review,
  };
}

function makeExistingComment(id = '8'.repeat(32)): ReviewDoc['comments'][number] {
  const comp = makeComparison(null);
  return {
    id,
    author: { kind: 'github', github_user_id: 7, login: 'alice' },
    content_version: 1,
    version: 1,
    body: 'Existing private note',
    anchor: {
      snapshot: comp.snapshot,
      file: comp.files[0],
      quote: null,
      url: comp.url,
    },
    replies: [],
    completed: false,
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
  };
}

describe('App CSRF rejection recovery and draft privacy', () => {
  beforeEach(() => {
    MockEventSource.instances = [];
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource);
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/review/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(
      {},
      '',
      `/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}&base_label=main&head_label=feature%2Fname`,
    );
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('recovers same-actor CSRF rotation without autosubmit, hides drafts during verification, and retries with new token', async () => {
    const existing = makeExistingComment();
    let activeCsrf = 'csrf-old-123';
    let currentReview = makeReview(1, [existing]);
    let commentPosts = 0;
    const postTokens: string[] = [];
    let pendingSessionCheck: ReturnType<typeof deferred<Response>> | null = null;
    let deferNextSessionCheck = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (deferNextSessionCheck) {
            deferNextSessionCheck = false;
            pendingSessionCheck = deferred<Response>();
            return pendingSessionCheck.promise;
          }
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(currentReview);
        }
        if (url.includes('/comments') && method === 'POST') {
          commentPosts += 1;
          const token = headers.get('X-CSRF-Token') ?? '';
          postTokens.push(token);
          if (token !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
          const created = {
            ...existing,
            id: '9'.repeat(32),
            body: 'Unsaved new comment',
          };
          currentReview = makeReview(2, [existing, created]);
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Existing private note')).toBeInTheDocument();

    // Open an edit draft AND a new file comment draft before Tab 2 rotates CSRF
    await user.click(screen.getByRole('button', { name: /^Edit$/i }));
    const editBox = screen.getByLabelText(/Edit comment/i);
    await user.clear(editBox);
    await user.type(editBox, 'Unsaved edit draft');

    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    const newBox = screen.getByLabelText(/File comment on edit\.txt/i);
    await user.type(newBox, 'Unsaved new comment');

    // Simulate another tab logging in as the same actor and rotating CSRF token
    activeCsrf = 'csrf-new-456';
    deferNextSessionCheck = true;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    // While session verification is pending, protected data and prior drafts must NOT be exposed
    await waitFor(() => {
      expect(pendingSessionCheck).not.toBeNull();
    });
    expect(screen.queryByText('Existing private note')).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Unsaved new comment')).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Unsaved edit draft')).not.toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /Access denied/i })).not.toBeInTheDocument();

    // Complete session verification for the SAME actor (alice, 7) with new CSRF token
    await act(async () => {
      pendingSessionCheck!.resolve(
        jsonResponse({
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: activeCsrf,
          expires_at: '2026-12-18T00:00:00Z',
        }),
      );
    });

    // Both unsaved drafts return, explicit retry banner is shown, and NO silent autosubmit happened
    await waitFor(() => {
      expect(screen.getByDisplayValue('Unsaved new comment')).toBeInTheDocument();
      expect(screen.getByDisplayValue('Unsaved edit draft')).toBeInTheDocument();
    });
    expect(commentPosts).toBe(1);
    expect(screen.getByText(/csrf_refreshed/i)).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /Access denied/i })).not.toBeInTheDocument();

    // Explicit retry sends the new CSRF token and succeeds
    await user.click(screen.getByRole('button', { name: /Save comment/i }));
    await waitFor(() => {
      expect(screen.getByText('Unsaved new comment')).toBeInTheDocument();
    });
    expect(postTokens).toEqual(['csrf-old-123', 'csrf-new-456']);
    expect(screen.getByDisplayValue('Unsaved edit draft')).toBeInTheDocument();
  });

  it('scrubs prior actor drafts when CSRF refresh discovers an actor switch', async () => {
    let activeActor = { github_user_id: 7, login: 'alice' };
    let activeCsrf = 'csrf-alice-123';
    let pendingSessionCheck: ReturnType<typeof deferred<Response>> | null = null;
    let deferNextSessionCheck = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (deferNextSessionCheck) {
            deferNextSessionCheck = false;
            pendingSessionCheck = deferred<Response>();
            return pendingSessionCheck.promise;
          }
          return jsonResponse({
            actor: activeActor,
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(makeReview(1)));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: activeActor.github_user_id, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(makeReview(1));
        }
        if (url.includes('/comments') && method === 'POST') {
          if ((headers.get('X-CSRF-Token') ?? '') !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Alice private draft');

    // Another tab logs in as Bob
    activeActor = { github_user_id: 99, login: 'bob' };
    activeCsrf = 'csrf-bob-999';
    deferNextSessionCheck = true;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));
    await waitFor(() => expect(pendingSessionCheck).not.toBeNull());

    expect(screen.queryByDisplayValue('Alice private draft')).not.toBeInTheDocument();

    await act(async () => {
      pendingSessionCheck!.resolve(
        jsonResponse({
          actor: activeActor,
          csrf_token: activeCsrf,
          expires_at: '2026-12-18T00:00:00Z',
        }),
      );
    });

    await waitFor(() => {
      expect(screen.getByText(/session_changed/i)).toBeInTheDocument();
      expect(screen.getByText('@bob')).toBeInTheDocument();
    });
    expect(screen.queryByDisplayValue('Alice private draft')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();
  });

  it('treats 503 during CSRF session refresh as retryable failure, not Access denied, and recovers drafts on retry', async () => {
    let activeCsrf = 'csrf-old-123';
    let sessionStatus: 200 | 503 = 200;
    let currentReview = makeReview(1);
    const postTokens: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (sessionStatus === 503) {
            return jsonResponse(
              { error: 'service_unavailable', message: 'NATS session store unavailable' },
              503,
            );
          }
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(currentReview);
        }
        if (url.includes('/comments') && method === 'POST') {
          const token = headers.get('X-CSRF-Token') ?? '';
          postTokens.push(token);
          if (token !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
          currentReview = makeReview(2, [
            { ...makeExistingComment(), id: '9'.repeat(32), body: 'Draft during 503' },
          ]);
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Draft during 503');

    activeCsrf = 'csrf-recovered-789';
    sessionStatus = 503;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(
        screen.getByRole('heading', { name: /Session verification unavailable/i }),
      ).toBeInTheDocument();
    });
    expect(screen.getByText(/service_unavailable/i)).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /Access denied/i })).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Draft during 503')).not.toBeInTheDocument();

    // Recover session store and retry check
    sessionStatus = 200;
    await user.click(screen.getByRole('button', { name: /Retry session check/i }));

    await waitFor(() => {
      expect(screen.getByDisplayValue('Draft during 503')).toBeInTheDocument();
    });

    await user.click(screen.getByRole('button', { name: /Save comment/i }));
    await waitFor(() => {
      expect(screen.getByText('Draft during 503')).toBeInTheDocument();
    });
    expect(postTokens).toEqual(['csrf-old-123', 'csrf-recovered-789']);
  });

  it('still scrubs drafts and renders Access denied when session refresh hits genuine 403 denial', async () => {
    let activeCsrf = 'csrf-old-123';
    let sessionForbidden = false;
    let sessionCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          sessionCalls += 1;
          if (sessionForbidden) {
            return jsonResponse(
              { error: 'repository_access_denied', message: 'Repository access denied' },
              403,
            );
          }
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(makeReview(1)));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(makeReview(1));
        }
        if (url.includes('/comments') && method === 'POST') {
          if ((headers.get('X-CSRF-Token') ?? '') !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Secret before denial');

    activeCsrf = 'csrf-rotated';
    sessionForbidden = true;
    const callsBefore = sessionCalls;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Access denied/i })).toBeInTheDocument();
    });
    expect(sessionCalls).toBe(callsBefore + 1);
    expect(screen.queryByDisplayValue('Secret before denial')).not.toBeInTheDocument();
  });

  it('scrubs drafts immediately on direct 403 repository_access_denied without refreshing session', async () => {
    let sessionCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          sessionCalls += 1;
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(makeReview(1)));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.includes('/comments') && method === 'POST') {
          return jsonResponse(
            { error: 'repository_access_denied', message: 'Contents permission denied' },
            403,
          );
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Direct denial draft');
    const callsBefore = sessionCalls;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Access denied/i })).toBeInTheDocument();
    });
    expect(sessionCalls).toBe(callsBefore);
    expect(screen.queryByDisplayValue('Direct denial draft')).not.toBeInTheDocument();
  });

  it.each([
    { mode: 'hosted', authRequired: true },
    { mode: 'local', authRequired: false },
  ])(
    'keeps drafts when GitHub rejects the $mode backend credential and scrubs them on confirmed denial',
    async ({ authRequired }) => {
      let failure: { status: number; error: string; message: string } | null = null;
      const saveAttempts: string[] = [];

      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          const method = (init?.method ?? 'GET').toUpperCase();

          if (url.endsWith('/review/api/config')) {
            return jsonResponse({
              public_base: 'http://localhost/review/',
              api_base: 'http://localhost/review/api/',
              auth_required: authRequired,
            });
          }
          // The browser session stays valid throughout: only the backend credential fails.
          if (url.endsWith('/review/api/auth/session')) {
            return jsonResponse({
              actor: { github_user_id: 7, login: 'alice' },
              csrf_token: 'csrf-123',
              expires_at: '2026-12-18T00:00:00Z',
            });
          }
          if (url.includes('/review/api/compare')) {
            return jsonResponse(makeComparison(makeReview(1)));
          }
          if (url.endsWith('/review/api/file') && method === 'POST') {
            return jsonResponse({
              file: makeFile(),
              old_content: 'line 1\n',
              new_content: 'line 2\n',
              patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
              placeholder: null,
            } satisfies FileContent);
          }
          if (url.includes('/viewed') && method === 'GET') {
            return jsonResponse({
              revision: 1,
              viewed: { generation, github_user_id: 7, files: {} },
            } satisfies ViewedVersion);
          }
          if (url.includes('/comments') && method === 'POST' && failure) {
            saveAttempts.push((JSON.parse(String(init?.body)) as { body: string }).body);
            const { status, error, message } = failure;
            return jsonResponse({ error, message }, status);
          }
          return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
        }),
      );

      const user = userEvent.setup();
      render(<App />);

      await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
      await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Unsaved work');

      failure = {
        status: 401,
        error: 'authentication_required',
        message: 'GitHub authorization expired or revoked',
      };
      await user.click(screen.getByRole('button', { name: /Save comment/i }));

      if (authRequired) {
        expect(
          await screen.findByRole('heading', { name: /GitHub sign-in required/i }),
        ).toBeInTheDocument();
        // Signing in opens a new tab, so this page and its drafts stay alive.
        for (const link of screen.getAllByRole('link', { name: /Sign in with GitHub/i })) {
          expect(link).toHaveAttribute('target', '_blank');
        }
      } else {
        expect(
          await screen.findByRole('heading', { name: /GitHub token check failed/i }),
        ).toBeInTheDocument();
        expect(screen.getByText(/GitHub authorization expired or revoked/)).toBeInTheDocument();
        expect(screen.queryByText(/Sign in again/i)).not.toBeInTheDocument();
      }
      expect(screen.queryByRole('heading', { name: /Access denied/i })).not.toBeInTheDocument();
      expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();

      await user.click(
        screen.getByRole('button', { name: authRequired ? /Resume session/i : /^Retry$/ }),
      );
      expect(await screen.findByLabelText(/File comment on edit\.txt/i)).toHaveValue(
        'Unsaved work',
      );

      failure = {
        status: 403,
        error: 'repository_access_denied',
        message: 'repository Contents read access required',
      };
      await user.click(screen.getByRole('button', { name: /Save comment/i }));
      expect(await screen.findByRole('heading', { name: /Access denied/i })).toBeInTheDocument();
      expect(saveAttempts).toEqual(['Unsaved work', 'Unsaved work']);

      // Access is restored later: the scrubbed draft must not come back.
      await user.click(screen.getByRole('button', { name: /^Retry$/ }));
      expect(
        await screen.findByRole('button', { name: /Comment on file/i }),
      ).toBeInTheDocument();
      expect(screen.queryByDisplayValue('Unsaved work')).not.toBeInTheDocument();
    },
  );

  it('fences concurrent 403 csrf_rejected file loads to a single session refresh and reloads with new CSRF token', async () => {
    let activeCsrf = 'csrf-old-123';
    let sessionChecks = 0;
    const fileTokens: string[] = [];

    const secondFile: FileEntry = {
      ...makeFile(),
      old_path: 'other.txt',
      new_path: 'other.txt',
      old_id: '3'.repeat(40),
      new_id: '4'.repeat(40),
    };
    const twoFileComparison: ComparisonWithReview = {
      ...makeComparison(makeReview(1)),
      files: [makeFile(), secondFile],
    };

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          sessionChecks += 1;
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          // Rotate CSRF right as compare returns so parallel /api/file calls hit csrf_rejected
          activeCsrf = 'csrf-rotated-999';
          return jsonResponse(twoFileComparison);
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          const token = headers.get('X-CSRF-Token') ?? '';
          fileTokens.push(token);
          if (token !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
          const parsed = JSON.parse(String(init?.body)) as { file: FileEntry };
          return jsonResponse({
            file: parsed.file,
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          } satisfies ViewedVersion);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);

    await waitFor(() => {
      expect(fileTokens.filter((t) => t === 'csrf-rotated-999').length).toBe(2);
    });
    expect(sessionChecks).toBe(2);
    expect(screen.getByText(/csrf_refreshed/i)).toBeInTheDocument();
  });

  it('handles repeated 503 during Retry session check and scrubs drafts if a different actor later succeeds', async () => {
    let activeActor = { github_user_id: 7, login: 'alice' };
    let activeCsrf = 'csrf-old-123';
    let sessionStatus: 200 | 503 = 200;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (sessionStatus === 503) {
            return jsonResponse(
              { error: 'service_unavailable', message: 'Still starting NATS' },
              503,
            );
          }
          return jsonResponse({
            actor: activeActor,
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(makeReview(1)));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: activeActor.github_user_id, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.includes('/comments') && method === 'POST') {
          if ((headers.get('X-CSRF-Token') ?? '') !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Alice draft during 503s');

    activeCsrf = 'csrf-rotated';
    sessionStatus = 503;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(
        screen.getByRole('heading', { name: /Session verification unavailable/i }),
      ).toBeInTheDocument();
    });

    // Retry once while still 503 -> stays on retryable error screen, NOT Access denied
    await user.click(screen.getByRole('button', { name: /Retry session check/i }));
    expect(
      await screen.findByRole('heading', { name: /Session verification unavailable/i }),
    ).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /Access denied/i })).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Alice draft during 503s')).not.toBeInTheDocument();

    // Now session store recovers, but logged-in actor is Bob -> Alice's draft must be scrubbed
    sessionStatus = 200;
    activeActor = { github_user_id: 99, login: 'bob' };
    activeCsrf = 'csrf-bob-2';
    await user.click(screen.getByRole('button', { name: /Retry session check/i }));

    await waitFor(() => {
      expect(screen.getByText('@bob')).toBeInTheDocument();
      expect(screen.getByText(/session_changed/i)).toBeInTheDocument();
    });
    expect(screen.queryByDisplayValue('Alice draft during 503s')).not.toBeInTheDocument();
  });

  it('preserves same-actor drafts across 401 after csrf_rejected and scrubs if a different actor resumes', async () => {
    let activeActor = { github_user_id: 7, login: 'alice' };
    let activeCsrf = 'csrf-old-123';
    let loggedOut = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const headers = new Headers(init?.headers);

        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (loggedOut) {
            return jsonResponse(
              { error: 'authentication_required', message: 'Signed out' },
              401,
            );
          }
          return jsonResponse({
            actor: activeActor,
            csrf_token: activeCsrf,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(makeReview(1)));
        }
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse({
            file: makeFile(),
            old_content: 'line 1\n',
            new_content: 'line 2\n',
            patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: activeActor.github_user_id, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(makeReview(1));
        }
        if (url.includes('/comments') && method === 'POST') {
          if ((headers.get('X-CSRF-Token') ?? '') !== activeCsrf) {
            return jsonResponse(
              { error: 'csrf_rejected', message: 'CSRF token mismatch' },
              403,
            );
          }
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Alice draft across 401');

    activeCsrf = 'csrf-rotated';
    loggedOut = true;

    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /GitHub sign-in required/i })).toBeInTheDocument();
    });
    expect(screen.queryByDisplayValue('Alice draft across 401')).not.toBeInTheDocument();

    // Sign back in as Bob -> Alice's draft must be scrubbed
    loggedOut = false;
    activeActor = { github_user_id: 99, login: 'bob' };
    activeCsrf = 'csrf-bob-2';
    await user.click(screen.getByRole('button', { name: /Resume session/i }));

    await waitFor(() => {
      expect(screen.getByText('@bob')).toBeInTheDocument();
    });
    expect(screen.queryByDisplayValue('Alice draft across 401')).not.toBeInTheDocument();
  });

  describe('sign-out after another tab replaces the session', () => {
    const alice = { github_user_id: 7, login: 'alice' };

    function stubSignOutServer() {
      const server = {
        session: { actor: alice, csrf_token: 'csrf-old' } as {
          actor: typeof alice;
          csrf_token: string;
        } | null,
        sessionStatus: 200,
        rejectEveryLogout: false,
        logoutTokens: [] as (string | null)[],
      };
      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          const method = (init?.method ?? 'GET').toUpperCase();
          if (url.endsWith('/review/api/config')) {
            return jsonResponse({
              public_base: 'http://localhost/review/',
              api_base: 'http://localhost/review/api/',
              auth_required: true,
            });
          }
          if (url.endsWith('/review/api/auth/session')) {
            if (server.sessionStatus !== 200) {
              return jsonResponse(
                { error: 'unavailable', message: 'Session store unavailable' },
                server.sessionStatus,
              );
            }
            return server.session
              ? jsonResponse({ ...server.session, expires_at: '2026-12-18T00:00:00Z' })
              : jsonResponse({ error: 'authentication_required', message: 'Sign in' }, 401);
          }
          if (url.endsWith('/review/auth/logout') && method === 'POST') {
            const token = new Headers(init?.headers).get('X-CSRF-Token');
            server.logoutTokens.push(token);
            if (server.rejectEveryLogout || token !== server.session?.csrf_token) {
              return jsonResponse(
                { error: 'csrf_rejected', message: 'CSRF token mismatch' },
                403,
              );
            }
            server.session = null;
            return new Response(null, { status: 204 });
          }
          return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
        }),
      );
      return server;
    }

    async function renderSignedIn() {
      window.history.replaceState({}, '', '/review/');
      const user = userEvent.setup();
      render(<App />);
      await screen.findByText('@alice');
      return user;
    }

    const signedOutHeading = () =>
      screen.findByRole('heading', { name: /GitHub sign-in required/i });
    const incompleteHeading = () =>
      screen.findByRole('heading', { name: /Sign-out incomplete/i });
    const clickRetry = (user: ReturnType<typeof userEvent.setup>) =>
      user.click(screen.getAllByRole('button', { name: 'Retry sign out' })[0]);

    it('retries once with the rotated token and revokes the session', async () => {
      const server = stubSignOutServer();
      const user = await renderSignedIn();
      server.session = { actor: alice, csrf_token: 'csrf-new' };

      await user.click(screen.getByRole('button', { name: 'Sign out' }));

      await signedOutHeading();
      expect(server.logoutTokens).toEqual(['csrf-old', 'csrf-new']);
      expect(server.session).toBeNull();
    });

    it('stops after one retry, shows the failure, and keeps the refreshed token', async () => {
      const server = stubSignOutServer();
      const user = await renderSignedIn();
      server.session = { actor: alice, csrf_token: 'csrf-new' };
      server.rejectEveryLogout = true;

      await user.click(screen.getByRole('button', { name: 'Sign out' }));

      await incompleteHeading();
      expect(screen.getAllByText(/CSRF token mismatch/i).length).toBeGreaterThan(0);
      expect(server.logoutTokens).toEqual(['csrf-old', 'csrf-new']);

      server.rejectEveryLogout = false;
      await clickRetry(user);
      await signedOutHeading();
      expect(server.logoutTokens).toEqual(['csrf-old', 'csrf-new', 'csrf-new']);
    });

    it('reports a failed session refresh and recovers on manual retry', async () => {
      const server = stubSignOutServer();
      const user = await renderSignedIn();
      server.session = { actor: alice, csrf_token: 'csrf-new' };
      server.sessionStatus = 500;

      await user.click(screen.getByRole('button', { name: 'Sign out' }));

      await incompleteHeading();
      expect(screen.getAllByText(/Session store unavailable/i).length).toBeGreaterThan(0);
      expect(server.logoutTokens).toEqual(['csrf-old']);

      server.sessionStatus = 200;
      await clickRetry(user);
      await signedOutHeading();
      expect(server.session).toBeNull();
    });

    it('treats a session already ended by another tab as signed out', async () => {
      const server = stubSignOutServer();
      const user = await renderSignedIn();
      server.session = null;

      await user.click(screen.getByRole('button', { name: 'Sign out' }));

      await signedOutHeading();
      expect(server.logoutTokens).toEqual(['csrf-old']);
    });

    it('does not sign out a different account without an explicit retry', async () => {
      const server = stubSignOutServer();
      const user = await renderSignedIn();
      server.session = { actor: { github_user_id: 99, login: 'bob' }, csrf_token: 'csrf-bob' };

      await user.click(screen.getByRole('button', { name: 'Sign out' }));

      await incompleteHeading();
      expect(screen.getAllByText(/now signed in as @bob/i).length).toBeGreaterThan(0);
      expect(server.logoutTokens).toEqual(['csrf-old']);
      expect(server.session).not.toBeNull();

      await clickRetry(user);
      await signedOutHeading();
      expect(server.logoutTokens).toEqual(['csrf-old', 'csrf-bob']);
    });
  });
});
