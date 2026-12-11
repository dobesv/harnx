// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App.tsx';
import type {
  ComparisonWithReview,
  FileContent,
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
      file: aliceComment.anchor.file,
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
    const updatedWithReply = makeReview(2, [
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

    // 401 while saving a file comment preserves draft text and keeps session re-auth banner visible
    await user.click(screen.getByRole('button', { name: /Comment on file/i }));
    const box = screen.getByLabelText(/File comment on edit\.txt/i);
    await user.type(box, 'Draft surviving 401');
    expireSession = true;
    await user.click(screen.getByRole('button', { name: /Save comment/i }));

    await waitFor(() => {
      expect(screen.getByText(/session expired or was revoked/i)).toBeInTheDocument();
    });
    expect(screen.getByLabelText(/File comment on edit\.txt/i)).toHaveValue(
      'Draft surviving 401',
    );
  });
});
