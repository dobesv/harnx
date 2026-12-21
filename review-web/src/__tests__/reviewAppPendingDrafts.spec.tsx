// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react';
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
      {
        status: 'M',
        old_path: 'other.txt',
        new_path: 'other.txt',
        old_id: '3'.repeat(40),
        new_id: '4'.repeat(40),
        old_mode: '100644',
        new_mode: '100644',
        additions: 1,
        deletions: 0,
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

describe('Pending-save draft preservation across create, edit, and reply', () => {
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

  it('preserves post-submit typing across deferred line create, file create, edit (with content_version baseline advance), and reply without losing Submit readiness or other scopes', async () => {
    const compTemplate = makeComparison(makeReview(0, []));
    const editableComment: ReviewComment = {
      id: '1'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Editable v1',
      anchor: {
        snapshot: compTemplate.snapshot,
        file: compTemplate.files[0],
        quote: null,
        url: compTemplate.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const replyTargetComment: ReviewComment = {
      id: '2'.repeat(32),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      content_version: 1,
      version: 1,
      body: 'Bob review question',
      anchor: {
        snapshot: compTemplate.snapshot,
        file: compTemplate.files[0],
        quote: null,
        url: compTemplate.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    let currentReview = makeReview(1, [editableComment, replyTargetComment]);
    let nextCommentSeq = 3;
    let nextReplySeq = 1;

    const pendingCreates: Array<{
      body: unknown;
      gate: ReturnType<typeof deferred<Response>>;
    }> = [];
    const pendingEdits: Array<{
      body: { generation: string; content_version: number; body: string };
      gate: ReturnType<typeof deferred<Response>>;
    }> = [];
    const pendingReplies: Array<{
      body: { generation: string; version: number; body: string };
      gate: ReturnType<typeof deferred<Response>>;
    }> = [];
    const deferNext = {
      create: false,
      edit: false,
      reply: false,
    };

    const patchPayloads: Array<{ generation: string; content_version: number; body: string }> = [];
    const createdBodies: string[] = [];
    const replyBodies: string[] = [];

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
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-token',
          });
        }
        if (url.includes('/compare') && method === 'GET') {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/file') && method === 'POST') {
          const parsed = JSON.parse(String(init?.body)) as { file: FileEntry };
          return jsonResponse({
            file: parsed.file,
            old_content: 'old line 1\n',
            new_content: 'new line 1\n',
            patch: '@@ -1 +1 @@\n-old line 1\n+new line 1\n',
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
        if (url.endsWith(`/review/api/reviews/42/${headSha}/comments`) && method === 'POST') {
          const req = JSON.parse(String(init?.body)) as {
            body: string;
            locator: {
              snapshot: typeof compTemplate.snapshot;
              file: typeof compTemplate.files[number];
            };
            lines: { side: 'old' | 'new'; start: number; end: number } | null;
          };
          createdBodies.push(req.body);
          const id = String(nextCommentSeq++).repeat(32).slice(0, 32);
          const newComment: ReviewComment = {
            id,
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: req.body,
            anchor: {
              snapshot: req.locator.snapshot,
              file: req.locator.file,
              quote: req.lines
                ? {
                    side: req.lines.side,
                    start: req.lines.start,
                    end: req.lines.end,
                    blob_id: '2'.repeat(40),
                    text: 'new line 1',
                  }
                : null,
              url: compTemplate.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:01:00Z',
            updated_at: '2026-12-11T00:01:00Z',
          };
          const buildSuccess = () => {
            currentReview = makeReview(currentReview.revision + 1, [
              ...currentReview.review.comments,
              newComment,
            ]);
            return jsonResponse(currentReview);
          };
          if (deferNext.create) {
            deferNext.create = false;
            const gate = deferred<Response>();
            pendingCreates.push({ body: req, gate });
            const res = await gate.promise;
            return res;
          }
          return buildSuccess();
        }
        if (url.includes('/comments/') && url.endsWith('/replies') && method === 'POST') {
          const req = JSON.parse(String(init?.body)) as {
            generation: string;
            version: number;
            body: string;
          };
          replyBodies.push(req.body);
          const replyId = `r${nextReplySeq++}`.padEnd(32, '0');
          const applyReply = () => {
            currentReview = makeReview(
              currentReview.revision + 1,
              currentReview.review.comments.map((c) =>
                c.id === replyTargetComment.id
                  ? {
                      ...c,
                      version: c.version + 1,
                      replies: [
                        ...c.replies,
                        {
                          id: replyId,
                          author: { kind: 'github', github_user_id: 7, login: 'alice' },
                          body: req.body,
                          created_at: '2026-12-11T00:02:00Z',
                        },
                      ],
                    }
                  : c,
              ),
            );
            return jsonResponse(currentReview);
          };
          if (deferNext.reply) {
            deferNext.reply = false;
            const gate = deferred<Response>();
            pendingReplies.push({ body: req, gate });
            return gate.promise;
          }
          return applyReply();
        }
        if (url.includes('/comments/') && method === 'PATCH') {
          const req = JSON.parse(String(init?.body)) as {
            generation: string;
            content_version: number;
            body: string;
          };
          patchPayloads.push(req);
          const applyPatch = () => {
            const targetComment = currentReview.review.comments.find(
              (c) => c.id === editableComment.id,
            )!;
            if (targetComment.content_version !== req.content_version) {
              return jsonResponse(
                {
                  error: 'review_conflict',
                  message: `stale content_version ${req.content_version}; latest is ${targetComment.content_version}`,
                },
                409,
              );
            }
            currentReview = makeReview(
              currentReview.revision + 1,
              currentReview.review.comments.map((c) =>
                c.id === editableComment.id
                  ? {
                      ...c,
                      content_version: c.content_version + 1,
                      version: c.version + 1,
                      body: req.body,
                    }
                  : c,
              ),
            );
            return jsonResponse(currentReview);
          };
          if (deferNext.edit) {
            deferNext.edit = false;
            const gate = deferred<Response>();
            pendingEdits.push({ body: req, gate });
            return gate.promise;
          }
          return applyPatch();
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Editable v1')).toBeInTheDocument();
    await waitFor(() => expect(MockEventSource.instances.length).toBe(1));
    const sse = MockEventSource.instances[0];

    // Keep an unrelated draft open in another file scope to ensure it is untouched throughout
    const otherSection = screen.getByRole('region', { name: 'Diff for other.txt' });
    await user.click(within(otherSection).getByRole('button', { name: /Comment on file/i }));
    await user.type(
      within(otherSection).getByLabelText(/File comment on other\.txt/i),
      'Unrelated other-file draft',
    );

    const editSection = screen.getByRole('region', { name: 'Diff for edit.txt' });

    // ------------------------------------------------------------------
    // 1. LINE COMMENT CREATE: type A -> Save (deferred) -> type B -> resolve A
    // ------------------------------------------------------------------
    await user.click(within(editSection).getByRole('button', { name: 'Select line 1' }));
    const lineInput = await within(editSection).findByLabelText(/Comment on New L1/i);
    await user.type(lineInput, 'Line A');

    deferNext.create = true;
    await user.click(within(editSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(pendingCreates).toHaveLength(1));

    // Type B while line create request is still pending
    await user.type(lineInput, ' + Line B');
    expect(lineInput).toHaveValue('Line A + Line B');

    // Resolve the deferred line create with A
    const lineAId = String(nextCommentSeq - 1).repeat(32).slice(0, 32);
    const lineAComment: ReviewComment = {
      id: lineAId,
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Line A',
      anchor: {
        snapshot: compTemplate.snapshot,
        file: compTemplate.files[0],
        quote: {
          side: 'new',
          start: 1,
          end: 1,
          blob_id: '2'.repeat(40),
          text: 'new line 1',
        },
        url: compTemplate.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:01:00Z',
      updated_at: '2026-12-11T00:01:00Z',
    };
    currentReview = makeReview(currentReview.revision + 1, [
      ...currentReview.review.comments,
      lineAComment,
    ]);
    await act(async () => {
      pendingCreates[0].gate.resolve(jsonResponse(currentReview));
    });

    // Saved comment A is rendered and selected in Submit, AND composer stays open with 'Line A + Line B'
    expect(await screen.findByText('Line A')).toBeInTheDocument();
    expect(within(editSection).getByLabelText(/Comment on New L1/i)).toHaveValue('Line A + Line B');
    const lineACard = screen.getByText('Line A').closest('article')!;
    expect(within(lineACard).getByRole('checkbox', { name: /Include in Submit/i })).toBeChecked();

    // Follow-up save submits 'Line A + Line B' and closes cleanly when unchanged
    await user.click(within(editSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(createdBodies).toEqual(['Line A', 'Line A + Line B']));
    expect(await screen.findByText('Line A + Line B')).toBeInTheDocument();
    await waitFor(() => {
      expect(within(editSection).queryByLabelText(/Comment on New L1/i)).not.toBeInTheDocument();
    });

    // ------------------------------------------------------------------
    // 2. FILE COMMENT CREATE: type A -> Save (deferred) -> type B -> resolve A
    // ------------------------------------------------------------------
    await user.click(within(editSection).getByRole('button', { name: /Comment on file/i }));
    const fileInput = within(editSection).getByLabelText(/File comment on edit\.txt/i);
    await user.type(fileInput, 'File A');

    deferNext.create = true;
    await user.click(within(editSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(pendingCreates).toHaveLength(2));

    await user.type(fileInput, ' + File B');
    expect(fileInput).toHaveValue('File A + File B');

    const fileAId = String(nextCommentSeq - 1).repeat(32).slice(0, 32);
    const fileAComment: ReviewComment = {
      id: fileAId,
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'File A',
      anchor: {
        snapshot: compTemplate.snapshot,
        file: compTemplate.files[0],
        quote: null,
        url: compTemplate.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:01:30Z',
      updated_at: '2026-12-11T00:01:30Z',
    };
    currentReview = makeReview(currentReview.revision + 1, [
      ...currentReview.review.comments,
      fileAComment,
    ]);
    await act(async () => {
      pendingCreates[1].gate.resolve(jsonResponse(currentReview));
    });

    expect(await screen.findByText('File A')).toBeInTheDocument();
    expect(within(editSection).getByLabelText(/File comment on edit\.txt/i)).toHaveValue(
      'File A + File B',
    );
    const fileACard = screen.getByText('File A').closest('article')!;
    expect(within(fileACard).getByRole('checkbox', { name: /Include in Submit/i })).toBeChecked();

    await user.click(within(editSection).getByRole('button', { name: 'Save comment' }));
    expect(await screen.findByText('File A + File B')).toBeInTheDocument();
    await waitFor(() => {
      expect(
        within(editSection).queryByLabelText(/File comment on edit\.txt/i),
      ).not.toBeInTheDocument();
    });
    expect(createdBodies).toEqual(['Line A', 'Line A + Line B', 'File A', 'File A + File B']);

    // ------------------------------------------------------------------
    // 3. EDIT: v1 -> type A -> Save (deferred) -> type B -> resolve v2 -> baseline advances to v2 -> Save A+B as v3
    // ------------------------------------------------------------------
    const editableCard = screen.getByText('Editable v1').closest('article')!;
    await user.click(within(editableCard).getByRole('button', { name: 'Edit' }));
    const editBox = within(editableCard).getByLabelText('Edit comment');
    await user.clear(editBox);
    await user.type(editBox, 'Edit A');

    deferNext.edit = true;
    await user.click(within(editableCard).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(pendingEdits).toHaveLength(1));
    expect(pendingEdits[0].body).toEqual({
      generation,
      content_version: 1,
      body: 'Edit A',
    });

    await user.type(editBox, ' + Edit B');
    expect(editBox).toHaveValue('Edit A + Edit B');

    currentReview = makeReview(
      currentReview.revision + 1,
      currentReview.review.comments.map((c) =>
        c.id === editableComment.id
          ? { ...c, content_version: 2, version: 2, body: 'Edit A' }
          : c,
      ),
    );
    await act(async () => {
      pendingEdits[0].gate.resolve(jsonResponse(currentReview));
    });

    // Editor stays open with 'Edit A + Edit B', NO false conflict banner (baseline advanced to v2)
    await waitFor(() => {
      expect(within(editableCard).getByRole('button', { name: 'Save edit' })).not.toBeDisabled();
    });
    expect(within(editableCard).getByLabelText('Edit comment')).toHaveValue('Edit A + Edit B');
    expect(within(editableCard).queryByText(/Concurrent edit detected/i)).not.toBeInTheDocument();

    // Follow-up Save edit sends content_version: 2 (the acknowledged baseline) and closes cleanly
    await user.click(within(editableCard).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchPayloads).toHaveLength(2));
    expect(patchPayloads[1]).toEqual({
      generation,
      content_version: 2,
      body: 'Edit A + Edit B',
    });
    expect(await screen.findByText('Edit A + Edit B')).toBeInTheDocument();
    await waitFor(() => {
      expect(within(editableCard).queryByLabelText('Edit comment')).not.toBeInTheDocument();
    });

    // Also verify advanced baseline still catches real concurrent SSE v4 edit if another edit is in-flight -> B typed -> SSE updates
    const editableCard2 = screen.getByText('Edit A + Edit B').closest('article')!;
    await user.click(within(editableCard2).getByRole('button', { name: 'Edit' }));
    const editBox2 = within(editableCard2).getByLabelText('Edit comment');
    await user.clear(editBox2);
    await user.type(editBox2, 'Edit C');
    deferNext.edit = true;
    await user.click(within(editableCard2).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(pendingEdits).toHaveLength(2));
    expect(pendingEdits[1].body.content_version).toBe(3);
    await user.type(editBox2, ' + Edit D');

    currentReview = makeReview(
      currentReview.revision + 1,
      currentReview.review.comments.map((c) =>
        c.id === editableComment.id
          ? { ...c, content_version: 4, version: 4, body: 'Edit C' }
          : c,
      ),
    );
    await act(async () => {
      pendingEdits[1].gate.resolve(jsonResponse(currentReview));
    });
    await waitFor(() => {
      expect(within(editableCard2).getByRole('button', { name: 'Save edit' })).not.toBeDisabled();
    });
    expect(within(editableCard2).getByLabelText('Edit comment')).toHaveValue('Edit C + Edit D');

    // Now Device B saves v5 and SSE invalidates -> pinned baseline v4 detects v4 vs v5!
    currentReview = makeReview(
      currentReview.revision + 1,
      currentReview.review.comments.map((c) =>
        c.id === editableComment.id
          ? { ...c, content_version: 5, version: 5, body: 'Remote v5' }
          : c,
      ),
    );
    await act(async () => {
      sse.emit('invalidate', {
        reason: 'review_changed',
        generation,
        review_revision: currentReview.revision,
        viewed_revision: 1,
      });
    });
    expect(
      await within(editableCard2).findByText(/Concurrent edit detected \(editing v4, latest is v5\)/i),
    ).toBeInTheDocument();
    expect(within(editableCard2).getByLabelText('Edit comment')).toHaveValue('Edit C + Edit D');

    // ------------------------------------------------------------------
    // 4. REPLY: type A -> Add reply (deferred) -> type B -> resolve A
    // ------------------------------------------------------------------
    const replyCard = screen.getByText('Bob review question').closest('article')!;
    await user.click(within(replyCard).getByRole('button', { name: 'Reply' }));
    const replyBox = within(replyCard).getByLabelText('Write a reply');
    await user.type(replyBox, 'Reply A');

    deferNext.reply = true;
    await user.click(within(replyCard).getByRole('button', { name: 'Add reply' }));
    await waitFor(() => expect(pendingReplies).toHaveLength(1));

    await user.type(replyBox, ' + Reply B');
    expect(replyBox).toHaveValue('Reply A + Reply B');

    currentReview = makeReview(
      currentReview.revision + 1,
      currentReview.review.comments.map((c) =>
        c.id === replyTargetComment.id
          ? {
              ...c,
              version: c.version + 1,
              replies: [
                ...c.replies,
                {
                  id: 'r1'.padEnd(32, '0'),
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  body: 'Reply A',
                  created_at: '2026-12-11T00:02:00Z',
                },
              ],
            }
          : c,
      ),
    );
    await act(async () => {
      pendingReplies[0].gate.resolve(jsonResponse(currentReview));
    });

    // Reply A is rendered, AND reply textarea remains open with 'Reply A + Reply B'
    expect(await within(replyCard).findByText('Reply A')).toBeInTheDocument();
    expect(within(replyCard).getByLabelText('Write a reply')).toHaveValue('Reply A + Reply B');

    // Follow-up Add reply submits 'Reply A + Reply B' and closes cleanly
    await user.click(within(replyCard).getByRole('button', { name: 'Add reply' }));
    expect(await within(replyCard).findByText('Reply A + Reply B')).toBeInTheDocument();
    await waitFor(() => {
      expect(within(replyCard).queryByLabelText('Write a reply')).not.toBeInTheDocument();
    });
    expect(replyBodies).toEqual(['Reply A', 'Reply A + Reply B']);

    // Unrelated scope draft and Submit readiness remain intact
    expect(
      within(otherSection).getByLabelText(/File comment on other\.txt/i),
    ).toHaveValue('Unrelated other-file draft');
    expect(screen.getByRole('button', { name: 'Submit feedback (5)' })).toBeInTheDocument();
  });

  it('still clears drafts and closes composers when nothing changed during pending save, handles L1->L2 switch, and handles no-op edit baseline', async () => {
    const compTemplate = makeComparison(makeReview(0, []));
    const editableComment: ReviewComment = {
      id: '1'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Stable v1',
      anchor: {
        snapshot: compTemplate.snapshot,
        file: compTemplate.files[0],
        quote: null,
        url: compTemplate.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const replyTarget: ReviewComment = {
      id: '2'.repeat(32),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      content_version: 1,
      version: 1,
      body: 'Bob note',
      anchor: {
        snapshot: compTemplate.snapshot,
        file: compTemplate.files[0],
        quote: null,
        url: compTemplate.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    let currentReview = makeReview(1, [editableComment, replyTarget]);
    let nextSeq = 3;

    const patchPayloads: Array<{ generation: string; content_version: number; body: string }> = [];
    const pendingCreateGates: Array<ReturnType<typeof deferred<Response>>> = [];
    const pendingEditGates: Array<ReturnType<typeof deferred<Response>>> = [];
    const pendingReplyGates: Array<ReturnType<typeof deferred<Response>>> = [];
    const defer = { create: false, edit: false, reply: false };

    const consoleErrors: unknown[] = [];
    const errorSpy = vi.spyOn(console, 'error').mockImplementation((...args) => {
      consoleErrors.push(args);
    });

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
          return jsonResponse({
            actor: { github_user_id: 7, login: 'alice' },
            csrf_token: 'csrf-token',
          });
        }
        if (url.includes('/compare') && method === 'GET') {
          return jsonResponse(makeComparison(currentReview));
        }
        if (url.endsWith('/file') && method === 'POST') {
          const parsed = JSON.parse(String(init?.body)) as { file: typeof compTemplate.files[number] };
          return jsonResponse({
            file: parsed.file,
            old_content: 'old line 1\nold line 2\n',
            new_content: 'new line 1\nnew line 2\n',
            patch: '@@ -1,2 +1,2 @@\n-old line 1\n+new line 1\n old line 2\n',
            placeholder: null,
          } satisfies FileContent);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: 1,
            viewed: { generation, github_user_id: 7, files: {} },
          } satisfies ViewedVersion);
        }
        if (url.endsWith(`/review/api/reviews/42/${headSha}/comments`) && method === 'POST') {
          const req = JSON.parse(String(init?.body)) as {
            body: string;
            locator: {
              snapshot: typeof compTemplate.snapshot;
              file: typeof compTemplate.files[number];
            };
            lines: { side: 'old' | 'new'; start: number; end: number } | null;
          };
          const id = String(nextSeq++).repeat(32).slice(0, 32);
          const created: ReviewComment = {
            id,
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: req.body,
            anchor: {
              snapshot: req.locator.snapshot,
              file: req.locator.file,
              quote: req.lines
                ? {
                    side: req.lines.side,
                    start: req.lines.start,
                    end: req.lines.end,
                    blob_id: '2'.repeat(40),
                    text: 'new line 1',
                  }
                : null,
              url: compTemplate.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:01:00Z',
            updated_at: '2026-12-11T00:01:00Z',
          };
          const respond = () => {
            currentReview = makeReview(currentReview.revision + 1, [
              ...currentReview.review.comments,
              created,
            ]);
            return jsonResponse(currentReview);
          };
          if (defer.create) {
            defer.create = false;
            const gate = deferred<Response>();
            pendingCreateGates.push(gate);
            return gate.promise;
          }
          return respond();
        }
        if (url.includes('/comments/') && url.endsWith('/replies') && method === 'POST') {
          if (defer.reply) {
            defer.reply = false;
            const gate = deferred<Response>();
            pendingReplyGates.push(gate);
            return gate.promise;
          }
          const req = JSON.parse(String(init?.body)) as { body: string };
          currentReview = makeReview(
            currentReview.revision + 1,
            currentReview.review.comments.map((c) =>
              c.id === replyTarget.id
                ? {
                    ...c,
                    version: c.version + 1,
                    replies: [
                      ...c.replies,
                      {
                        id: 'r9'.padEnd(32, '0'),
                        author: { kind: 'github', github_user_id: 7, login: 'alice' },
                        body: req.body,
                        created_at: '2026-12-11T00:02:00Z',
                      },
                    ],
                  }
                : c,
            ),
          );
          return jsonResponse(currentReview);
        }
        if (url.includes('/comments/') && method === 'PATCH') {
          const req = JSON.parse(String(init?.body)) as {
            generation: string;
            content_version: number;
            body: string;
          };
          patchPayloads.push(req);
          if (defer.edit) {
            defer.edit = false;
            const gate = deferred<Response>();
            pendingEditGates.push(gate);
            return gate.promise;
          }
          currentReview = makeReview(
            currentReview.revision + 1,
            currentReview.review.comments.map((c) =>
              c.id === editableComment.id
                ? {
                    ...c,
                    content_version: c.body === req.body ? c.content_version : c.content_version + 1,
                    version: c.version + 1,
                    body: req.body,
                  }
                : c,
            ),
          );
          return jsonResponse(currentReview);
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Stable v1')).toBeInTheDocument();

    const editSection = screen.getByRole('region', { name: 'Diff for edit.txt' });
    const otherSection = screen.getByRole('region', { name: 'Diff for other.txt' });

    // 1. Unchanged pending file create clears and closes normally
    await user.click(within(editSection).getByRole('button', { name: /Comment on file/i }));
    await user.type(
      within(editSection).getByLabelText(/File comment on edit\.txt/i),
      'Clean file note',
    );
    defer.create = true;
    await user.click(within(editSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(pendingCreateGates).toHaveLength(1));

    currentReview = makeReview(currentReview.revision + 1, [
      ...currentReview.review.comments,
      {
        id: '3'.repeat(32),
        author: { kind: 'github', github_user_id: 7, login: 'alice' },
        content_version: 1,
        version: 1,
        body: 'Clean file note',
        anchor: {
          snapshot: compTemplate.snapshot,
          file: compTemplate.files[0],
          quote: null,
          url: compTemplate.url,
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:01:00Z',
        updated_at: '2026-12-11T00:01:00Z',
      },
    ]);
    await act(async () => {
      pendingCreateGates[0].resolve(jsonResponse(currentReview));
    });
    expect(await screen.findByText('Clean file note')).toBeInTheDocument();
    await waitFor(() => {
      expect(
        within(editSection).queryByLabelText(/File comment on edit\.txt/i),
      ).not.toBeInTheDocument();
    });

    // 2. Switching active line composer to another file while L1 save is pending does NOT clobber the new composer
    await user.click(within(editSection).getByRole('button', { name: 'Select line 1' }));
    await user.type(await within(editSection).findByLabelText(/Comment on New L1/i), 'Pending line');
    defer.create = true;
    await user.click(within(editSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(pendingCreateGates).toHaveLength(2));

    // Switch line composer to other.txt L1 while edit.txt L1 is still pending
    await user.click(within(otherSection).getByRole('button', { name: 'Select line 1' }));
    const otherLineBox = await within(otherSection).findByLabelText(/Comment on New L1/i);
    await user.type(otherLineBox, 'Other file L1 draft');

    currentReview = makeReview(currentReview.revision + 1, [
      ...currentReview.review.comments,
      {
        id: '4'.repeat(32),
        author: { kind: 'github', github_user_id: 7, login: 'alice' },
        content_version: 1,
        version: 1,
        body: 'Pending line',
        anchor: {
          snapshot: compTemplate.snapshot,
          file: compTemplate.files[0],
          quote: {
          side: 'new',
          start: 1,
          end: 1,
          blob_id: '2'.repeat(40),
          text: 'new line 1',
        },
          url: compTemplate.url,
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:01:30Z',
        updated_at: '2026-12-11T00:01:30Z',
      },
    ]);
    await act(async () => {
      pendingCreateGates[1].resolve(jsonResponse(currentReview));
    });
    expect(await screen.findByText('Pending line')).toBeInTheDocument();
    expect(within(otherSection).getByLabelText(/Comment on New L1/i)).toHaveValue(
      'Other file L1 draft',
    );

    // 3. No-op edit (body === comment.body) with post-submit typing preserves server content_version (v1)
    const editableCard = screen.getByText('Stable v1').closest('article')!;
    await user.click(within(editableCard).getByRole('button', { name: 'Edit' }));
    const editBox = within(editableCard).getByLabelText('Edit comment');
    defer.edit = true;
    await user.click(within(editableCard).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(pendingEditGates).toHaveLength(1));

    await user.type(editBox, ' + suffix');
    // Server treated no-op edit as idempotent (content_version stays 1)
    currentReview = makeReview(currentReview.revision + 1, currentReview.review.comments);
    await act(async () => {
      pendingEditGates[0].resolve(jsonResponse(currentReview));
    });

    await waitFor(() => {
      expect(within(editableCard).getByRole('button', { name: 'Save edit' })).not.toBeDisabled();
    });
    expect(editBox).toHaveValue('Stable v1 + suffix');
    await user.click(within(editableCard).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(patchPayloads).toHaveLength(2));
    expect(patchPayloads[1]).toEqual({
      generation,
      content_version: 1,
      body: 'Stable v1 + suffix',
    });
    expect(await screen.findByText('Stable v1 + suffix')).toBeInTheDocument();

    // 4. Typing during pending reply then reverting back to exact submitted text clears & closes cleanly
    const replyCard = screen.getByText('Bob note').closest('article')!;
    await user.click(within(replyCard).getByRole('button', { name: 'Reply' }));
    const replyBox = within(replyCard).getByLabelText('Write a reply');
    await user.type(replyBox, 'Ack');
    defer.reply = true;
    await user.click(within(replyCard).getByRole('button', { name: 'Add reply' }));
    await waitFor(() => expect(pendingReplyGates).toHaveLength(1));

    await user.type(replyBox, '!');
    await user.type(replyBox, '{Backspace}');
    expect(replyBox).toHaveValue('Ack');

    currentReview = makeReview(
      currentReview.revision + 1,
      currentReview.review.comments.map((c) =>
        c.id === replyTarget.id
          ? {
              ...c,
              version: c.version + 1,
              replies: [
                ...c.replies,
                {
                  id: 'r1'.padEnd(32, '0'),
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  body: 'Ack',
                  created_at: '2026-12-11T00:02:00Z',
                },
              ],
            }
          : c,
      ),
    );
    await act(async () => {
      pendingReplyGates[0].resolve(jsonResponse(currentReview));
    });
    expect(await within(replyCard).findByText('Ack')).toBeInTheDocument();
    await waitFor(() => {
      expect(within(replyCard).queryByLabelText('Write a reply')).not.toBeInTheDocument();
    });

    expect(consoleErrors).toEqual([]);
    errorSpy.mockRestore();
  });
});
