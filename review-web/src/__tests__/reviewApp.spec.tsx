// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App.tsx';
import type {
  ComparisonWithReview,
  FileContent,
  ReviewDoc,
  ReviewVersion,
  ViewedState,
  ViewedVersion,
} from '../types.ts';

/** Viewed state for the generation a GET /viewed asks for, empty unless seeded. */
function viewedForRequest(url: string, byGeneration: Record<string, ViewedState>): ViewedState {
  const requested = new URL(url).searchParams.get('generation') ?? '';
  return byGeneration[requested] ?? { generation: requested, github_user_id: 7, files: {} };
}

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

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);
const generation = 'd'.repeat(32);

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

function makeComparison(review: ReviewVersion): ComparisonWithReview {
  return {
    snapshot: {
      repo: review.review.repository!,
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
    ],
    url: review.review.url,
    branches: {
      base: 'main',
      head: 'feature/name',
      remote_head_matches_pin: true,
    },
    pr: {
      pull_request: null,
      open_url: 'https://github.com/owner/repo/compare/main...feature%2Fname?expand=1',
      unavailable: false,
    },
    review,
  };
}

describe('Review App UX & contract invariants', () => {
  beforeEach(() => {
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
      '/review/owner/repo/compare/main...feature/name',
    );
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('shows GitHub OAuth sign-in when unauthenticated with safe return_to', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse(
            { error: 'authentication_required', message: 'Sign in required' },
            401,
          );
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    const signInLinks = await screen.findAllByRole('link', {
      name: /Sign in with GitHub/i,
    });
    expect(signInLinks.length).toBeGreaterThanOrEqual(1);
    for (const signIn of signInLinks) {
      expect(signIn).toHaveAttribute(
        'href',
        'http://localhost/review/auth/login?return_to=%2Freview%2Fowner%2Frepo%2Fcompare%2Fmain...feature%2Fname',
      );
    }
  });

  it('preserves local editor text on 409 conflict and never auto-replaces stale Submit selection', async () => {
    const aliceComment: ReviewDoc['comments'][number] = {
      id: '1'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Original text',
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
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const bobComment: ReviewDoc['comments'][number] = {
      ...aliceComment,
      id: '2'.repeat(32),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      body: 'Bob draft comment',
    };

    const initialReview = makeReview(3, [aliceComment, bobComment]);
    const refreshedReview = makeReview(5, [aliceComment, bobComment]);
    const emptyViewed: ViewedVersion = {
      revision: 0,
      viewed: { generation, github_user_id: 7, files: {} },
    };
    const fileContent: FileContent = {
      file: aliceComment.anchor.file!,
      old_content: null,
      new_content: null,
      patch: null,
      placeholder: 'binary',
    };

    let submitCalls = 0;
    const submitExpectedRevisions: number[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(fileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse(emptyViewed);
        }
        if (url.includes('/comments/') && method === 'PATCH') {
          return jsonResponse(
            { error: 'review_conflict', message: 'comment changed; refetch and retry' },
            409,
          );
        }
        if (url.includes('/submit') && method === 'POST') {
          submitCalls += 1;
          const body = JSON.parse(String(init?.body)) as { expected_revision: number };
          submitExpectedRevisions.push(body.expected_revision);
          if (submitCalls === 1) {
            return jsonResponse(
              { error: 'review_conflict', message: 'review changed on another device' },
              409,
            );
          }
          return jsonResponse({
            ...refreshedReview,
            revision: 6,
            review: {
              ...refreshedReview.review,
              reviewers: {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: [{ id: aliceComment.id, content_version: 1 }],
                },
              },
            },
          });
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(submitCalls > 0 ? refreshedReview : initialReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    // Both Alice's and Bob's comments are visible; Open PR link uses intended branch labels
    expect(await screen.findByText('Original text')).toBeInTheDocument();
    expect(screen.getByText('Bob draft comment')).toBeInTheDocument();
    const openPr = screen.getByRole('link', { name: 'Open PR' });
    expect(openPr).toHaveAttribute(
      'href',
      'https://github.com/owner/repo/compare/main...feature%2Fname?expand=1',
    );

    // Other author's comment has NO Edit button; Alice's comment has Edit
    const editButtons = screen.getAllByRole('button', { name: 'Edit' });
    expect(editButtons).toHaveLength(1);

    // Edit Alice's comment and hit 409 conflict -> unsaved edit draft MUST survive!
    await user.click(editButtons[0]);
    const editBox = screen.getByLabelText('Edit comment');
    await user.clear(editBox);
    await user.type(editBox, 'My unsaved edit text');
    await user.click(screen.getByRole('button', { name: 'Save edit' }));

    await waitFor(() => {
      expect(screen.getByText(/comment changed; refetch and retry/i)).toBeInTheDocument();
    });
    expect(screen.getByLabelText('Edit comment')).toHaveValue('My unsaved edit text');

    // Submit hits 409 -> MUST NOT auto-retry; must refetch and require explicit Confirm!
    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await waitFor(() => {
      expect(screen.getByText(/Submit conflict detected \(revision 3 → 5\)/i)).toBeInTheDocument();
    });
    expect(submitCalls).toBe(1);
    expect(submitExpectedRevisions).toEqual([3]);

    // User explicitly confirms
    await user.click(screen.getByRole('button', { name: /Confirm Submit feedback \(1\)/i }));
    await waitFor(() => {
      expect(screen.getByText(/Ready \(1 selected\)/i)).toBeInTheDocument();
    });
    expect(submitCalls).toBe(2);
    expect(submitExpectedRevisions).toEqual([3, 5]);
    // Unsaved edit draft STILL preserved!
    expect(screen.getByLabelText('Edit comment')).toHaveValue('My unsaved edit text');
  });

  it('keeps retained annotations readable when pinned snapshot returns 410 snapshot_unavailable', async () => {
    window.history.replaceState(
      null,
      '',
      `/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&merge_base_sha=${mergeBaseSha}`,
    );
    const retainedComment: ReviewDoc['comments'][number] = {
      id: '9'.repeat(32),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      content_version: 1,
      version: 1,
      body: 'Retained feedback after GC',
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
          old_path: 'gone.txt',
          new_path: 'gone.txt',
          old_id: '1'.repeat(40),
          new_id: '2'.repeat(40),
          old_mode: '100644',
          new_mode: '100644',
          additions: 1,
          deletions: 0,
          binary: false,
          large: false,
        },
        quote: {
          side: 'new',
          start: 4,
          end: 4,
          text: 'const kept = true;\n',
          blob_id: '2'.repeat(40),
        },
        url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}`,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const retained = makeReview(2, [retainedComment]);

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(
            {
              error: 'snapshot_unavailable',
              message: 'pinned objects unavailable; saved annotations remain readable',
            },
            410,
          );
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`)) {
          return jsonResponse(retained);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);

    expect(await screen.findByText(/snapshot_unavailable/i)).toBeInTheDocument();
    expect(screen.getByText('Retained feedback after GC')).toBeInTheDocument();
    expect(screen.getByText('const kept = true;')).toBeInTheDocument();
  });

  it('refetches review and viewed on SSE invalidation, supports empty approval, and preserves drafts on 401', async () => {
    const initialReview = makeReview(1, []);
    const updatedWithReply = makeReview(4, [
      {
        id: '5'.repeat(32),
        author: { kind: 'github', github_user_id: 8, login: 'bob' },
        content_version: 1,
        version: 2,
        body: 'Bob note',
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
          url: 'http://localhost/review/owner/repo/compare/a...b',
        },
        replies: [
          {
            id: '6'.repeat(32),
            author: { kind: 'machine', principal: 'review-bot' },
            body: 'Bot handled feedback',
            created_at: '2026-12-11T00:01:00Z',
          },
        ],
        completed: true,
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:01:00Z',
      },
    ]);

    let reviewCalls = 0;
    let viewedCalls = 0;
    let expireSession = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: null,
            new_content: null,
            patch: null,
            placeholder: 'binary',
          });
        }
        if (url.includes('/viewed')) {
          viewedCalls += 1;
          return jsonResponse({
            revision: viewedCalls,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.includes('/submit') && method === 'POST') {
          return jsonResponse({
            ...initialReview,
            revision: 3,
            review: {
              ...initialReview.review,
              reviewers: {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: [],
                },
              },
            },
          });
        }
        if (url.includes('/comments') && method === 'POST' && expireSession) {
          return jsonResponse(
            { error: 'authentication_required', message: 'GitHub browser authentication required' },
            401,
          );
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewCalls += 1;
          return jsonResponse(updatedWithReply);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    // Empty approval works
    const approvalBtn = await screen.findByRole('button', {
      name: /Submit approval \(0 comments\)/i,
    });
    await user.click(approvalBtn);
    await waitFor(() => {
      expect(screen.getByText(/Ready \(approved, 0 comments\)/i)).toBeInTheDocument();
    });

    // SSE invalidation triggers authoritative refetch of BOTH review and viewed
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThan(0));
    const sse = MockEventSource.instances[0];
    const viewedBefore = viewedCalls;
    sse.emit('invalidate', { reason: 'review' });
    await waitFor(() => {
      expect(screen.getByText('Bot handled feedback')).toBeInTheDocument();
    });
    expect(reviewCalls).toBeGreaterThanOrEqual(1);
    expect(viewedCalls).toBeGreaterThan(viewedBefore);

    // 401 while saving a file comment hides protected data & drafts, then restores draft on same-actor resume
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    const box = screen.getByLabelText(/File comment on edit\.txt/i);
    await user.type(box, 'Draft surviving 401');
    expireSession = true;
    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByText(/session expired or was revoked/i)).toBeInTheDocument();
    });
    expect(screen.getByRole('heading', { name: /GitHub sign-in required/i })).toBeInTheDocument();
    expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();
    expect(screen.queryByText('Bot handled feedback')).not.toBeInTheDocument();

    expireSession = false;
    await user.click(screen.getByRole('button', { name: /Resume session/i }));
    await waitFor(() => {
      expect(screen.getByLabelText(/File comment on edit\.txt/i)).toHaveValue(
        'Draft surviving 401',
      );
    });
  });

  it('clears protected state and drafts on explicit logout and surfaces revocation failure with retry', async () => {
    const initialReview = makeReview(1, [
      {
        id: '9'.repeat(32),
        author: { kind: 'github', github_user_id: 7, login: 'alice' },
        content_version: 1,
        version: 1,
        body: 'Sensitive review comment',
        anchor: {
          snapshot: makeComparison(makeReview(1)).snapshot,
          file: makeComparison(makeReview(1)).files[0],
          quote: null,
          url: 'http://localhost/review/owner/repo/compare/a...b',
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    ]);
    let logoutStatus = 500;
    let logoutCsrfHeader: string | null = null;
    let resolveDelayedFile!: (response: Response) => void;
    let signedIn = true;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (!signedIn) {
            return jsonResponse(
              { error: 'authentication_required', message: 'Signed out' },
              401,
            );
          }
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-logout-test',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.endsWith('/review/auth/logout') && method === 'POST') {
          const headers = init?.headers as Record<string, string> | undefined;
          logoutCsrfHeader = headers?.['X-CSRF-Token'] ?? null;
          if (logoutStatus >= 400) {
            return jsonResponse(
              { error: 'revocation_failed', message: 'NATS unavailable' },
              logoutStatus,
            );
          }
          signedIn = false;
          return new Response(null, { status: 204 });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return new Promise<Response>((resolve) => {
            resolveDelayedFile = resolve;
          });
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Sensitive review comment')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    await user.type(
      screen.getByLabelText(/File comment on edit\.txt/i),
      'Confidential draft before logout',
    );

    // Click Sign out while /file request is still pending and server revoke fails (500)
    await user.click(screen.getByRole('button', { name: /Sign out/i }));

    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Sign-out incomplete/i })).toBeInTheDocument();
    });
    expect(logoutCsrfHeader).toBe('csrf-logout-test');
    expect(screen.queryByText('Sensitive review comment')).not.toBeInTheDocument();
    expect(screen.queryByText('owner/repo')).not.toBeInTheDocument();
    expect(
      screen.queryByLabelText(/File comment on edit\.txt/i),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole('heading', { name: /GitHub sign-in required/i }),
    ).not.toBeInTheDocument();

    // Resolving delayed file fetch after logout must NOT repopulate UI
    await act(async () => {
      resolveDelayedFile(
        jsonResponse({
          file: makeComparison(initialReview).files[0],
          old_content: 'old secret\n',
          new_content: 'new secret\n',
          patch: null,
          placeholder: null,
        } satisfies FileContent),
      );
      await Promise.resolve();
    });
    expect(screen.queryByText('new secret')).not.toBeInTheDocument();

    // Retry sign out succeeds and transitions to signed-out screen
    logoutStatus = 204;
    await user.click(screen.getAllByRole('button', { name: /Retry sign out/i })[0]);
    await waitFor(() => {
      expect(
        screen.getByRole('heading', { name: /GitHub sign-in required/i }),
      ).toBeInTheDocument();
    });

    // Re-authenticating as the same actor must NOT restore drafts cleared by explicit logout
    signedIn = true;
    await user.click(screen.getByRole('button', { name: /Harnx Review home/i }));
    await act(async () => {
      window.history.pushState(null, '', '/review/owner/repo/compare/main...feature/name');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    // Still unauthenticated until reload or sign-in; check session directly wasn't leaked
    expect(
      screen.queryByDisplayValue('Confidential draft before logout'),
    ).not.toBeInTheDocument();
  });

  it('discards prior actor drafts on 401 actor switch and SSE reconnect actor change', async () => {
    const initialReview = makeReview(1);
    let currentActor = { github_user_id: 7, login: 'alice' };
    let sessionStatus: 200 | 401 = 200;
    let commentPostUnauthorized = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (sessionStatus === 401) {
            return jsonResponse(
              { error: 'authentication_required', message: 'Expired' },
              401,
            );
          }
          return jsonResponse({
            actor: currentActor,
            csrf_token: `csrf-${currentActor.github_user_id}`,
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: {
              generation,
              github_user_id: currentActor.github_user_id,
              files: {},
            },
          });
        }
        if (url.includes('/comments') && method === 'POST' && commentPostUnauthorized) {
          return jsonResponse(
            { error: 'authentication_required', message: 'Session revoked' },
            401,
          );
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await screen.findByText('@alice');
    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(
      screen.getByLabelText(/File comment on edit\.txt/i),
      'Alice private draft',
    );

    // 401 hides Alice's draft; resuming as Bob must purge Alice's draft
    commentPostUnauthorized = true;
    await user.click(screen.getByRole('button', { name: /Save comment/i }));
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /GitHub sign-in required/i })).toBeInTheDocument();
    });

    currentActor = { github_user_id: 8, login: 'bob' };
    await user.click(screen.getByRole('button', { name: /Resume session/i }));
    await waitFor(() => {
      expect(screen.getByText('@bob')).toBeInTheDocument();
    });
    expect(screen.queryByDisplayValue('Alice private draft')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();

    // Now Bob types a draft, and SSE reconnect detects session switched back to Alice
    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(
      screen.getByLabelText(/File comment on edit\.txt/i),
      'Bob private draft',
    );
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2));
    const bobSse = MockEventSource.instances[MockEventSource.instances.length - 1];
    currentActor = { github_user_id: 7, login: 'alice' };
    sessionStatus = 200;

    vi.useFakeTimers();
    try {
      await act(async () => {
        bobSse.onerror?.();
        await vi.advanceTimersByTimeAsync(1100);
      });
    } finally {
      vi.useRealTimers();
    }

    await waitFor(() => {
      expect(screen.getByText('@alice')).toBeInTheDocument();
    });
    await screen.findByRole('button', { name: /Comment on file/i });
    expect(screen.queryByDisplayValue('Bob private draft')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();
  });

  it('hides and clears protected state and drafts on 403 repository_access_denied', async () => {
    const initialReview = makeReview(1, [
      {
        id: '8'.repeat(32),
        author: { kind: 'github', github_user_id: 7, login: 'alice' },
        content_version: 1,
        version: 1,
        body: 'Private repo note',
        anchor: {
          snapshot: makeComparison(makeReview(1)).snapshot,
          file: makeComparison(makeReview(1)).files[0],
          quote: null,
          url: 'http://localhost/review/owner/repo/compare/a...b',
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    ]);
    let denyAccess = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: 'secret line 1\n',
            new_content: 'secret line 2\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.includes('/comments') && method === 'POST' && denyAccess) {
          return jsonResponse(
            {
              error: 'repository_access_denied',
              message: 'Repository access was revoked for this user',
            },
            403,
          );
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Private repo note')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Draft before 403');

    denyAccess = true;
    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Access denied/i })).toBeInTheDocument();
    });
    expect(screen.queryByText('Private repo note')).not.toBeInTheDocument();
    expect(screen.queryByText('secret line 2')).not.toBeInTheDocument();
    expect(screen.queryByText('owner/repo')).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Draft before 403')).not.toBeInTheDocument();
  });

  it('prevents delayed comparison A SSE/mutation responses from overwriting B and isolates same-fileKey drafts', async () => {
    const headShaA = '1'.repeat(40);
    const headShaB = '2'.repeat(40);
    const genA = 'a'.repeat(32);
    const genB = 'b'.repeat(32);

    const reviewA: ReviewVersion = {
      revision: 1,
      review: {
        repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        target: { kind: 'commit', repo_id: 42, head_sha: headShaA },
        generation: genA,
        url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaA}`,
        comments: [],
        reviewers: {},
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    };
    const reviewB: ReviewVersion = {
      revision: 1,
      review: {
        repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        target: { kind: 'commit', repo_id: 42, head_sha: headShaB },
        generation: genB,
        url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaB}`,
        comments: [
          {
            id: '7'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: 'Authoritative Target B comment',
            anchor: {
              snapshot: {
                repo: reviewA.review.repository!,
                source: 'github',
                base_sha: baseSha,
                head_sha: headShaB,
                merge_base_sha: mergeBaseSha,
                worktree: null,
              },
              file: makeComparison(reviewA).files[0],
              quote: null,
              url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaB}`,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:00:00Z',
            updated_at: '2026-12-11T00:00:00Z',
          },
        ],
        reviewers: {},
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    };

    const compA: ComparisonWithReview = {
      ...makeComparison(reviewA),
      snapshot: { ...makeComparison(reviewA).snapshot, head_sha: headShaA },
      target: reviewA.review.target,
      review: reviewA,
    };
    const compB: ComparisonWithReview = {
      ...makeComparison(reviewB),
      snapshot: { ...makeComparison(reviewB).snapshot, head_sha: headShaB },
      target: reviewB.review.target,
      review: reviewB,
    };

    let resolveDelayedReviewA!: (res: Response) => void;
    let resolveDelayedViewedA!: (res: Response) => void;
    let resolveDelayedCreateA!: (res: Response) => void;
    let deferA = false;

    window.history.replaceState(null, '', '/review/owner/repo/compare/main...branch-a');

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(url.includes('branch-b') ? compB : compA);
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: compA.files[0],
            old_content: 'same\n',
            new_content: 'same\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes(`/reviews/42/${headShaA}/comments`) && method === 'POST') {
          return new Promise<Response>((resolve) => {
            resolveDelayedCreateA = resolve;
          });
        }
        if (url.includes(`/reviews/42/${headShaA}/viewed`) && method === 'GET') {
          if (deferA) {
            return new Promise<Response>((resolve) => {
              resolveDelayedViewedA = resolve;
            });
          }
          return jsonResponse({
            revision: 1,
            viewed: { generation: genA, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith(`/reviews/42/${headShaA}`) && method === 'GET') {
          if (deferA) {
            return new Promise<Response>((resolve) => {
              resolveDelayedReviewA = resolve;
            });
          }
          return jsonResponse(reviewA);
        }
        if (url.includes(`/reviews/42/${headShaB}/viewed`) && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation: genB, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith(`/reviews/42/${headShaB}`) && method === 'GET') {
          return jsonResponse(reviewB);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await screen.findByRole('button', { name: /Comment on file/i });
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    await user.type(
      screen.getByLabelText(/File comment on edit\.txt/i),
      'Draft scoped to target A',
    );

    // Trigger both an SSE refetch and a save mutation on target A, then navigate to target B before either resolves
    deferA = true;
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThan(0));
    const sseA = MockEventSource.instances[0];
    sseA.emit('invalidate', { reason: 'review' });
    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await act(async () => {
      window.history.pushState(null, '', '/review/owner/repo/compare/main...branch-b');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(await screen.findByText('Authoritative Target B comment')).toBeInTheDocument();
    // Same fileKey edit.txt on target B must NOT inherit target A's composer or draft!
    expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();

    // Now resolve delayed target A SSE & mutation responses
    const staleReviewA = {
      ...reviewA,
      revision: 5,
      review: {
        ...reviewA.review,
        comments: [
          {
            id: '6'.repeat(32),
            author: { kind: 'github' as const, github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: 'STALE TARGET A COMMENT',
            anchor: {
              snapshot: compA.snapshot,
              file: compA.files[0],
              quote: null,
              url: compA.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:00:00Z',
            updated_at: '2026-12-11T00:00:00Z',
          },
        ],
      },
    };
    await act(async () => {
      resolveDelayedReviewA?.(jsonResponse(staleReviewA));
      resolveDelayedViewedA?.(
        jsonResponse({
          revision: 2,
          viewed: { generation: genA, github_user_id: 7, files: {} },
          review: staleReviewA,
        }),
      );
      resolveDelayedCreateA(jsonResponse(staleReviewA));
      await Promise.resolve();
      await Promise.resolve();
    });

    // Target B remains intact and untouched by target A's delayed responses
    expect(screen.getByText('Authoritative Target B comment')).toBeInTheDocument();
    expect(screen.queryByText('STALE TARGET A COMMENT')).not.toBeInTheDocument();

    // Returning to target A still preserves Alice's legitimate target A draft
    deferA = false;
    await act(async () => {
      window.history.pushState(null, '', '/review/owner/repo/compare/main...branch-a');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    await waitFor(() => {
      expect(screen.getByLabelText(/File comment on edit\.txt/i)).toHaveValue(
        'Draft scoped to target A',
      );
    });
  });

  it('ignores delayed initial compare response after navigating to another comparison', async () => {
    const headShaA = '3'.repeat(40);
    const headShaB = '4'.repeat(40);
    const genA = '3'.repeat(32);
    const genB = '4'.repeat(32);

    const reviewA: ReviewVersion = {
      revision: 1,
      review: {
        repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        target: { kind: 'commit', repo_id: 42, head_sha: headShaA },
        generation: genA,
        url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaA}`,
        comments: [
          {
            id: '3'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: 'STALE COMPARE A COMMENT',
            anchor: {
              snapshot: makeComparison(makeReview(1)).snapshot,
              file: makeComparison(makeReview(1)).files[0],
              quote: null,
              url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaA}`,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:00:00Z',
            updated_at: '2026-12-11T00:00:00Z',
          },
        ],
        reviewers: {},
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    };
    const reviewB: ReviewVersion = {
      revision: 1,
      review: {
        repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        target: { kind: 'commit', repo_id: 42, head_sha: headShaB },
        generation: genB,
        url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaB}`,
        comments: [
          {
            id: '4'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: 'FRESH COMPARE B COMMENT',
            anchor: {
              snapshot: makeComparison(makeReview(1)).snapshot,
              file: makeComparison(makeReview(1)).files[0],
              quote: null,
              url: `http://localhost/review/owner/repo/compare/${baseSha}...${headShaB}`,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:00:00Z',
            updated_at: '2026-12-11T00:00:00Z',
          },
        ],
        reviewers: {},
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    };
    const compA: ComparisonWithReview = {
      ...makeComparison(reviewA),
      snapshot: { ...makeComparison(reviewA).snapshot, head_sha: headShaA },
      target: reviewA.review.target,
      review: reviewA,
    };
    const compB: ComparisonWithReview = {
      ...makeComparison(reviewB),
      snapshot: { ...makeComparison(reviewB).snapshot, head_sha: headShaB },
      target: reviewB.review.target,
      review: reviewB,
    };

    let resolveCompareA!: (res: Response) => void;
    let compareACalled = false;
    window.history.replaceState(null, '', '/review/owner/repo/compare/main...slow-a');

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          if (url.includes('slow-a')) {
            compareACalled = true;
            return new Promise<Response>((resolve) => {
              resolveCompareA = resolve;
            });
          }
          return jsonResponse(compB);
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: compB.files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation: genB, github_user_id: 7, files: {} },
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await waitFor(() => expect(compareACalled).toBe(true));

    await act(async () => {
      window.history.pushState(null, '', '/review/owner/repo/compare/main...fast-b');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(await screen.findByText('FRESH COMPARE B COMMENT')).toBeInTheDocument();

    await act(async () => {
      resolveCompareA(jsonResponse(compA));
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(screen.getByText('FRESH COMPARE B COMMENT')).toBeInTheDocument();
    expect(screen.queryByText('STALE COMPARE A COMMENT')).not.toBeInTheDocument();
  });

  it('routes local_commit with source=local, isolates from pushed commit, shows browser-only Submit wording, and supports 410 fallback', async () => {
    const requestedUrls: string[] = [];
    const localGen = 'e'.repeat(32);
    const pushedGen = 'f'.repeat(32);
    const localReview: ReviewVersion = {
      revision: 1,
      review: {
        repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
        target: { kind: 'local_commit', repo_id: 42, head_sha: headSha },
        generation: localGen,
        url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&source=local`,
        comments: [
          {
            id: '5'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: 'Retained local commit note',
            anchor: {
              snapshot: {
                repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
                source: 'local',
                base_sha: baseSha,
                head_sha: headSha,
                merge_base_sha: mergeBaseSha,
                worktree: null,
              },
              file: makeComparison(makeReview(1)).files[0],
              quote: null,
              url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42&source=local`,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:00:00Z',
            updated_at: '2026-12-11T00:00:00Z',
          },
        ],
        reviewers: {},
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    };
    const pushedReview: ReviewVersion = {
      ...makeReview(1),
      review: {
        ...makeReview(1).review,
        generation: pushedGen,
      },
    };
    const localComparison: ComparisonWithReview = {
      ...makeComparison(localReview),
      snapshot: {
        ...makeComparison(localReview).snapshot,
        source: 'local',
      },
      branches: {
        base: 'main',
        head: 'local-branch',
        remote_head_matches_pin: false,
      },
      pr: { pull_request: null, open_url: null, unavailable: false },
      review: localReview,
    };
    const pushedComparison = makeComparison(pushedReview);

    let return410 = false;
    window.history.replaceState(
      null,
      '',
      `/review/owner/repo/compare/main...${headSha}?repo_id=42&source=local`,
    );

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        requestedUrls.push(`${method} ${url}`);
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-123',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          if (return410) {
            return jsonResponse(
              { error: 'snapshot_unavailable', message: 'Local commit pruned' },
              410,
            );
          }
          return jsonResponse(
            url.includes('source=local') ? localComparison : pushedComparison,
          );
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: localComparison.files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          const gen = url.includes('source=local') ? localGen : pushedGen;
          return jsonResponse({
            revision: 1,
            viewed: { generation: gen, github_user_id: 7, files: {} },
          });
        }
        if (url.includes(`/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(url.includes('source=local') ? localReview : pushedReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Local Commit')).toBeInTheDocument();
    expect(screen.getByText('Browser Review Readiness')).toBeInTheDocument();
    expect(
      screen.getByText(/Browser-only local commit review\. Isolated from pushed-commit reviews/i),
    ).toBeInTheDocument();
    expect(screen.queryByText('Branch moved past pin')).not.toBeInTheDocument();

    // SSE and viewed calls for local_commit carry source=local
    await waitFor(() => {
      expect(
        requestedUrls.some((entry) =>
          entry.includes(`/reviews/42/${headSha}/viewed?source=local&generation=${localGen}`),
        ),
      ).toBe(true);
    });
    expect(MockEventSource.instances[0].url).toContain(`source=local&generation=${localGen}`);

    // Type a draft on local_commit, then switch to pushed GitHub commit with same repo_id & head_sha
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Local-only draft');

    await act(async () => {
      window.history.pushState(
        null,
        '',
        `/review/owner/repo/compare/main...${headSha}?repo_id=42`,
      );
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(await screen.findByText('Agent Polling Readiness')).toBeInTheDocument();
    expect(screen.queryByText('Local Commit')).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue('Local-only draft')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/File comment on edit\.txt/i)).not.toBeInTheDocument();

    // 410 on local_commit pinned URL falls back to GET /reviews/42/<headSha>?source=local
    return410 = true;
    await act(async () => {
      window.history.pushState(
        null,
        '',
        `/review/owner/repo/compare/main...${headSha}?repo_id=42&source=local`,
      );
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(await screen.findByText('Retained local commit note')).toBeInTheDocument();
    expect(
      requestedUrls.some((entry) =>
        entry.endsWith(`GET http://localhost/review/api/reviews/42/${headSha}?source=local`),
      ),
    ).toBe(true);
  });

  it('validates LandingPage repository/WORKTREE guards, navigates to github and local comparisons, and returns home to sign out', async () => {
    const compareUrls: string[] = [];
    let logoutCsrf: string | null = null;
    const githubReview = makeReview(1);
    const worktreeTarget = {
      kind: 'worktree' as const,
      repo_id: 42,
      mapping: 'local:repo',
      head_sha: headSha,
      fingerprint: '9'.repeat(40),
    };
    const worktreeReview: ReviewVersion = {
      revision: 1,
      review: {
        ...githubReview.review,
        target: worktreeTarget,
        generation: 'w'.repeat(32),
      },
    };
    const worktreeComparison: ComparisonWithReview = {
      ...makeComparison(worktreeReview),
      snapshot: {
        ...makeComparison(worktreeReview).snapshot,
        source: 'local',
        worktree: { mapping: 'local:repo', fingerprint: '9'.repeat(40) },
      },
      target: worktreeTarget,
      review: worktreeReview,
    };

    window.history.replaceState(null, '', '/review/');

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-landing',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          compareUrls.push(url);
          if (url.includes('source=local')) {
            return jsonResponse(worktreeComparison);
          }
          return jsonResponse(makeComparison(githubReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(githubReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: {
              generation: url.includes('mapping=')
                ? worktreeReview.review.generation
                : generation,
              github_user_id: 7,
              files: {},
            },
          });
        }
        if (url.endsWith('/review/auth/logout') && method === 'POST') {
          const headers = init?.headers as Record<string, string> | undefined;
          logoutCsrf = headers?.['X-CSRF-Token'] ?? null;
          return new Response(null, { status: 204 });
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(
      await screen.findByRole('heading', { name: /Open a GitHub diff review/i }),
    ).toBeInTheDocument();

    const repoInput = screen.getByLabelText(/Repository \(owner\/repo\)/i);
    const baseInput = screen.getByLabelText(/Base ref/i);
    const headInput = screen.getByLabelText(/Head ref \/ SHA/i);

    // Invalid owner/repo format
    await user.type(repoInput, 'not-two-parts');
    await user.type(headInput, 'feature/v1');
    await user.click(screen.getByRole('button', { name: /Open comparison/i }));
    expect(screen.getByText('Enter repository as owner/repo.')).toBeInTheDocument();
    expect(compareUrls).toHaveLength(0);

    // WORKTREE rejected when github source is selected
    await user.clear(repoInput);
    await user.type(repoInput, 'owner/repo');
    await user.clear(headInput);
    await user.type(headInput, 'WORKTREE');
    await user.click(screen.getByRole('button', { name: /Open comparison/i }));
    expect(screen.getByText('WORKTREE requires local source mode.')).toBeInTheDocument();
    expect(compareUrls).toHaveLength(0);

    // Valid github submission
    await user.clear(baseInput);
    await user.type(baseInput, 'main');
    await user.clear(headInput);
    await user.type(headInput, 'feature/v1');
    await user.click(screen.getByRole('button', { name: /Open comparison/i }));

    await waitFor(() => {
      expect(window.location.pathname).toBe('/review/owner/repo/compare/main...feature%2Fv1');
    });
    expect(await screen.findByText('Agent Polling Readiness')).toBeInTheDocument();
    expect(compareUrls.at(-1)).toContain('head=feature%2Fv1');

    // Return home via HeaderBar
    await user.click(screen.getByRole('button', { name: /Harnx Review home/i }));
    expect(
      await screen.findByRole('heading', { name: /Open a GitHub diff review/i }),
    ).toBeInTheDocument();
    expect(screen.queryByText('Agent Polling Readiness')).not.toBeInTheDocument();

    // Valid local WORKTREE submission
    await user.type(screen.getByLabelText(/Repository \(owner\/repo\)/i), 'owner/repo');
    await user.type(screen.getByLabelText(/Head ref \/ SHA/i), 'WORKTREE');
    await user.click(screen.getByLabelText(/Configured local checkout \/ WORKTREE/i));
    await user.click(screen.getByRole('button', { name: /Open comparison/i }));

    await waitFor(() => {
      expect(`${window.location.pathname}${window.location.search}`).toBe(
        '/review/owner/repo/compare/WORKTREE?source=local',
      );
    });
    expect(await screen.findByText('Local Worktree')).toBeInTheDocument();
    expect(screen.getByText('Browser Review Readiness')).toBeInTheDocument();
    expect(compareUrls.at(-1)).toContain('source=local');

    // Return home and Sign out directly from LandingPage with CSRF token
    await user.click(screen.getByRole('button', { name: /Harnx Review home/i }));
    await screen.findByRole('heading', { name: /Open a GitHub diff review/i });
    await user.click(screen.getByRole('button', { name: /Sign out/i }));
    await waitFor(() => {
      expect(
        screen.getByRole('heading', { name: /GitHub sign-in required/i }),
      ).toBeInTheDocument();
    });
    expect(logoutCsrf).toBe('csrf-landing');
  });

  it('exercises CommentThread Reply, Mark completed/Reopen, two-step Delete, 409 conflicts, and author permissions', async () => {
    const snap = makeComparison(makeReview(1)).snapshot;
    const fileEntry = makeComparison(makeReview(1)).files[0];
    const aliceComment: ReviewDoc['comments'][number] = {
      id: 'c1'.padEnd(32, '0'),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Alice own comment',
      anchor: {
        snapshot: snap,
        file: fileEntry,
        quote: null,
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const bobComment: ReviewDoc['comments'][number] = {
      ...aliceComment,
      id: 'c2'.padEnd(32, '0'),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      body: 'Bob shared comment',
    };

    let currentReview = makeReview(1, [aliceComment, bobComment]);
    let replyShouldConflict = true;
    let deleteShouldConflict = true;
    let deleteCalls = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-thread',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: fileEntry,
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.endsWith(`/comments/${bobComment.id}/replies`) && method === 'POST') {
          if (replyShouldConflict) {
            replyShouldConflict = false;
            currentReview = {
              revision: 2,
              review: {
                ...currentReview.review,
                comments: currentReview.review.comments.map((c) =>
                  c.id === bobComment.id ? { ...c, version: 2 } : c,
                ),
              },
            };
            return jsonResponse(
              { error: 'review_conflict', message: 'Reply stale version' },
              409,
            );
          }
          const payload = JSON.parse(String(init?.body)) as {
            generation: string;
            version: number;
            body: string;
          };
          expect(payload.version).toBe(2);
          currentReview = {
            revision: 3,
            review: {
              ...currentReview.review,
              comments: currentReview.review.comments.map((c) =>
                c.id === bobComment.id
                  ? {
                      ...c,
                      version: 3,
                      replies: [
                        {
                          id: 'r1'.padEnd(32, '0'),
                          author: { kind: 'github', github_user_id: 7, login: 'alice' },
                          body: payload.body,
                          created_at: '2026-12-11T01:00:00Z',
                        },
                      ],
                    }
                  : c,
              ),
            },
          };
          return jsonResponse(currentReview);
        }
        if (url.endsWith(`/comments/${bobComment.id}/completed`) && method === 'PUT') {
          const payload = JSON.parse(String(init?.body)) as { completed: boolean };
          currentReview = {
            revision: currentReview.revision + 1,
            review: {
              ...currentReview.review,
              comments: currentReview.review.comments.map((c) =>
                c.id === bobComment.id
                  ? { ...c, version: c.version + 1, completed: payload.completed }
                  : c,
              ),
            },
          };
          return jsonResponse(currentReview);
        }
        if (url.endsWith(`/comments/${aliceComment.id}`) && method === 'DELETE') {
          deleteCalls += 1;
          if (deleteShouldConflict) {
            deleteShouldConflict = false;
            currentReview = {
              revision: currentReview.revision + 1,
              review: {
                ...currentReview.review,
                comments: currentReview.review.comments.map((c) =>
                  c.id === aliceComment.id ? { ...c, content_version: 2, version: 2 } : c,
                ),
              },
            };
            return jsonResponse(
              { error: 'review_conflict', message: 'Delete stale content_version' },
              409,
            );
          }
          const payload = JSON.parse(String(init?.body)) as { content_version: number };
          expect(payload.content_version).toBe(2);
          currentReview = {
            revision: currentReview.revision + 1,
            review: {
              ...currentReview.review,
              comments: currentReview.review.comments.filter((c) => c.id !== aliceComment.id),
            },
          };
          return jsonResponse(currentReview);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    const aliceArticle = (await screen.findByText('Alice own comment')).closest('article')!;
    const bobArticle = screen.getByText('Bob shared comment').closest('article')!;

    // Permission boundary: Alice can Edit/Delete/Select her own comment, not Bob's
    expect(within(aliceArticle).getByRole('button', { name: 'Edit' })).toBeInTheDocument();
    expect(within(aliceArticle).getByRole('button', { name: 'Delete' })).toBeInTheDocument();
    expect(
      within(aliceArticle).getByLabelText(/Include in Submit/i),
    ).toBeInTheDocument();
    expect(within(bobArticle).queryByRole('button', { name: 'Edit' })).not.toBeInTheDocument();
    expect(within(bobArticle).queryByRole('button', { name: 'Delete' })).not.toBeInTheDocument();
    expect(
      within(bobArticle).queryByLabelText(/Include in Submit/i),
    ).not.toBeInTheDocument();

    // Reply cancel clears draft, then 409 preserves draft and retry succeeds
    await user.click(within(bobArticle).getByRole('button', { name: 'Reply' }));
    await user.type(within(bobArticle).getByLabelText(/Write a reply/i), 'Discarded reply');
    await user.click(within(bobArticle).getByRole('button', { name: 'Cancel' }));
    expect(within(bobArticle).queryByLabelText(/Write a reply/i)).not.toBeInTheDocument();

    await user.click(within(bobArticle).getByRole('button', { name: 'Reply' }));
    expect(within(bobArticle).getByLabelText(/Write a reply/i)).toHaveValue('');
    await user.type(within(bobArticle).getByLabelText(/Write a reply/i), 'Alice reply to Bob');
    await user.click(within(bobArticle).getByRole('button', { name: 'Add reply' }));

    await waitFor(() => {
      expect(within(bobArticle).getByText('Reply stale version')).toBeInTheDocument();
    });
    expect(within(bobArticle).getByLabelText(/Write a reply/i)).toHaveValue(
      'Alice reply to Bob',
    );

    await user.click(within(bobArticle).getByRole('button', { name: 'Add reply' }));
    await waitFor(() => {
      expect(within(bobArticle).getByText('Alice reply to Bob')).toBeInTheDocument();
    });

    // Any authorized user can Mark completed and Reopen Bob's comment
    await user.click(within(bobArticle).getByRole('button', { name: 'Mark completed' }));
    await waitFor(() => {
      expect(within(bobArticle).getByText('Completed')).toBeInTheDocument();
    });
    await user.click(within(bobArticle).getByRole('button', { name: 'Reopen' }));
    await waitFor(() => {
      expect(within(bobArticle).queryByText('Completed')).not.toBeInTheDocument();
    });

    // Two-step Delete: Cancel aborts without DELETE, 409 shows error & refetches, confirm removes comment
    await user.click(within(aliceArticle).getByRole('button', { name: 'Delete' }));
    expect(
      within(aliceArticle).getByRole('button', { name: 'Confirm delete' }),
    ).toBeInTheDocument();
    expect(deleteCalls).toBe(0);
    await user.click(within(aliceArticle).getByRole('button', { name: 'Cancel' }));
    expect(deleteCalls).toBe(0);

    await user.click(within(aliceArticle).getByRole('button', { name: 'Delete' }));
    await user.click(within(aliceArticle).getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => {
      expect(
        within(aliceArticle).getByText('Delete stale content_version'),
      ).toBeInTheDocument();
    });

    await user.click(within(aliceArticle).getByRole('button', { name: 'Delete' }));
    await user.click(within(aliceArticle).getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => {
      expect(screen.queryByText('Alice own comment')).not.toBeInTheDocument();
    });
  });

  it('reopens ?snapshot= permalinks, falls back on 410 local_commit snapshot, and recovers from invalid routes', async () => {
    const requestedUrls: string[] = [];
    const worktreeSnap = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'local' as const,
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: { mapping: 'local:repo', fingerprint: '9'.repeat(40) },
    };
    const localCommitSnap = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'local' as const,
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };
    const worktreeTarget = {
      kind: 'worktree' as const,
      repo_id: 42,
      mapping: 'local:repo',
      head_sha: headSha,
      fingerprint: '9'.repeat(40),
    };
    const localTarget = {
      kind: 'local_commit' as const,
      repo_id: 42,
      head_sha: headSha,
    };
    const worktreeReview: ReviewVersion = {
      revision: 1,
      review: {
        repository: worktreeSnap.repo,
        target: worktreeTarget,
        generation: 'a'.repeat(32),
        url: 'http://localhost/review/owner/repo/compare/main...WORKTREE',
        comments: [
          {
            id: 's1'.padEnd(32, '0'),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: 'Reopened snapshot annotation',
            anchor: {
              snapshot: worktreeSnap,
              file: makeComparison(makeReview(1)).files[0],
              quote: null,
              url: 'http://localhost/review/owner/repo/compare/main...WORKTREE',
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:00:00Z',
            updated_at: '2026-12-11T00:00:00Z',
          },
        ],
        reviewers: {},
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      },
    };
    const localCommitReview: ReviewVersion = {
      revision: 1,
      review: {
        ...worktreeReview.review,
        target: localTarget,
        generation: 'b'.repeat(32),
        comments: [
          {
            ...worktreeReview.review.comments[0],
            id: 's2'.padEnd(32, '0'),
            body: 'Retained local snapshot fallback note',
          },
        ],
      },
    };

    let return410Snapshot = false;
    window.history.replaceState(null, '', '/review/owner/repo/unknown/path');

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        requestedUrls.push(`${method} ${url}`);
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-snap',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.endsWith('/review/api/snapshot') && method === 'POST') {
          const headers = init?.headers as Record<string, string> | undefined;
          expect(headers?.['X-CSRF-Token']).toBe('csrf-snap');
          if (return410Snapshot) {
            return jsonResponse(
              { error: 'snapshot_unavailable', message: 'Pinned local commit missing' },
              410,
            );
          }
          return jsonResponse({
            snapshot: worktreeSnap,
            target: worktreeTarget,
            files: makeComparison(worktreeReview).files,
          });
        }
        if (url.endsWith('/review/api/reviews/open') && method === 'POST') {
          return jsonResponse(worktreeReview);
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(worktreeReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          const gen = url.includes('source=local')
            ? localCommitReview.review.generation
            : worktreeReview.review.generation;
          return jsonResponse({
            revision: 1,
            viewed: { generation: gen, github_user_id: 7, files: {} },
          });
        }
        if (url.includes(`/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(localCommitReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    // Invalid route recovery
    expect(
      await screen.findByRole('heading', { name: /Invalid review URL/i }),
    ).toBeInTheDocument();
    expect(screen.getByText('Unknown review route: /owner/repo/unknown/path')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Back to review home/i }));
    expect(
      await screen.findByRole('heading', { name: /Open a GitHub diff review/i }),
    ).toBeInTheDocument();

    // Valid ?snapshot= worktree reopen uses /api/snapshot + /api/reviews/open (never /api/compare)
    await act(async () => {
      window.history.pushState(
        null,
        '',
        `/review/owner/repo/compare/main...WORKTREE?snapshot=${encodeURIComponent(JSON.stringify(worktreeSnap))}&base_label=main&head_label=WORKTREE`,
      );
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(await screen.findByText('Reopened snapshot annotation')).toBeInTheDocument();
    expect(screen.getByText('Local Worktree')).toBeInTheDocument();
    expect(requestedUrls.some((entry) => entry.includes('/review/api/compare'))).toBe(false);

    // 410 on local_commit ?snapshot= falls back to GET /reviews/42/<headSha>?source=local
    return410Snapshot = true;
    await act(async () => {
      window.history.pushState(
        null,
        '',
        `/review/owner/repo/compare/main...feature%2Flocal?snapshot=${encodeURIComponent(JSON.stringify(localCommitSnap))}`,
      );
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(
      await screen.findByText('Retained local snapshot fallback note'),
    ).toBeInTheDocument();
    expect(
      requestedUrls.some((entry) =>
        entry.endsWith(`GET http://localhost/review/api/reviews/42/${headSha}?source=local`),
      ),
    ).toBe(true);
  });

  it('filters FileTree by path/old_path/viewed state and controls explicit Submit selection', async () => {
    const snap = makeComparison(makeReview(1)).snapshot;
    const fileAlpha = {
      ...makeComparison(makeReview(1)).files[0],
      old_path: 'src/alpha.ts',
      new_path: 'src/alpha.ts',
    };
    const fileBeta = {
      ...fileAlpha,
      old_path: 'src/beta.ts',
      new_path: 'src/beta.ts',
      old_id: '3'.repeat(40),
      new_id: '4'.repeat(40),
    };
    const fileReadme = {
      ...fileAlpha,
      status: 'R',
      old_path: 'old/notes.md',
      new_path: 'docs/readme.md',
      old_id: '5'.repeat(40),
      new_id: '6'.repeat(40),
    };

    const c1: ReviewDoc['comments'][number] = {
      id: 'a1'.padEnd(32, '0'),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'First own comment',
      anchor: {
        snapshot: snap,
        file: fileAlpha,
        quote: null,
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const c2: ReviewDoc['comments'][number] = {
      ...c1,
      id: 'a2'.padEnd(32, '0'),
      body: 'Second own comment',
      anchor: { ...c1.anchor, file: fileBeta },
    };
    const c3: ReviewDoc['comments'][number] = {
      ...c1,
      id: 'b3'.padEnd(32, '0'),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      body: 'Bob third comment',
      anchor: { ...c1.anchor, file: fileReadme },
    };

    let currentReview = makeReview(1, [c1, c2, c3]);
    const comp: ComparisonWithReview = {
      ...makeComparison(currentReview),
      files: [fileAlpha, fileBeta, fileReadme],
      review: currentReview,
    };
    const submitPayloads: { id: string; content_version: number }[][] = [];
    let releaseSecondSubmit!: () => void;
    const secondSubmitGate = new Promise<void>((resolve) => {
      releaseSecondSubmit = resolve;
    });
    let secondSubmitStarted!: () => void;
    const secondSubmitInFlight = new Promise<void>((resolve) => {
      secondSubmitStarted = resolve;
    });

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-filter',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comp);
        }
        if (url.endsWith('/review/api/file')) {
          const parsed = JSON.parse(String(init?.body)) as { file: typeof fileAlpha };
          return jsonResponse({
            file: parsed.file,
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: {
              generation,
              github_user_id: 7,
              files: {
                beta: {
                  base_sha: snap.base_sha,
                  merge_base_sha: snap.merge_base_sha,
                  path: 'src/beta.ts',
                  old_id: fileBeta.old_id,
                  new_id: fileBeta.new_id,
                  viewed: true,
                  collapsed: false,
                },
              },
            },
          } satisfies ViewedVersion);
        }
        if (url.includes('/submit') && method === 'POST') {
          const body = JSON.parse(String(init?.body)) as {
            selected: { id: string; content_version: number }[];
          };
          submitPayloads.push(body.selected);
          if (submitPayloads.length === 2) {
            secondSubmitStarted();
            await secondSubmitGate;
          }
          currentReview = {
            revision: currentReview.revision + 1,
            review: {
              ...currentReview.review,
              reviewers: {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: body.selected,
                },
              },
            },
          };
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    const tree = await screen.findByRole('navigation', { name: /Changed files navigation/i });
    expect(screen.getByLabelText('1 of 3 viewed')).toBeInTheDocument();
    expect(within(tree).getByText('src/alpha.ts')).toBeInTheDocument();
    expect(within(tree).getByText('src/beta.ts')).toBeInTheDocument();
    expect(within(tree).getByText('docs/readme.md')).toBeInTheDocument();

    // Filter by old_path matches renamed file
    const filterInput = screen.getByLabelText(/Filter changed files/i);
    await user.type(filterInput, 'old/notes');
    expect(within(tree).getByText('docs/readme.md')).toBeInTheDocument();
    expect(within(tree).queryByText('src/alpha.ts')).not.toBeInTheDocument();
    expect(within(tree).queryByText('src/beta.ts')).not.toBeInTheDocument();

    // Empty filter state
    await user.clear(filterInput);
    await user.type(filterInput, 'no-such-file');
    expect(within(tree).getByText('No files match current filter.')).toBeInTheDocument();
    await user.clear(filterInput);

    // Hide viewed files filter hides src/beta.ts
    const hideViewed = screen.getByLabelText(/Hide viewed files/i);
    await user.click(hideViewed);
    expect(within(tree).queryByText('src/beta.ts')).not.toBeInTheDocument();
    expect(within(tree).getByText('src/alpha.ts')).toBeInTheDocument();
    await user.click(hideViewed);
    expect(within(tree).getByText('src/beta.ts')).toBeInTheDocument();

    // Selecting file in FileTree sets aria-current="location"
    const readmeBtn = within(tree).getByRole('button', { name: /docs\/readme\.md/i });
    await user.click(readmeBtn);
    expect(readmeBtn).toHaveAttribute('aria-current', 'location');

    // Explicit Submit selection: uncheck c1, submit only c2, then Clear (empty approval), then Select all mine (2)
    const submitBar = screen.getByRole('region', { name: 'Review submission and readiness' });
    expect(
      within(submitBar).queryByRole('link', { name: 'Open pull request' }),
    ).not.toBeInTheDocument();

    const c1Card = screen.getByText('First own comment').closest('article')!;
    const c2Card = screen.getByText('Second own comment').closest('article')!;
    await user.click(within(c1Card).getByLabelText(/Include in Submit/i));

    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await waitFor(() => {
      expect(screen.getByText('Ready (1 selected)')).toBeInTheDocument();
    });
    expect(submitPayloads[0]).toEqual([{ id: c2.id, content_version: 1 }]);
    expect(within(c2Card).getByText('Ready for agent')).toBeInTheDocument();
    expect(within(c1Card).getByText('Saved (not submitted)')).toBeInTheDocument();
    expect(
      within(submitBar).queryByRole('link', { name: 'Open pull request' }),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Clear \(empty approval\)/i }));
    expect(
      within(submitBar).queryByRole('link', { name: 'Open pull request' }),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Submit approval \(0 comments\)/i }));
    await secondSubmitInFlight;
    expect(
      within(submitBar).queryByRole('link', { name: 'Open pull request' }),
    ).not.toBeInTheDocument();

    releaseSecondSubmit();
    await waitFor(() => {
      expect(screen.getByText('Ready (approved, 0 comments)')).toBeInTheDocument();
    });
    expect(submitPayloads[1]).toEqual([]);
    const submitPrLink = within(submitBar).getByRole('link', { name: 'Open pull request' });
    expect(submitPrLink).toHaveAttribute('href', comp.pr.open_url);
    expect(submitPrLink).toHaveAttribute('target', '_blank');
    expect(submitPrLink).toHaveAttribute('rel', 'noopener noreferrer');
    expect(within(submitBar).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-secondary',
    );

    await user.click(screen.getByRole('button', { name: /Select all mine \(2\)/i }));
    await user.click(screen.getByRole('button', { name: /Submit feedback \(2\)/i }));
    await waitFor(() => {
      expect(screen.getByText('Ready (2 selected)')).toBeInTheDocument();
    });
    expect(submitPayloads[2]).toEqual([
      { id: c1.id, content_version: 1 },
      { id: c2.id, content_version: 1 },
    ]);
    expect(
      within(submitBar).queryByRole('link', { name: 'Open pull request' }),
    ).not.toBeInTheDocument();
    expect(within(submitBar).getByRole('button', { name: 'Already ready (2)' })).toHaveClass(
      'rv-btn',
      'rv-btn-primary',
    );
  });

  it('ignores stale same-generation GET rollbacks and recovers when generation changes with old-gen 410 viewed', async () => {
    const newGeneration = 'e'.repeat(32);
    const initialReview = makeReview(2, []);
    const approvedReview: ReviewVersion = {
      revision: 3,
      review: {
        ...initialReview.review,
        reviewers: {
          '7': {
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            selected: [],
          },
        },
      },
    };
    const staleOlderReview = makeReview(1, []);
    const nextGenReview: ReviewVersion = {
      revision: 1,
      review: {
        ...initialReview.review,
        generation: newGeneration,
        comments: [
          {
            id: '7'.repeat(32),
            author: { kind: 'github', github_user_id: 8, login: 'bob' },
            content_version: 1,
            version: 1,
            body: 'Fresh generation feedback',
            anchor: {
              snapshot: makeComparison(initialReview).snapshot,
              file: makeComparison(initialReview).files[0],
              quote: null,
              url: 'http://localhost/review/owner/repo/compare/a...b',
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:05:00Z',
            updated_at: '2026-12-11T00:05:00Z',
          },
        ],
      },
    };

    let reviewFetchPhase: 'stale' | 'newGen' = 'stale';

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-mono',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/submit') && method === 'POST') {
          return jsonResponse(approvedReview);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(reviewFetchPhase === 'stale' ? staleOlderReview : nextGenReview);
        }
        if (url.includes('/viewed')) {
          const parsedUrl = new URL(url);
          const reqGen = parsedUrl.searchParams.get('generation');
          if (reqGen === generation && reviewFetchPhase === 'newGen') {
            return jsonResponse(
              {
                error: 'review_expired',
                message: 'review generation expired; retain editor text and reopen review',
              },
              410,
            );
          }
          if (reqGen === generation && reviewFetchPhase === 'stale') {
            return jsonResponse({
              revision: 0,
              viewed: { generation, github_user_id: 7, files: {} },
              review: staleOlderReview,
            });
          }
          return jsonResponse({
            revision: 1,
            viewed: {
              generation: newGeneration,
              github_user_id: 7,
              files: {
                f1: {
                  base_sha: baseSha,
                  merge_base_sha: mergeBaseSha,
                  path: 'edit.txt',
                  old_id: '1'.repeat(40),
                  new_id: '2'.repeat(40),
                  viewed: true,
                  collapsed: false,
                },
              },
            },
            review: nextGenReview,
          });
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await user.click(await screen.findByRole('button', { name: /Submit approval \(0 comments\)/i }));
    await waitFor(() => {
      expect(screen.getByText(/Ready \(approved, 0 comments\)/i)).toBeInTheDocument();
    });

    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThan(0));
    const sse = MockEventSource.instances[0];

    // Stale lower revision in same generation must NOT roll back approved readiness
    await act(async () => {
      sse.emit('invalidate', { reason: 'review' });
    });
    await waitFor(() => {
      expect(screen.getByText(/Ready \(approved, 0 comments\)/i)).toBeInTheDocument();
    });

    // Generation bump where old-gen GET /viewed returns 410 recovers via new-gen GET /viewed
    reviewFetchPhase = 'newGen';
    await act(async () => {
      sse.emit('invalidate', { reason: 'review' });
    });
    await waitFor(() => {
      expect(screen.getByText('Fresh generation feedback')).toBeInTheDocument();
    });
    expect(screen.getByLabelText('1 of 1 viewed')).toBeInTheDocument();
    expect(screen.queryByText(/review_expired/i)).not.toBeInTheDocument();
  });

  it('serializes concurrent PUT /viewed mutations so rapid Viewed + Collapse toggles use sequential revisions', async () => {
    const initialReview = makeReview(1, []);
    const putRevisions: number[] = [];
    let resolveFirstPut!: (response: Response) => void;
    let putCount = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-viewed',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.includes('/viewed') && method === 'PUT') {
          putCount += 1;
          const body = JSON.parse(String(init?.body)) as {
            expected_revision: number;
            file: { viewed: boolean; collapsed: boolean };
          };
          putRevisions.push(body.expected_revision);
          if (putCount === 1) {
            return new Promise<Response>((resolve) => {
              resolveFirstPut = resolve;
            });
          }
          return jsonResponse({
            revision: body.expected_revision + 1,
            viewed: {
              generation,
              github_user_id: 7,
              files: {
                k1: {
                  base_sha: baseSha,
                  merge_base_sha: mergeBaseSha,
                  path: 'edit.txt',
                  old_id: '1'.repeat(40),
                  new_id: '2'.repeat(40),
                  viewed: body.file.viewed,
                  collapsed: body.file.collapsed,
                },
              },
            },
          } satisfies ViewedVersion);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    const viewedCheckbox = await screen.findByLabelText('Viewed');
    const collapseButton = screen.getByRole('button', { name: 'Collapse edit.txt' });

    await user.click(viewedCheckbox);
    // Second mutation queued while first PUT is still in flight
    await user.click(collapseButton);
    expect(putCount).toBe(1);

    await act(async () => {
      resolveFirstPut(
        jsonResponse({
          revision: 1,
          viewed: {
            generation,
            github_user_id: 7,
            files: {
              k1: {
                base_sha: baseSha,
                merge_base_sha: mergeBaseSha,
                path: 'edit.txt',
                old_id: '1'.repeat(40),
                new_id: '2'.repeat(40),
                viewed: true,
                collapsed: true,
              },
            },
          },
        } satisfies ViewedVersion),
      );
    });

    await waitFor(() => {
      expect(putRevisions).toEqual([0, 1]);
    });
  });

  it('handles redirected logout, 401 logout with active session, 404 ref_unavailable, and Resume session after banner dismissal', async () => {
    const initialReview = makeReview(1, []);
    let logoutBehavior: 'redirect' | 'stale401' | 'ok' = 'redirect';
    let sessionAlive = true;
    let compare404RefUnavailable = false;
    let create401 = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (!sessionAlive) {
            return jsonResponse({ error: 'authentication_required', message: 'Signed out' }, 401);
          }
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-logout-guard',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.endsWith('/review/auth/logout') && method === 'POST') {
          if (logoutBehavior === 'redirect') {
            return new Response(null, {
              status: 302,
              headers: { location: 'https://github.com/login/oauth/authorize' },
            });
          }
          if (logoutBehavior === 'stale401') {
            return jsonResponse({ error: 'authentication_required', message: 'Not cleared' }, 401);
          }
          sessionAlive = false;
          return new Response(null, { status: 204 });
        }
        if (url.includes('/review/api/compare')) {
          if (compare404RefUnavailable) {
            return jsonResponse(
              { error: 'ref_unavailable', message: 'Missing commit ref' },
              404,
            );
          }
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
          });
        }
        if (url.includes('/comments') && method === 'POST' && create401) {
          return jsonResponse(
            { error: 'authentication_required', message: 'Expired' },
            401,
          );
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    await screen.findByText('@alice');

    // Redirected logout preserves sign-out incomplete error & Retry button
    await user.click(screen.getByRole('button', { name: 'Sign out' }));
    await waitFor(() => {
      expect(screen.getByText(/Sign-out incomplete/i)).toBeInTheDocument();
    });
    expect(screen.getAllByRole('button', { name: 'Retry sign out' }).length).toBeGreaterThanOrEqual(
      1,
    );

    // 401 logout when session is still active stays incomplete instead of showing signed-out screen
    logoutBehavior = 'stale401';
    await user.click(screen.getAllByRole('button', { name: 'Retry sign out' })[0]);
    await waitFor(() => {
      expect(screen.getByText(/Sign-out incomplete/i)).toBeInTheDocument();
    });

    // Clean logout succeeds
    logoutBehavior = 'ok';
    await user.click(screen.getAllByRole('button', { name: 'Retry sign out' })[0]);
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /GitHub sign-in required/i })).toBeInTheDocument();
    });

    // Sign back in with draft -> 401 -> _blank Sign in link + single Resume session after dismissing banner
    sessionAlive = true;
    cleanup();
    render(<App />);
    await user.click(await screen.findByRole('button', { name: /Comment on file/i }));
    await user.type(screen.getByLabelText(/File comment on edit\.txt/i), 'Unsaved draft text');
    create401 = true;
    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByText(/session expired or was revoked/i)).toBeInTheDocument();
    });
    // Sign in opens in new tab when drafts exist; banner holds Resume session without duplicating in card
    const signInLinks = screen.getAllByRole('link', { name: /Sign in with GitHub/i });
    expect(signInLinks.some((link) => link.getAttribute('target') === '_blank')).toBe(true);
    expect(screen.getAllByRole('button', { name: /Resume session/i })).toHaveLength(1);

    // Dismissing banner reveals Resume session in center card
    await user.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(screen.getAllByRole('button', { name: /Resume session/i })).toHaveLength(1);

    // 404 ref_unavailable transitions to Access denied without duplicate authBanner
    cleanup();
    create401 = false;
    compare404RefUnavailable = true;
    render(<App />);
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Access denied/i })).toBeInTheDocument();
    });
    expect(screen.getByText(/Missing commit ref/i)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Dismiss' })).not.toBeInTheDocument();
  });

  it('skips redundant GET pairs only on matching complete reconcile/initial tuples, uses single viewed GET when review is present, retries after 503, and always rereads on forced hints or reconnect/visibility', async () => {
    let currentReview = makeReview(1, []);
    const currentViewed: ViewedVersion = {
      revision: 0,
      viewed: { generation, github_user_id: 7, files: {} },
    };
    let reviewGetCount = 0;
    let viewedGetCount = 0;
    let failNextViewedGet = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-sse-idle',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(currentReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewGetCount += 1;
          return jsonResponse(currentReview);
        }
        if (url.includes('/viewed') && method === 'GET') {
          viewedGetCount += 1;
          if (failNextViewedGet) {
            failNextViewedGet = false;
            return jsonResponse({ error: 'unavailable', message: 'NATS 503' }, 503);
          }
          return jsonResponse({ ...currentViewed, review: currentReview });
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);
    await screen.findByText('@alice');
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    await waitFor(() => expect(viewedGetCount).toBe(1));
    const sse = MockEventSource.instances[0];
    const baselineReviewGets = reviewGetCount; // 0 (initial load came via compare)
    const baselineViewedGets = viewedGetCount; // 1

    // 1. Matching initial + multiple matching idle reconcile ticks (with viewed_revision: 0) produce ZERO GETs
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'initial',
        generation,
        review_revision: 1,
        viewed_revision: 0,
      });
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 1,
        viewed_revision: 0,
      });
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 1,
        viewed_revision: 0,
      });
    });
    expect(reviewGetCount).toBe(baselineReviewGets);
    expect(viewedGetCount).toBe(baselineViewedGets);

    // 2. Incomplete / malformed reconcile tuple (missing viewed_revision) forces single viewed GET (no getReview)
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 1,
      });
    });
    await waitFor(() => expect(viewedGetCount).toBe(baselineViewedGets + 1));
    expect(reviewGetCount).toBe(baselineReviewGets);

    // 3. Missed revision advertised by reconcile forces single viewed GET & applies new review+viewed state, then next matching reconcile skips
    currentReview = makeReview(2, [
      {
        id: '8'.repeat(32),
        author: { kind: 'github', github_user_id: 8, login: 'bob' },
        content_version: 1,
        version: 1,
        body: 'Missed revision caught by reconcile',
        anchor: {
          snapshot: makeComparison(currentReview).snapshot,
          file: makeComparison(currentReview).files[0],
          quote: null,
          url: 'http://localhost/review/owner/repo/compare/a...b',
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:02:00Z',
        updated_at: '2026-12-11T00:02:00Z',
      },
    ]);
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });
    await waitFor(() => {
      expect(screen.getByText('Missed revision caught by reconcile')).toBeInTheDocument();
    });
    const afterCatchupViewedGets = viewedGetCount;
    expect(reviewGetCount).toBe(baselineReviewGets);

    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });
    expect(reviewGetCount).toBe(baselineReviewGets);
    expect(viewedGetCount).toBe(afterCatchupViewedGets);

    // 4. Forced hints ('review', 'resync') ALWAYS reread; transient 503 forces retry on next matching reconcile
    failNextViewedGet = true;
    await act(async () => {
      sse.emit('invalidate', { reason: 'review' });
    });
    await waitFor(() => expect(viewedGetCount).toBe(afterCatchupViewedGets + 1));
    // The failed viewed read still checks the review for a successor generation. The
    // generation is unchanged, so the 503 surfaces and the refetch counts as failed.
    await waitFor(() => expect(reviewGetCount).toBe(baselineReviewGets + 1));
    const afterFailureReviewGets = reviewGetCount;

    // Next reconcile has the same tuple (2, 0) but MUST NOT skip because prior refetch failed with 503
    currentReview = makeReview(2, [
      ...currentReview.review.comments,
    ]);
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });
    await waitFor(() => expect(viewedGetCount).toBe(afterCatchupViewedGets + 2));
    expect(reviewGetCount).toBe(afterFailureReviewGets);

    // Forced resync + tab visibility resume also always reread via single viewed GET
    await act(async () => {
      sse.emit('invalidate', { reason: 'resync' });
    });
    await waitFor(() => expect(viewedGetCount).toBe(afterCatchupViewedGets + 3));
    expect(reviewGetCount).toBe(afterFailureReviewGets);

    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      value: 'visible',
    });
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
    });
    await waitFor(() => expect(viewedGetCount).toBe(afterCatchupViewedGets + 4));
    expect(reviewGetCount).toBe(afterFailureReviewGets);

    // SSE onerror triggers reconnect & unconditional refetch once backoff fires
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await act(async () => {
        sse.onerror?.();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1100);
      });
      await waitFor(() => expect(viewedGetCount).toBe(afterCatchupViewedGets + 5));
      expect(reviewGetCount).toBe(afterFailureReviewGets);
      expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('retains original content_version fence across SSE update during open edit and requires explicit reconciliation', async () => {
    const aliceComment: ReviewDoc['comments'][number] = {
      id: '9'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Original v1',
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
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    let currentReview = makeReview(1, [aliceComment]);
    const emptyViewed: ViewedVersion = {
      revision: 0,
      viewed: { generation, github_user_id: 7, files: {} },
    };
    const fileContent: FileContent = {
      file: aliceComment.anchor.file!,
      old_content: 'a\n',
      new_content: 'b\n',
      patch: null,
      placeholder: null,
    };

    let reviewGetCount = 0;
    const patchRequests: { content_version: number; body: string }[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-stale-editor',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(fileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse(emptyViewed);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewGetCount += 1;
          return jsonResponse(currentReview);
        }
        if (url.endsWith(`/comments/${aliceComment.id}`) && method === 'PATCH') {
          const payload = JSON.parse(String(init?.body)) as {
            content_version: number;
            body: string;
          };
          patchRequests.push(payload);
          const live = currentReview.review.comments.find((c) => c.id === aliceComment.id)!;
          // Simulate backend CAS (reviews/mutation.rs:64-74)
          if (payload.content_version !== live.content_version) {
            return jsonResponse(
              {
                error: 'review_conflict',
                message: `stale content_version ${payload.content_version}; latest is ${live.content_version}`,
              },
              409,
            );
          }
          currentReview = {
            revision: currentReview.revision + 1,
            review: {
              ...currentReview.review,
              comments: currentReview.review.comments.map((c) =>
                c.id === aliceComment.id
                  ? {
                      ...c,
                      content_version: c.content_version + 1,
                      version: c.version + 1,
                      body: payload.body,
                    }
                  : c,
              ),
            },
          };
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Original v1')).toBeInTheDocument();
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    const sse = MockEventSource.instances[0];

    // 1. Device A opens edit on v1 and edits locally
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    const editBox = screen.getByLabelText('Edit comment');
    await user.clear(editBox);
    await user.type(editBox, 'Device A draft');

    // 2. Device B saves v2 on server and SSE invalidates Device A
    currentReview = makeReview(2, [
      {
        ...aliceComment,
        content_version: 2,
        version: 2,
        body: 'Device B accepted v2',
      },
    ]);
    const getsBeforeSse = reviewGetCount;
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'review_changed',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });
    await waitFor(() => expect(reviewGetCount).toBe(getsBeforeSse + 1));
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Device A draft');

    // 3. Device A clicks Save edit -> MUST send original content_version: 1 and hit 409, never overwrite v2!
    await user.click(screen.getByRole('button', { name: 'Save edit' }));
    await waitFor(() => {
      expect(patchRequests).toHaveLength(1);
    });
    expect(patchRequests[0]).toEqual({
      generation,
      content_version: 1,
      body: 'Device A draft',
    });
    expect(currentReview.review.comments[0].body).toBe('Device B accepted v2');
    expect(currentReview.review.comments[0].content_version).toBe(2);
    await waitFor(() => {
      expect(screen.getByText(/stale content_version 1; latest is 2/i)).toBeInTheDocument();
    });
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Device A draft');
    expect(screen.getByText('Device B accepted v2')).toBeInTheDocument();

    // 4. Explicit reconciliation: rebase onto v2 while preserving draft text, then Save succeeds as v3
    await user.click(screen.getByRole('button', { name: /Keep my draft.*v2/i }));
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Device A draft');
    await user.type(screen.getByLabelText('Edit comment'), ' (merged)');
    await user.click(screen.getByRole('button', { name: 'Save edit' }));

    await waitFor(() => {
      expect(patchRequests).toHaveLength(2);
    });
    expect(patchRequests[1]).toEqual({
      generation,
      content_version: 2,
      body: 'Device A draft (merged)',
    });
    expect(await screen.findByText('Device A draft (merged)')).toBeInTheDocument();

    // 5. Normal conflict-free edit remains usable (v3 -> v4)
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    const editBox3 = screen.getByLabelText('Edit comment');
    expect(editBox3).toHaveValue('Device A draft (merged)');
    await user.clear(editBox3);
    await user.type(editBox3, 'Normal follow-up v4');
    await user.click(screen.getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchRequests).toHaveLength(3));
    expect(patchRequests[2]).toEqual({
      generation,
      content_version: 3,
      body: 'Normal follow-up v4',
    });
    expect(await screen.findByText('Normal follow-up v4')).toBeInTheDocument();

    // 6. Explicit reconciliation via "Use latest saved text" (open v4 -> SSE v5 -> Use latest -> edit -> Save v6)
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    await user.clear(screen.getByLabelText('Edit comment'));
    await user.type(screen.getByLabelText('Edit comment'), 'Discarded local edit');
    currentReview = makeReview(5, [
      {
        ...aliceComment,
        content_version: 5,
        version: 5,
        body: 'Device B accepted v5',
      },
    ]);
    const getsBeforeSecondSse = reviewGetCount;
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'review_changed',
        generation,
        review_revision: 5,
        viewed_revision: 0,
      });
    });
    await waitFor(() => expect(reviewGetCount).toBe(getsBeforeSecondSse + 1));
    await user.click(screen.getByRole('button', { name: 'Use latest saved text' }));
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Device B accepted v5');
    await user.type(screen.getByLabelText('Edit comment'), ' + ack');
    await user.click(screen.getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchRequests).toHaveLength(4));
    expect(patchRequests[3]).toEqual({
      generation,
      content_version: 5,
      body: 'Device B accepted v5 + ack',
    });
    expect(await screen.findByText('Device B accepted v5 + ack')).toBeInTheDocument();

    // 7. Cancel clears stale baseline so reopening after SSE adopts fresh version (open v6 -> SSE v7 -> Cancel -> Edit -> Save)
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    currentReview = makeReview(7, [
      {
        ...aliceComment,
        content_version: 7,
        version: 7,
        body: 'Device B accepted v7',
      },
    ]);
    const getsBeforeThirdSse = reviewGetCount;
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'review_changed',
        generation,
        review_revision: 7,
        viewed_revision: 0,
      });
    });
    await waitFor(() => expect(reviewGetCount).toBe(getsBeforeThirdSse + 1));
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    expect(screen.getByLabelText('Edit comment')).toHaveValue('Device B accepted v7');
    await user.clear(screen.getByLabelText('Edit comment'));
    await user.type(screen.getByLabelText('Edit comment'), 'Clean edit after cancel');
    await user.click(screen.getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchRequests).toHaveLength(5));
    expect(patchRequests[4]).toEqual({
      generation,
      content_version: 7,
      body: 'Clean edit after cancel',
    });
    expect(await screen.findByText('Clean edit after cancel')).toBeInTheDocument();
  });

  it('fences two-step Delete confirmation across SSE updates and preserves edit baseline across 401 same-actor resume', async () => {
    const retainedComment: ReviewDoc['comments'][number] = {
      id: 'a'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Retained comment v1',
      anchor: {
        snapshot: {
          repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
          source: 'github',
          base_sha: 'f'.repeat(40),
          head_sha: headSha,
          merge_base_sha: mergeBaseSha,
          worktree: null,
        },
        file: {
          status: 'M',
          old_path: 'other.txt',
          new_path: 'other.txt',
          old_id: '3'.repeat(40),
          new_id: '4'.repeat(40),
          old_mode: '100644',
          new_mode: '100644',
          additions: 1,
          deletions: 1,
          binary: false,
          large: false,
        },
        quote: null,
        url: 'http://localhost/review/owner/repo/compare/f...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const deleteComment: ReviewDoc['comments'][number] = {
      ...retainedComment,
      id: 'b'.repeat(32),
      body: 'Deletable comment v1',
    };

    let currentReview = makeReview(1, [retainedComment, deleteComment]);
    const emptyViewed: ViewedVersion = {
      revision: 0,
      viewed: { generation, github_user_id: 7, files: {} },
    };
    const fileContent: FileContent = {
      file: makeComparison(currentReview).files[0],
      old_content: 'a\n',
      new_content: 'b\n',
      patch: null,
      placeholder: null,
    };

    let reviewGetCount = 0;
    let sessionRevoked = false;
    const patchVersions: number[] = [];
    const deleteVersions: number[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          if (sessionRevoked) {
            return jsonResponse(
              { error: 'authentication_required', message: 'Sign in required' },
              401,
            );
          }
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-resume-baseline',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          if (sessionRevoked) {
            return jsonResponse(
              { error: 'authentication_required', message: 'Session expired' },
              401,
            );
          }
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse(fileContent);
        }
        if (url.includes('/viewed')) {
          return jsonResponse(emptyViewed);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewGetCount += 1;
          return jsonResponse(currentReview);
        }
        if (url.includes('/comments/') && method === 'PATCH') {
          if (sessionRevoked) {
            return jsonResponse(
              { error: 'authentication_required', message: 'Session expired' },
              401,
            );
          }
          const payload = JSON.parse(String(init?.body)) as {
            content_version: number;
            body: string;
          };
          patchVersions.push(payload.content_version);
          const id = url.split('/comments/')[1];
          const live = currentReview.review.comments.find((c) => c.id === id)!;
          if (payload.content_version !== live.content_version) {
            return jsonResponse(
              {
                error: 'review_conflict',
                message: `stale content_version ${payload.content_version}; latest is ${live.content_version}`,
              },
              409,
            );
          }
          currentReview = {
            revision: currentReview.revision + 1,
            review: {
              ...currentReview.review,
              comments: currentReview.review.comments.map((c) =>
                c.id === id
                  ? {
                      ...c,
                      content_version: c.content_version + 1,
                      version: c.version + 1,
                      body: payload.body,
                    }
                  : c,
              ),
            },
          };
          return jsonResponse(currentReview);
        }
        if (url.includes('/comments/') && method === 'DELETE') {
          const payload = JSON.parse(String(init?.body)) as { content_version: number };
          deleteVersions.push(payload.content_version);
          const id = url.split('/comments/')[1];
          const live = currentReview.review.comments.find((c) => c.id === id)!;
          if (payload.content_version !== live.content_version) {
            return jsonResponse(
              {
                error: 'review_conflict',
                message: `stale delete content_version ${payload.content_version}; latest is ${live.content_version}`,
              },
              409,
            );
          }
          currentReview = {
            revision: currentReview.revision + 1,
            review: {
              ...currentReview.review,
              comments: currentReview.review.comments.filter((c) => c.id !== id),
            },
          };
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    const retainedArticle = (await screen.findByText('Retained comment v1')).closest('article')!;
    const deleteArticle = screen.getByText('Deletable comment v1').closest('article')!;
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    const sse = MockEventSource.instances[0];

    // 1. Open Delete confirmation on v1, then SSE delivers v2 -> Confirm delete checks v1 and hits 409
    await user.click(within(deleteArticle).getByRole('button', { name: 'Delete' }));
    currentReview = makeReview(2, [
      retainedComment,
      { ...deleteComment, content_version: 2, version: 2, body: 'Deletable comment v2' },
    ]);
    const getsBeforeDeleteSse = reviewGetCount;
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'review_changed',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });
    await waitFor(() => expect(reviewGetCount).toBe(getsBeforeDeleteSse + 1));
    expect(within(deleteArticle).getByText(/Updated to v2/i)).toBeInTheDocument();

    await user.click(within(deleteArticle).getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => expect(deleteVersions).toEqual([1]));
    expect(
      await within(deleteArticle).findByText(/stale delete content_version 1; latest is 2/i),
    ).toBeInTheDocument();
    expect(screen.getByText('Deletable comment v2')).toBeInTheDocument();

    // Confirming fresh Delete on v2 succeeds
    await user.click(within(deleteArticle).getByRole('button', { name: 'Delete' }));
    await user.click(within(deleteArticle).getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => expect(deleteVersions).toEqual([1, 2]));
    await waitFor(() => {
      expect(screen.queryByText('Deletable comment v2')).not.toBeInTheDocument();
    });

    // 2. Open Edit on retained comment v1, expire session (401), same-actor Resume loads v2 -> baseline v1 stays pinned!
    await user.click(within(retainedArticle).getByRole('button', { name: 'Edit' }));
    await user.clear(within(retainedArticle).getByLabelText('Edit comment'));
    await user.type(within(retainedArticle).getByLabelText('Edit comment'), 'Offline v1 draft');

    sessionRevoked = true;
    await user.click(within(retainedArticle).getByRole('button', { name: 'Save edit' }));
    expect(
      await screen.findByRole('button', { name: /Resume session/i }),
    ).toBeInTheDocument();

    sessionRevoked = false;
    currentReview = makeReview(4, [
      { ...retainedComment, content_version: 2, version: 2, body: 'Server updated while offline v2' },
    ]);
    await user.click(screen.getByRole('button', { name: /Resume session/i }));

    const resumedArticle = (await screen.findByDisplayValue('Offline v1 draft')).closest(
      'article',
    )!;
    expect(
      within(resumedArticle).getByText(/Concurrent edit detected \(editing v1, latest is v2\)/i),
    ).toBeInTheDocument();
    await user.click(within(resumedArticle).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchVersions).toEqual([1]));
    expect(
      await within(resumedArticle).findByText(/stale content_version 1; latest is 2/i),
    ).toBeInTheDocument();
    await user.click(within(resumedArticle).getByRole('button', { name: /Keep my draft.*v2/i }));
    await user.click(within(resumedArticle).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchVersions).toEqual([1, 2]));
    expect(await screen.findByText('Offline v1 draft')).toBeInTheDocument();
  });

  it('falls back to getReview during reconcile refetch when viewed response omits review', async () => {
    let currentReview = makeReview(1, []);
    let reviewGetCount = 0;
    let viewedGetCount = 0;
    const viewedByGeneration: Record<string, ViewedState> = {};

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-fallback',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(currentReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewGetCount += 1;
          return jsonResponse(currentReview);
        }
        if (url.includes('/viewed') && method === 'GET') {
          viewedGetCount += 1;
          // Legacy server shape without `review` field
          return jsonResponse({
            revision: 0,
            viewed: viewedForRequest(url, viewedByGeneration),
          } satisfies ViewedVersion);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);
    await screen.findByText('@alice');
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    await waitFor(() => expect(viewedGetCount).toBe(1));
    expect(reviewGetCount).toBe(0);

    currentReview = makeReview(2, [
      {
        id: 'a'.repeat(32),
        author: { kind: 'github', github_user_id: 8, login: 'bob' },
        content_version: 1,
        version: 1,
        body: 'Fallback getReview comment',
        anchor: {
          snapshot: makeComparison(currentReview).snapshot,
          file: makeComparison(currentReview).files[0],
          quote: null,
          url: 'http://localhost/review/owner/repo/compare/a...b',
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:02:00Z',
        updated_at: '2026-12-11T00:02:00Z',
      },
    ]);

    const sse = MockEventSource.instances[0];
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });

    await waitFor(() => {
      expect(screen.getByText('Fallback getReview comment')).toBeInTheDocument();
    });
    expect(viewedGetCount).toBe(2);
    expect(reviewGetCount).toBe(1);

    // Also cover the generation-change sub-branch when legacy getViewed omits `review`.
    const nextGen = 'h'.repeat(32);
    const rotatedComment = {
      id: 'b'.repeat(32),
      author: { kind: 'github' as const, github_user_id: 8, login: 'bob' },
      content_version: 1,
      version: 1,
      body: 'Generation-rotated fallback comment',
      anchor: {
        snapshot: makeComparison(currentReview).snapshot,
        file: makeComparison(currentReview).files[0],
        quote: null,
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:03:00Z',
      updated_at: '2026-12-11T00:03:00Z',
    };
    currentReview = {
      ...makeReview(1, [rotatedComment]),
      review: {
        ...makeReview(1, []).review,
        generation: nextGen,
        comments: [rotatedComment],
      },
    };

    // The successor generation has its own viewed state; the client must read and apply it.
    const rotatedFile = makeComparison(currentReview).files[0];
    const rotatedSnapshot = makeComparison(currentReview).snapshot;
    viewedByGeneration[nextGen] = {
      generation: nextGen,
      github_user_id: 7,
      files: {
        k1: {
          base_sha: rotatedSnapshot.base_sha,
          merge_base_sha: rotatedSnapshot.merge_base_sha,
          path: rotatedFile.new_path ?? rotatedFile.old_path ?? '',
          old_id: rotatedFile.old_id,
          new_id: rotatedFile.new_id,
          viewed: true,
          collapsed: false,
        },
      },
    };
    expect(screen.getByRole('checkbox', { name: 'Viewed' })).not.toBeChecked();

    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation: nextGen,
        review_revision: 1,
        viewed_revision: 0,
      });
    });

    await waitFor(() => {
      expect(screen.getByText('Generation-rotated fallback comment')).toBeInTheDocument();
    });
    expect(viewedGetCount).toBe(4);
    expect(reviewGetCount).toBe(2);
    await waitFor(() =>
      expect(screen.getByRole('checkbox', { name: 'Viewed' })).toBeChecked(),
    );
  });

  it('enters cooldown on viewed 429 during reconcile refetch without issuing a fallback getReview', async () => {
    const initialReview = makeReview(1, []);
    let reviewGetCount = 0;
    let viewedGetCount = 0;
    let throttleNextViewedGet = false;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-429-refetch',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(initialReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(initialReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewGetCount += 1;
          return jsonResponse(initialReview);
        }
        if (url.includes('/viewed') && method === 'GET') {
          viewedGetCount += 1;
          if (throttleNextViewedGet) {
            return new Response(
              JSON.stringify({
                error: 'github_rate_limited',
                message: 'Rate limited during viewed reconcile',
                retry_after_seconds: 12,
              }),
              {
                status: 429,
                headers: {
                  'content-type': 'application/json',
                  'Retry-After': '12',
                },
              },
            );
          }
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review: initialReview,
          } satisfies ViewedVersion);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);
    await screen.findByText('@alice');
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    await waitFor(() => expect(viewedGetCount).toBe(1));
    expect(reviewGetCount).toBe(0);

    throttleNextViewedGet = true;
    const sse = MockEventSource.instances[0];
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'reconcile',
        generation,
        review_revision: 2,
        viewed_revision: 0,
      });
    });

    await waitFor(() => {
      expect(screen.getByText(/Rate limited during viewed reconcile/i)).toBeInTheDocument();
    });
    expect(viewedGetCount).toBe(2);
    expect(reviewGetCount).toBe(0);
  });

  it('still discovers a successor generation when the old generation viewed read fails transiently', async () => {
    const nextGen = 'h'.repeat(32);
    let currentReview = makeReview(1, []);
    let reviewGetCount = 0;
    let viewedGetCount = 0;
    const viewedByGeneration: Record<string, ViewedState> = {};

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: true,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-viewed-503',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: makeComparison(currentReview).files[0],
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          reviewGetCount += 1;
          return jsonResponse(currentReview);
        }
        if (url.includes('/viewed') && method === 'GET') {
          viewedGetCount += 1;
          const viewed = viewedForRequest(url, viewedByGeneration);
          // After load, the old generation's viewed read keeps failing with a 503.
          if (viewedGetCount > 1 && viewed.generation === generation) {
            return jsonResponse({ error: 'unavailable', message: 'Viewed store unavailable' }, 503);
          }
          return jsonResponse({ revision: 0, viewed } satisfies ViewedVersion);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    render(<App />);
    await screen.findByText('@alice');
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    await waitFor(() => expect(viewedGetCount).toBe(1));

    const rotatedComment = {
      id: 'c'.repeat(32),
      author: { kind: 'github' as const, github_user_id: 8, login: 'bob' },
      content_version: 1,
      version: 1,
      body: 'Successor generation comment',
      anchor: {
        snapshot: makeComparison(currentReview).snapshot,
        file: makeComparison(currentReview).files[0],
        quote: null,
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:03:00Z',
      updated_at: '2026-12-11T00:03:00Z',
    };
    currentReview = {
      ...makeReview(1, [rotatedComment]),
      review: {
        ...makeReview(1, []).review,
        generation: nextGen,
        comments: [rotatedComment],
      },
    };
    const file = makeComparison(currentReview).files[0];
    const snapshot = makeComparison(currentReview).snapshot;
    viewedByGeneration[nextGen] = {
      generation: nextGen,
      github_user_id: 7,
      files: {
        k1: {
          base_sha: snapshot.base_sha,
          merge_base_sha: snapshot.merge_base_sha,
          path: file.new_path ?? file.old_path ?? '',
          old_id: file.old_id,
          new_id: file.new_id,
          viewed: true,
          collapsed: false,
        },
      },
    };

    await act(async () => {
      MockEventSource.instances[0].emit('invalidate', {
        reason: 'reconcile',
        generation: nextGen,
        review_revision: 1,
        viewed_revision: 0,
      });
    });

    await waitFor(() => {
      expect(screen.getByText('Successor generation comment')).toBeInTheDocument();
    });
    await waitFor(() =>
      expect(screen.getByRole('checkbox', { name: 'Viewed' })).toBeChecked(),
    );
    // Old-generation viewed (503), review, then the successor's viewed state.
    expect(viewedGetCount).toBe(3);
    expect(reviewGetCount).toBe(1);
    expect(screen.queryByText(/Viewed store unavailable/)).not.toBeInTheDocument();
  });

  it.each([
    { status: 401, code: 'unauthenticated' },
    { status: 403, code: 'repository_forbidden' },
    { status: 404, code: 'ref_unavailable' },
  ])(
    'stops reconcile on viewed $status $code without a fallback getReview',
    async ({ status, code }) => {
      const initialReview = makeReview(1, []);
      let reviewGetCount = 0;
      let viewedGetCount = 0;
      let failNextViewedGet = false;

      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          const method = init?.method ?? 'GET';
          if (url.endsWith('/review/api/config')) {
            return jsonResponse({
              public_base: 'http://localhost/review/',
              api_base: 'http://localhost/review/api/',
              auth_required: true,
            });
          }
          if (url.endsWith('/review/api/auth/session')) {
            return jsonResponse({
              actor: { github_user_id: 7, login: 'alice' },
              csrf_token: 'csrf-terminal-viewed',
              expires_at: '2026-12-18T00:00:00Z',
            });
          }
          if (url.includes('/review/api/compare')) {
            return jsonResponse(makeComparison(initialReview));
          }
          if (url.endsWith('/review/api/file')) {
            return jsonResponse({
              file: makeComparison(initialReview).files[0],
              old_content: 'a\n',
              new_content: 'b\n',
              patch: null,
              placeholder: null,
            } satisfies FileContent);
          }
          if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
            reviewGetCount += 1;
            return jsonResponse(initialReview);
          }
          if (url.includes('/viewed') && method === 'GET') {
            viewedGetCount += 1;
            if (failNextViewedGet) {
              failNextViewedGet = false;
              return jsonResponse({ error: code, message: `Viewed read ${status}` }, status);
            }
            return jsonResponse({
              revision: 0,
              viewed: { generation, github_user_id: 7, files: {} },
              review: initialReview,
            } satisfies ViewedVersion);
          }
          return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
        }),
      );

      render(<App />);
      await screen.findByText('@alice');
      await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
      await waitFor(() => expect(viewedGetCount).toBe(1));

      failNextViewedGet = true;
      await act(async () => {
        MockEventSource.instances[0].emit('invalidate', {
          reason: 'reconcile',
          generation,
          review_revision: 2,
          viewed_revision: 0,
        });
      });
      await waitFor(() => expect(viewedGetCount).toBe(2));
      // Give a fallback review read the chance to be issued before asserting it wasn't.
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20));
      });
      expect(reviewGetCount).toBe(0);
    },
  );

  it('surfaces visible confirmation against actual applied SSE state when 409 conflict GET returns stale revision, and errors on non-confirmable outcomes', async () => {
    const aliceComment: ReviewDoc['comments'][number] = {
      id: '1'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Existing comment',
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
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    const rev1 = makeReview(1, [aliceComment]);
    const rev2Stale = makeReview(2, [aliceComment]);
    const rev3Sse = makeReview(3, [aliceComment]);
    const rev6Accepted = makeReview(6, [aliceComment]);
    const rev7OtherGen: ReviewVersion = {
      revision: 7,
      review: { ...rev1.review, generation: 'e'.repeat(32) },
    };

    let currentViewedReview = rev1;
    let viewedGetCount = 0;
    let conflictGetDeferred: { resolve: (res: Response) => void } | null = null;
    let holdConflictGet = true;
    let nextConflictGetResponse: Response | null = null;
    const submitPayloads: Array<{
      generation: string;
      expected_revision: number;
      selected: Array<{ id: string; content_version: number }>;
    }> = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-race-test',
            expires_at: '2030-01-01T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(rev1));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: aliceComment.anchor.file!,
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          viewedGetCount += 1;
          return jsonResponse({
            revision: 0,
            viewed: { generation: currentViewedReview.review.generation, github_user_id: 7, files: {} },
            review: currentViewedReview,
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          if (holdConflictGet) {
            return await new Promise<Response>((resolve) => {
              conflictGetDeferred = { resolve };
            });
          }
          return nextConflictGetResponse ?? jsonResponse(rev6Accepted);
        }
        if (url.includes('/submit') && method === 'POST') {
          const body = JSON.parse(String(init?.body)) as {
            generation: string;
            expected_revision: number;
            selected: Array<{ id: string; content_version: number }>;
          };
          submitPayloads.push(body);
          if (body.expected_revision === 1 || body.expected_revision === 4 || body.expected_revision === 6) {
            return jsonResponse(
              { error: 'review_conflict', message: `Stale submit rev ${body.expected_revision}` },
              409,
            );
          }
          return jsonResponse({
            ...rev3Sse,
            revision: body.expected_revision + 1,
            review: {
              ...rev3Sse.review,
              generation: body.generation,
              reviewers: {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: [{ id: aliceComment.id, content_version: 1 }],
                },
              },
            },
          });
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText('Existing comment');
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));

    // 1. Submit at rev 1 -> 409 -> conflict GET held open while SSE applies (gen1, rev 3)
    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await waitFor(() => expect(conflictGetDeferred).not.toBeNull());

    currentViewedReview = rev3Sse;
    const viewedBeforeSse = viewedGetCount;
    await act(async () => {
      MockEventSource.instances[0].emit('invalidate', {
        reason: 'review',
        generation,
        review_revision: 3,
      });
    });
    await waitFor(() => {
      expect(viewedGetCount).toBe(viewedBeforeSse + 1);
    });
    expect(screen.getByRole('button', { name: 'Submitting...' })).toBeDisabled();

    // Stale conflict GET resolves with rev 2 (rejected by applyReviewState):
    // UI must show visible confirmation bound to actual applied rev 3 (not hidden rev 2).
    await act(async () => {
      conflictGetDeferred!.resolve(jsonResponse(rev2Stale));
      await Promise.resolve();
    });
    expect(
      await screen.findByText(/Submit conflict detected \(revision 1 → 3\)/i),
    ).toBeInTheDocument();
    const confirmBtn = screen.getByRole('button', { name: /Confirm Submit feedback \(1\)/i });
    expect(confirmBtn).toBeEnabled();
    await user.click(confirmBtn);
    await waitFor(() => {
      expect(screen.getByText(/Ready \(1 selected\)/i)).toBeInTheDocument();
    });
    expect(submitPayloads).toEqual([
      {
        generation,
        expected_revision: 1,
        selected: [{ id: aliceComment.id, content_version: 1 }],
      },
      {
        generation,
        expected_revision: 3,
        selected: [{ id: aliceComment.id, content_version: 1 }],
      },
    ]);

    // 2. Accepted GET at rev 6 after SSE rev 4 still shows normal confirmation (4 → 6)
    currentViewedReview = makeReview(4, [aliceComment]);
    const viewedBeforeStep2 = viewedGetCount;
    await act(async () => {
      MockEventSource.instances[0].emit('invalidate', {
        reason: 'review',
        generation,
        review_revision: 4,
      });
    });
    await waitFor(() => {
      expect(viewedGetCount).toBe(viewedBeforeStep2 + 1);
    });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /Submit feedback \(1\)/i })).toBeEnabled();
    });
    holdConflictGet = false;
    nextConflictGetResponse = jsonResponse(rev6Accepted);
    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    expect(
      await screen.findByText(/Submit conflict detected \(revision 4 → 6\)/i),
    ).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Cancel' }));

    // 3. Generation change on 409 GET clears confirmation and renders a visible error
    nextConflictGetResponse = jsonResponse(rev7OtherGen);
    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    expect(await screen.findByText('Stale submit rev 6')).toBeInTheDocument();
    expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
  });

  it('retains visible submit rejection notice when a newer SSE read invalidates active Confirm while preserving reverse-order protection and fresh submit recovery', async () => {
    const aliceComment: ReviewDoc['comments'][number] = {
      id: '2'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Existing comment',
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
        url: 'http://localhost/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    const gen2 = 'f'.repeat(32);
    const makeReviewWithGen = (rev: number, gen: string, ready = false): ReviewVersion => {
      const base = makeReview(rev, [aliceComment]);
      return {
        ...base,
        review: {
          ...base.review,
          generation: gen,
          reviewers: ready
            ? {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: [{ id: aliceComment.id, content_version: 1 }],
                },
              }
            : {},
        },
      };
    };

    const rev1 = makeReviewWithGen(1, generation);
    const rev2 = makeReviewWithGen(2, generation);
    const rev3 = makeReviewWithGen(3, generation);
    const rev4 = makeReviewWithGen(4, generation, true);
    const rev5 = makeReviewWithGen(5, generation, true);
    const gen2Rev1 = makeReviewWithGen(1, gen2, false);

    let currentReview = rev1;
    let conflictGetResponse = rev2;
    let viewedGetCount = 0;
    const submitPayloads: Array<{ generation: string; expected_revision: number }> = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/review/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/review/',
            api_base: 'http://localhost/review/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/review/api/auth/session')) {
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-sse-notice-test',
            expires_at: '2030-01-01T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(makeComparison(rev1));
        }
        if (url.endsWith('/review/api/file')) {
          return jsonResponse({
            file: aliceComment.anchor.file!,
            old_content: 'a\n',
            new_content: 'b\n',
            patch: null,
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          viewedGetCount += 1;
          return jsonResponse({
            revision: 0,
            viewed: { generation: currentReview.review.generation, github_user_id: 7, files: {} },
            review: currentReview,
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}`) && method === 'GET') {
          return jsonResponse(conflictGetResponse);
        }
        if (url.includes('/submit') && method === 'POST') {
          const body = JSON.parse(String(init?.body)) as {
            generation: string;
            expected_revision: number;
          };
          submitPayloads.push({
            generation: body.generation,
            expected_revision: body.expected_revision,
          });
          if (
            body.generation === generation &&
            (body.expected_revision === 1 || body.expected_revision === 4)
          ) {
            return jsonResponse(
              { error: 'review_conflict', message: `Stale submit rev ${body.expected_revision}` },
              409,
            );
          }
          return jsonResponse(makeReviewWithGen(body.expected_revision + 1, body.generation, true));
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText('Existing comment');
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));

    // 1. Submit at rev 1 -> 409 -> conflict GET applies rev 2 and shows Confirm
    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    expect(
      await screen.findByText(/Submit conflict detected \(revision 1 → 2\)/i),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Confirm Submit feedback \(1\)/i })).toBeEnabled();

    // 2. Reverse-order protection: SSE invalidate resolves with older rev 1 -> ignored, Confirm stays
    currentReview = rev1;
    const viewedBeforeReverse = viewedGetCount;
    await act(async () => {
      MockEventSource.instances[0].emit('invalidate', {
        reason: 'review',
        generation,
        review_revision: 1,
      });
    });
    await waitFor(() => expect(viewedGetCount).toBe(viewedBeforeReverse + 1));
    expect(screen.getByText(/Submit conflict detected \(revision 1 → 2\)/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Confirm Submit feedback \(1\)/i })).toBeEnabled();

    // 3. Forward SSE invalidate applies rev 3 -> stale Confirm disappears, rejection notice remains
    currentReview = rev3;
    const viewedBeforeForward = viewedGetCount;
    await act(async () => {
      MockEventSource.instances[0].emit('invalidate', {
        reason: 'review',
        generation,
        review_revision: 3,
      });
    });
    await waitFor(() => expect(viewedGetCount).toBe(viewedBeforeForward + 1));
    await waitFor(() => {
      expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    });
    expect(
      screen.queryByRole('button', { name: /Confirm Submit feedback/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByText(
        'Stale submit rev 1 Review updated again (revision 2 → 3); review the current state and submit again.',
      ),
    ).toBeInTheDocument();

    // 4. Fresh Submit at rev 3 succeeds and clears the retained rejection notice
    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await waitFor(() => {
      expect(screen.getByText(/Ready \(1 selected\)/i)).toBeInTheDocument();
    });
    expect(screen.queryByText(/Stale submit rev 1/i)).not.toBeInTheDocument();

    // 5. Generation change via SSE after rev 4 -> 5 conflict clears Confirm and retains notice
    conflictGetResponse = rev5;
    currentReview = rev4;
    await user.click(screen.getByRole('button', { name: /Already ready \(1\)/i }));
    expect(
      await screen.findByText(/Submit conflict detected \(revision 4 → 5\)/i),
    ).toBeInTheDocument();

    currentReview = gen2Rev1;
    const viewedBeforeGen2 = viewedGetCount;
    await act(async () => {
      MockEventSource.instances[MockEventSource.instances.length - 1].emit('invalidate', {
        reason: 'review',
        generation: gen2,
        review_revision: 1,
      });
    });
    await waitFor(() => expect(viewedGetCount).toBe(viewedBeforeGen2 + 1));
    await waitFor(() => {
      expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    });
    expect(
      screen.queryByRole('button', { name: /Confirm Submit feedback/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByText(
        'Stale submit rev 4 Review generation changed (revision 5 → 1); review the current state and submit again.',
      ),
    ).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Submit feedback \(1\)/i }));
    await waitFor(() => {
      expect(screen.getByText(/Ready \(1 selected\)/i)).toBeInTheDocument();
    });
    expect(screen.queryByText(/Stale submit rev 4/i)).not.toBeInTheDocument();
    expect(submitPayloads).toEqual([
      { generation, expected_revision: 1 },
      { generation, expected_revision: 3 },
      { generation, expected_revision: 4 },
      { generation: gen2, expected_revision: 1 },
    ]);
  });
});
