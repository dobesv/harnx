// SPDX-License-Identifier: MIT OR Apache-2.0

// Every non-GET call must carry the CSRF token of the accepted session (cycle6-account-race-fix:
// ReviewApiClient has no shared token). These tests pin the header per write, and the same-actor
// token adoption on SSE reconnect that feeds later writes.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App.tsx';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  ReviewDoc,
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

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);
const generation = 'd'.repeat(32);
const repo = { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' };
const compareUrl = `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}&base_label=main&head_label=feature%2Fname`;

const file: FileEntry = {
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

const githubSnapshot: Snapshot = {
  repo,
  source: 'github',
  base_sha: baseSha,
  head_sha: headSha,
  merge_base_sha: mergeBaseSha,
  worktree: null,
};

const fileContent: FileContent = {
  file,
  old_content: 'line 1\n',
  new_content: 'line 2\n',
  patch: '@@ -1 +1 @@\n-line 1\n+line 2\n',
  placeholder: null,
};

function makeAliceComment(id: string, body: string, snapshot: Snapshot = githubSnapshot) {
  return {
    id,
    author: { kind: 'github' as const, github_user_id: 7, login: 'alice' },
    content_version: 1,
    version: 1,
    body,
    anchor: { snapshot, file, quote: null, url: compareUrl },
    replies: [],
    completed: false,
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
  } satisfies ReviewDoc['comments'][number];
}

function makeReview(revision: number, comments: ReviewDoc['comments']): ReviewVersion {
  return {
    revision,
    review: {
      repository: repo,
      target: { kind: 'commit', repo_id: 42, head_sha: headSha },
      generation,
      url: compareUrl,
      comments,
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    },
  };
}

function makeComparison(review: ReviewVersion): ComparisonWithReview {
  return {
    snapshot: githubSnapshot,
    target: review.review.target,
    files: [file],
    url: compareUrl,
    branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: true },
    pr: { pull_request: null, open_url: null, unavailable: false },
    review,
  };
}

interface WriteRecord {
  method: string;
  path: string;
  token: string | null;
}

function configResponse(): Response {
  return jsonResponse({
    public_base: 'http://localhost/review/',
    api_base: 'http://localhost/review/api/',
    auth_required: true,
  });
}

function sessionResponse(csrfToken: string): Response {
  return jsonResponse({
    actor: { github_user_id: 7, login: 'alice' },
    csrf_token: csrfToken,
    expires_at: '2026-12-18T00:00:00Z',
  });
}

function viewedResponse(): Response {
  return jsonResponse({
    revision: 1,
    viewed: { generation, github_user_id: 7, files: {} },
  });
}

function recordWrite(writes: WriteRecord[], url: string, init?: RequestInit): WriteRecord {
  const record = {
    method: (init?.method ?? 'GET').toUpperCase(),
    path: new URL(url).pathname,
    token: new Headers(init?.headers).get('X-CSRF-Token'),
  };
  writes.push(record);
  return record;
}

describe('X-CSRF-Token on writes and same-actor token adoption', () => {
  beforeEach(() => {
    MockEventSource.instances = [];
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource);
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/review/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState({}, '', new URL(compareUrl).pathname + new URL(compareUrl).search);
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('adopts a rotated same-actor CSRF token on SSE reconnect, keeps drafts, and sends the new token on the next writes', async () => {
    const existing = makeAliceComment('8'.repeat(32), 'Existing note');
    let activeCsrf = 'csrf-old-111';
    let currentReview = makeReview(1, [existing]);
    let sessionGets = 0;
    let rejected = 0;
    const writes: WriteRecord[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return configResponse();
        if (url.endsWith('/review/api/auth/session')) {
          sessionGets += 1;
          return sessionResponse(activeCsrf);
        }
        if (url.includes('/review/api/compare')) return jsonResponse(makeComparison(currentReview));
        if (url.endsWith('/review/api/file') && method === 'POST') {
          return jsonResponse(fileContent);
        }
        if (url.includes('/viewed') && method === 'GET') return viewedResponse();
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(currentReview);
        }
        if (method !== 'GET') {
          const record = recordWrite(writes, url, init);
          if (record.token !== activeCsrf) {
            rejected += 1;
            return jsonResponse({ error: 'csrf_rejected', message: 'CSRF token mismatch' }, 403);
          }
          if (url.endsWith('/comments') && method === 'POST') {
            const created = makeAliceComment('9'.repeat(32), 'Saved after reconnect');
            currentReview = makeReview(2, [existing, created]);
            return jsonResponse(currentReview);
          }
          if (url.endsWith(`/comments/${existing.id}/completed`) && method === 'PUT') {
            const [, ...rest] = currentReview.review.comments;
            currentReview = makeReview(3, [{ ...existing, version: 2, completed: true }, ...rest]);
            return jsonResponse(currentReview);
          }
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Existing note')).toBeInTheDocument();
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    const firstSse = MockEventSource.instances[0];

    // Unsaved editor text of both kinds that must survive the reconnect
    await user.click(screen.getByRole('button', { name: /^Edit$/i }));
    const editBox = screen.getByLabelText(/Edit comment/i);
    await user.clear(editBox);
    await user.type(editBox, 'Unsaved edit draft');
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Saved after reconnect');

    // Another tab re-logs in as the same actor: the session now carries a rotated token
    activeCsrf = 'csrf-new-222';
    const sessionGetsBeforeReconnect = sessionGets;

    vi.useFakeTimers();
    try {
      await act(async () => {
        firstSse.onerror?.();
        await vi.advanceTimersByTimeAsync(1100);
      });
    } finally {
      vi.useRealTimers();
    }

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2);
      expect(sessionGets).toBeGreaterThan(sessionGetsBeforeReconnect);
    });

    // Same actor: no session_changed scrub, no Access denied, drafts intact, nothing written yet
    expect(screen.getAllByText('@alice').length).toBeGreaterThan(0);
    expect(screen.queryByText(/Signed-in GitHub account changed/i)).not.toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /Access denied/i })).not.toBeInTheDocument();
    expect(screen.getByDisplayValue('Unsaved edit draft')).toBeInTheDocument();
    expect(screen.getByLabelText(/File comment on edit\.txt/i)).toHaveValue('Saved after reconnect');
    expect(writes).toEqual([]);

    // The first write after reconnect already uses the adopted token: no csrf_rejected round trip
    await user.click(screen.getByRole('button', { name: /Save comment/i }));
    await waitFor(() => {
      expect(screen.getByText('Saved after reconnect')).toBeInTheDocument();
    });
    expect(screen.queryByText(/csrf_refreshed/i)).not.toBeInTheDocument();
    expect(screen.getByDisplayValue('Unsaved edit draft')).toBeInTheDocument();

    // A later write from the same accepted session keeps using it
    const existingArticle = screen.getByDisplayValue('Unsaved edit draft').closest('article')!;
    await user.click(within(existingArticle).getByRole('button', { name: 'Mark completed' }));
    await waitFor(() => {
      expect(within(existingArticle).getByText('Completed')).toBeInTheDocument();
    });

    expect(rejected).toBe(0);
    expect(writes.map((w) => `${w.method} ${w.token}`)).toEqual([
      'POST csrf-new-222',
      'PUT csrf-new-222',
    ]);
  });

  it('sends the accepted session token on editComment, setCompleted and deleteComment', async () => {
    const alice = makeAliceComment('a1'.padEnd(32, '0'), 'Alice comment');
    let currentReview = makeReview(1, [alice]);
    const writes: WriteRecord[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return configResponse();
        if (url.endsWith('/review/api/auth/session')) return sessionResponse('csrf-writes-7');
        if (url.includes('/review/api/compare')) return jsonResponse(makeComparison(currentReview));
        if (url.endsWith('/review/api/file') && method === 'POST') return jsonResponse(fileContent);
        if (url.includes('/viewed') && method === 'GET') return viewedResponse();
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(currentReview);
        }
        const commentUrl = `/comments/${alice.id}`;
        if (method === 'PATCH' && url.endsWith(commentUrl)) {
          recordWrite(writes, url, init);
          const payload = JSON.parse(String(init?.body)) as { body: string };
          const [current] = currentReview.review.comments;
          currentReview = makeReview(2, [
            { ...current, body: payload.body, content_version: 2, version: 2 },
          ]);
          return jsonResponse(currentReview);
        }
        if (method === 'PUT' && url.endsWith(`${commentUrl}/completed`)) {
          recordWrite(writes, url, init);
          const [current] = currentReview.review.comments;
          currentReview = makeReview(3, [
            { ...current, version: current.version + 1, completed: true },
          ]);
          return jsonResponse(currentReview);
        }
        if (method === 'DELETE' && url.endsWith(commentUrl)) {
          recordWrite(writes, url, init);
          currentReview = makeReview(4, []);
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    const article = (await screen.findByText('Alice comment')).closest('article')!;

    await user.click(within(article).getByRole('button', { name: 'Edit' }));
    const editBox = within(article).getByLabelText(/Edit comment/i);
    await user.clear(editBox);
    await user.type(editBox, 'Edited comment');
    await user.click(within(article).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => {
      expect(within(article).getByText('Edited comment')).toBeInTheDocument();
    });

    await user.click(within(article).getByRole('button', { name: 'Mark completed' }));
    await waitFor(() => {
      expect(within(article).getByText('Completed')).toBeInTheDocument();
    });

    await user.click(within(article).getByRole('button', { name: 'Delete' }));
    await user.click(within(article).getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => {
      expect(screen.queryByText('Edited comment')).not.toBeInTheDocument();
    });

    expect(writes).toEqual([
      { method: 'PATCH', path: `/review/api/reviews/42/${headSha}/comments/${alice.id}`, token: 'csrf-writes-7' },
      {
        method: 'PUT',
        path: `/review/api/reviews/42/${headSha}/comments/${alice.id}/completed`,
        token: 'csrf-writes-7',
      },
      { method: 'DELETE', path: `/review/api/reviews/42/${headSha}/comments/${alice.id}`, token: 'csrf-writes-7' },
    ]);
  });

  it('sends the accepted session token on openReview when reopening a ?snapshot= permalink', async () => {
    const worktreeSnapshot: Snapshot = {
      ...githubSnapshot,
      source: 'local',
      worktree: { mapping: 'local:repo', fingerprint: '9'.repeat(40) },
    };
    const worktreeTarget = {
      kind: 'worktree' as const,
      repo_id: 42,
      mapping: 'local:repo',
      head_sha: headSha,
      fingerprint: '9'.repeat(40),
    };
    const reopened: ReviewVersion = {
      revision: 1,
      review: {
        ...makeReview(1, []).review,
        target: worktreeTarget,
        url: 'http://localhost/review/owner/repo/compare/main...WORKTREE',
        comments: [makeAliceComment('b1'.padEnd(32, '0'), 'Reopened annotation', worktreeSnapshot)],
      },
    };
    const writes: WriteRecord[] = [];

    window.history.replaceState(
      {},
      '',
      `/review/owner/repo/compare/main...WORKTREE?snapshot=${encodeURIComponent(JSON.stringify(worktreeSnapshot))}&base_label=main&head_label=WORKTREE`,
    );

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (url.endsWith('/review/api/config')) return configResponse();
        if (url.endsWith('/review/api/auth/session')) return sessionResponse('csrf-open-7');
        if (url.endsWith('/review/api/snapshot') && method === 'POST') {
          recordWrite(writes, url, init);
          return jsonResponse({ snapshot: worktreeSnapshot, target: worktreeTarget, files: [file] });
        }
        if (url.endsWith('/review/api/reviews/open') && method === 'POST') {
          recordWrite(writes, url, init);
          return jsonResponse(reopened);
        }
        if (url.endsWith('/review/api/file') && method === 'POST') return jsonResponse(fileContent);
        if (url.includes('/viewed') && method === 'GET') return viewedResponse();
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);

    expect(await screen.findByText('Reopened annotation')).toBeInTheDocument();
    expect(writes).toEqual([
      { method: 'POST', path: '/review/api/snapshot', token: 'csrf-open-7' },
      { method: 'POST', path: '/review/api/reviews/open', token: 'csrf-open-7' },
    ]);
  });
});
