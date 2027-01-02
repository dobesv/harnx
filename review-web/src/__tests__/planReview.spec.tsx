// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App.tsx';
import { PlanMarkdown } from '../components/PlanMarkdown.tsx';
import {
  buildCompareUrl,
  buildPlanUrl,
  normalizeReturnTo,
  parseCompareRoute,
} from '../lib/routes.ts';
import type { PlanReviewView, ReviewComment, ReviewVersion } from '../types.ts';

const PLAN_URL = 'cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling';
const TASK_URL = `${PLAN_URL}/tasks/t4`;
const NOTE_URL = `${PLAN_URL}/notes/t2-api-contract`;
const HTML_ATT_URL =
  'cid:media:pantheon%2Fdaedalus/ayLHiQ/b9756446053911150726835683a1baf9b10853740e64b0e78919d1362058918c';
const PNG_ATT_URL =
  'cid:media:pantheon%2Fdaedalus/ayLHiQ/1111111111111111111111111111111111111111111111111111111111111111';
const PDF_ATT_URL =
  'cid:media:pantheon%2Fdaedalus/ayLHiQ/2222222222222222222222222222222222222222222222222222222222222222';
// The server hands out attachment links on their own origin; the SPA uses them verbatim.
const ATTACHMENT_ORIGIN = `http://attachments.test/plans/${encodeURIComponent(PLAN_URL)}/cred`;
const HTML_HREF = `${ATTACHMENT_ORIGIN}/media/pantheon%252Fdaedalus/ayLHiQ/b9756446053911150726835683a1baf9b10853740e64b0e78919d1362058918c`;
const PNG_HREF = `${ATTACHMENT_ORIGIN}/media/pantheon%252Fdaedalus/ayLHiQ/1111111111111111111111111111111111111111111111111111111111111111`;
const PLAN_TOKEN = 'plan-token-1';

const SESSION = {
  actor: { github_user_id: 7, login: 'alice' },
  csrf_token: 'csrf-plan-1',
  expires_at: '2030-01-01T00:00:00Z',
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

function makePlanView(overrides?: Partial<PlanReviewView>): PlanReviewView {
  const pageUrl = `http://localhost${buildPlanUrl('http://localhost/', PLAN_URL)}`;
  const staleComment: ReviewComment = {
    id: 'c'.repeat(32),
    author: { kind: 'github', github_user_id: 7, login: 'alice' },
    content_version: 1,
    version: 1,
    body: 'Old line feedback',
    anchor: {
      plan: {
        item_url: TASK_URL,
        revision: 1,
        lines: { start: 2, end: 2 },
        quote: { start: 2, end: 2, text: 'previous task line' },
      },
      url: pageUrl,
    },
    replies: [],
    completed: false,
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
  };

  const reviewVersion: ReviewVersion = {
    revision: 1,
    review: {
      target: { kind: 'plan', plan_url: PLAN_URL },
      generation: 'g'.repeat(32),
      url: pageUrl,
      comments: [staleComment],
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    },
  };

  return {
    plan_url: PLAN_URL,
    page_url: pageUrl,
    max_attachment_bytes: 5_242_880,
    attachments_enabled: true,
    items: [
      {
        kind: 'index',
        url: PLAN_URL,
        title: 'Plan Review Tooling',
        revision: 3,
        content: '---\ntitle: Plan Review Tooling\n---\n# Overview\nLine two\nLine three\n',
      },
      {
        kind: 'task',
        url: TASK_URL,
        title: 'T4: review-web plan review page',
        revision: 2,
        content: 'Task line 1\nTask line 2 updated\nTask line 3',
      },
      {
        kind: 'note',
        url: NOTE_URL,
        title: 't2-api-contract',
        revision: 1,
        content: 'API contract notes',
      },
    ],
    attachments: [
      {
        url: HTML_ATT_URL,
        mime_type: 'text/html',
        size: 1024,
        eligible: true,
        preview: 'html',
        referenced_by: [PLAN_URL],
        href: HTML_HREF,
      },
      {
        url: PNG_ATT_URL,
        mime_type: 'image/png',
        size: 2048,
        eligible: true,
        preview: 'image',
        referenced_by: [PLAN_URL],
        href: PNG_HREF,
      },
      {
        url: PDF_ATT_URL,
        mime_type: 'application/pdf',
        size: 9_000_000,
        eligible: false,
        preview: 'none',
        reason: 'too_large',
        referenced_by: [NOTE_URL],
        href: null,
      },
    ],
    review: reviewVersion,
    stale_comments: {
      [staleComment.id]: {
        current_revision: 2,
      },
    },
    ...overrides,
  };
}

describe('plan review routes', () => {
  beforeEach(() => {
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
  });

  it('round-trips /plans/<encoded> including %2F in the agent segment with single decode', () => {
    const built = buildPlanUrl('http://localhost/review/', PLAN_URL);
    expect(built).toBe(
      '/review/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling',
    );
    const parsed = parseCompareRoute(built, '', 'http://localhost/review/');
    expect(parsed).toEqual({
      kind: 'plan',
      planUrl: PLAN_URL,
      token: null,
    });
  });

  it('keeps the plan link token from the query string', () => {
    const built = buildPlanUrl('http://localhost/review/', PLAN_URL);
    expect(parseCompareRoute(built, `?token=${PLAN_TOKEN}`, 'http://localhost/review/')).toEqual({
      kind: 'plan',
      planUrl: PLAN_URL,
      token: PLAN_TOKEN,
    });
    expect(parseCompareRoute(built, '?token=', 'http://localhost/review/')).toMatchObject({
      token: null,
    });
  });

  it('keeps the token through the sign-in return path', () => {
    const built = buildPlanUrl('http://localhost/review/', PLAN_URL);
    expect(normalizeReturnTo(built, `?token=${PLAN_TOKEN}`, 'http://localhost/review/')).toBe(
      `${built}?token=${PLAN_TOKEN}`,
    );
  });

  it('rejects malformed or double-decoded plan routes', () => {
    expect(
      parseCompareRoute('/plans/cid:plan:pantheon/daedalus/ayLHiQ/plan-review-tooling', '', '/'),
    ).toMatchObject({ kind: 'invalid' });
    expect(parseCompareRoute('/plans/%E0%A4%A', '', '/')).toMatchObject({
      kind: 'invalid',
    });
    expect(parseCompareRoute('/plans/not-a-cid-url', '', '/')).toMatchObject({
      kind: 'invalid',
    });
  });

  it('routes compare URLs for an owner named "plans" instead of reserving all /plans/... prefixes', () => {
    const compareUrl = buildCompareUrl('http://localhost/review/', {
      owner: 'plans',
      repo: 'tooling',
      base: 'main',
      head: 'feature/fix',
    });
    expect(compareUrl).toBe('/review/plans/tooling/compare/main...feature%2Ffix');
    expect(parseCompareRoute(compareUrl, '', 'http://localhost/review/')).toEqual({
      kind: 'compare',
      params: {
        owner: 'plans',
        repo: 'tooling',
        base: 'main',
        head: 'feature/fix',
        repo_id: undefined,
        merge_base_sha: undefined,
        source: undefined,
        base_label: undefined,
        head_label: undefined,
        snapshot: undefined,
      },
    });
    expect(parseCompareRoute('/plans/tooling/compare/feature/fix', '', '/')).toMatchObject({
      kind: 'compare',
      params: { owner: 'plans', repo: 'tooling', head: 'feature/fix' },
    });
  });
});

describe('PlanMarkdown security and rendering', () => {
  afterEach(() => {
    cleanup();
  });

  it('strips YAML front matter, blocks raw HTML execution and javascript: links, and handles cid links', async () => {
    const onSelectCidUrl = vi.fn();
    const content = [
      '---',
      'title: Secret Front Matter',
      'status: draft',
      '---',
      '# Safe Heading',
      '',
      '<script>window.__xssExecuted = true;</script>',
      '<img src="x" onerror="window.__xssImg = true" />',
      '<iframe src="https://evil.example/"></iframe>',
      '',
      '[Bad link](javascript:alert(1))',
      `[Open Task](${TASK_URL})`,
    ].join('\n');

    const { container } = render(
      <PlanMarkdown
        content={content}
        onSelectCidUrl={onSelectCidUrl}
        knownCidUrls={new Set([TASK_URL, PNG_ATT_URL])}
      />,
    );

    expect(screen.getByRole('heading', { name: 'Safe Heading' })).toBeInTheDocument();
    expect(screen.queryByText(/Secret Front Matter/)).not.toBeInTheDocument();
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('iframe')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect((window as unknown as { __xssExecuted?: boolean }).__xssExecuted).toBeUndefined();
    expect((window as unknown as { __xssImg?: boolean }).__xssImg).toBeUndefined();

    const badLink = screen.getByText('Bad link');
    expect(badLink.getAttribute('href') ?? '').not.toMatch(/^javascript:/i);

    const taskLink = screen.getByRole('link', { name: 'Open Task' });
    expect(taskLink).toHaveAttribute('href', TASK_URL);
    await userEvent.click(taskLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(TASK_URL);
  });

  it('renders markdown images without fetching remote or relative URLs and wraps GFM tables', async () => {
    const onSelectCidUrl = vi.fn();
    const content = [
      '![remote tracker](https://evil.example/pixel.png)',
      '',
      '![relative api](/api/secret.png)',
      '',
      `![diagram](${PNG_ATT_URL})`,
      '',
      '| Col A | Col B |',
      '| --- | --- |',
      '| 1 | 2 |',
    ].join('\n');

    const { container } = render(
      <PlanMarkdown
        content={content}
        onSelectCidUrl={onSelectCidUrl}
        knownCidUrls={new Set([TASK_URL, PNG_ATT_URL])}
      />,
    );

    expect(container.querySelector('img')).toBeNull();

    const remoteLink = screen.getByRole('link', { name: '[Image: remote tracker]' });
    expect(remoteLink).toHaveAttribute('href', 'https://evil.example/pixel.png');
    expect(remoteLink).toHaveAttribute('rel', 'noopener noreferrer');

    expect(screen.getByText('[Image: relative api]').tagName).toBe('SPAN');

    const cidImgLink = screen.getByRole('link', { name: '[Image: diagram]' });
    await userEvent.click(cidImgLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(PNG_ATT_URL);

    const tableWrap = container.querySelector('.rv-plan-table-wrap');
    expect(tableWrap).not.toBeNull();
    expect(tableWrap?.querySelector('table')).not.toBeNull();
  });

  it('renders linked markdown images as non-interactive spans inside outer anchors (no nested <a>)', async () => {
    const onSelectCidUrl = vi.fn();
    const content = [
      '[![badge](https://img.example/a.png)](https://example.com)',
      '',
      `[![diagram](${PNG_ATT_URL})](${TASK_URL})`,
    ].join('\n');

    const { container } = render(
      <PlanMarkdown
        content={content}
        onSelectCidUrl={onSelectCidUrl}
        knownCidUrls={new Set([TASK_URL, PNG_ATT_URL])}
      />,
    );

    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelectorAll('a a').length).toBe(0);

    const extAnchor = screen.getByRole('link', { name: '[Image: badge]' });
    expect(extAnchor).toHaveAttribute('href', 'https://example.com');
    expect(within(extAnchor).getByText('[Image: badge]').tagName).toBe('SPAN');

    const cidAnchor = screen.getByRole('link', { name: '[Image: diagram]' });
    expect(cidAnchor).toHaveAttribute('href', TASK_URL);
    expect(within(cidAnchor).getByText('[Image: diagram]').tagName).toBe('SPAN');
    await userEvent.click(cidAnchor);
    expect(onSelectCidUrl).toHaveBeenCalledWith(TASK_URL);
  });

  it('opens eligible HTML attachment CID links (ordinary and image-style) in a new tab while keeping ineligible CID links in-page', async () => {
    const onSelectCidUrl = vi.fn();
    const htmlResolvedUrl = HTML_HREF;
    const htmlAttachmentUrls = new Map([[HTML_ATT_URL, htmlResolvedUrl]]);
    const content = [
      `[Open Mockup](${HTML_ATT_URL})`,
      '',
      `![Mockup Shot](${HTML_ATT_URL})`,
      '',
      `[![Nested Mockup](${HTML_ATT_URL})](${TASK_URL})`,
      '',
      `[Oversized PDF](${PDF_ATT_URL})`,
      '',
      `![Oversized Img](${PDF_ATT_URL})`,
    ].join('\n');

    const { container } = render(
      <PlanMarkdown
        content={content}
        onSelectCidUrl={onSelectCidUrl}
        htmlAttachmentUrls={htmlAttachmentUrls}
        knownCidUrls={new Set([TASK_URL, PDF_ATT_URL])}
      />,
    );

    expect(container.querySelectorAll('a a')).toHaveLength(0);

    const ordinaryHtml = screen.getByRole('link', { name: 'Open Mockup' });
    expect(ordinaryHtml).toHaveAttribute('href', htmlResolvedUrl);
    expect(ordinaryHtml).toHaveAttribute('target', '_blank');
    expect(ordinaryHtml).toHaveAttribute('rel', 'noopener noreferrer');

    const imageStyleHtml = screen.getByRole('link', { name: '[Image: Mockup Shot]' });
    expect(imageStyleHtml).toHaveAttribute('href', htmlResolvedUrl);
    expect(imageStyleHtml).toHaveAttribute('target', '_blank');
    expect(imageStyleHtml).toHaveAttribute('rel', 'noopener noreferrer');

    const nestedTask = screen.getByRole('link', { name: '[Image: Nested Mockup]' });
    expect(nestedTask).toHaveAttribute('href', TASK_URL);
    expect(nestedTask).not.toHaveAttribute('target');
    expect(within(nestedTask).getByText('[Image: Nested Mockup]').tagName).toBe('SPAN');

    const pdfLink = screen.getByRole('link', { name: 'Oversized PDF' });
    expect(pdfLink).toHaveAttribute('href', PDF_ATT_URL);
    expect(pdfLink).not.toHaveAttribute('target');
    await userEvent.click(pdfLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(PDF_ATT_URL);

    const pdfImgLink = screen.getByRole('link', { name: '[Image: Oversized Img]' });
    expect(pdfImgLink).toHaveAttribute('href', PDF_ATT_URL);
    expect(pdfImgLink).not.toHaveAttribute('target');
    await userEvent.click(pdfImgLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(PDF_ATT_URL);
    expect(onSelectCidUrl).toHaveBeenCalledTimes(2);
  });

  it('renders cid links outside knownCidUrls as non-interactive references in PlanMarkdown', async () => {
    const otherTaskUrl = 'cid:plan:pantheon%2Fdaedalus/other/other-plan/tasks/t9';
    const onSelectCidUrl = vi.fn();
    const { container } = render(
      <PlanMarkdown
        content={`[Current Task](${TASK_URL})\n\n[Other Task](${otherTaskUrl})\n\n![Missing](${PDF_ATT_URL})`}
        onSelectCidUrl={onSelectCidUrl}
        knownCidUrls={new Set([TASK_URL])}
      />,
    );

    const currentLink = screen.getByRole('link', { name: 'Current Task' });
    await userEvent.click(currentLink);
    expect(onSelectCidUrl).toHaveBeenCalledWith(TASK_URL);

    const otherSpan = screen.getByText('Other Task');
    expect(otherSpan.tagName).toBe('SPAN');
    expect(otherSpan).toHaveClass('rv-plan-cid-ref');
    expect(otherSpan).toHaveAttribute('title', otherTaskUrl);

    const missingImg = screen.getByText('[Image: Missing]');
    expect(missingImg.tagName).toBe('SPAN');
    expect(missingImg).toHaveClass('rv-plan-image-fallback');
    expect(missingImg).toHaveAttribute('title', PDF_ATT_URL);
    expect(container.querySelector(`a[href="${otherTaskUrl}"]`)).toBeNull();
  });
});

describe('PlanWorkspace end-to-end UI flow', () => {
  function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<T>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    return { promise, resolve, reject };
  }

  function stubPlanFetch(
    handler: (
      url: string,
      method: string,
      init?: RequestInit,
    ) => Promise<Response> | Response,
  ) {
    vi.stubGlobal('EventSource', vi.fn());
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        return handler(url, method, init);
      }),
    );
  }

  function makeCreatedPlanComment(
    id: string,
    body: string,
    planUrl: string,
    reviewUrl: string,
    opts: {
      itemUrl: string;
      revision?: number;
      lines?: { start: number; end: number };
      quoteText?: string;
    },
  ): ReviewComment {
    return {
      id,
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body,
      anchor: {
        plan: {
          item_url: opts.itemUrl,
          revision: opts.revision,
          lines: opts.lines,
          quote: opts.lines
            ? { start: opts.lines.start, end: opts.lines.end, text: opts.quoteText ?? '---' }
            : null,
        },
        url: reviewUrl || planUrl,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:05:00Z',
      updated_at: '2026-12-11T00:05:00Z',
    };
  }

  beforeEach(() => {
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(null, '', buildPlanUrl('http://localhost/', PLAN_URL));
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('loads plan, renders sandboxed attachments and stale quote, preserves draft on 409, and completes create/reply/complete/submit/refresh', async () => {
    let currentView = makePlanView();
    let getPlanCalls = 0;
    let createCalls = 0;
    let conflictOnce = true;
    let failRangeOnce = true;
    const requestedUrls: string[] = [];
    const seenReviewTokens: (string | null)[] = [];
    const seenCsrfHeaders: (string | null)[] = [];
    const seenIdempotencyKeys: (string | null)[] = [];
    const seenCreatePayloads: Array<{
      item_url: string;
      revision?: number;
      lines?: { start: number; end: number };
      body: string;
    }> = [];
    const seenReplyVersions: number[] = [];
    const seenCompleteVersions: number[] = [];
    const seenSubmitPayloads: Array<{
      generation: string;
      expected_revision: number;
      selected: Array<{ id: string; content_version: number }>;
    }> = [];

    // Opened from a tokenized plan link, as reviews_link_plan hands it out.
    window.history.replaceState(
      null,
      '',
      `${buildPlanUrl('http://localhost/', PLAN_URL)}?token=${PLAN_TOKEN}`,
    );
    const eventSourceMock = vi.fn();
    vi.stubGlobal('EventSource', eventSourceMock);

    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        requestedUrls.push(url);
        const headers = new Headers(init?.headers);
        if (url.startsWith(planApiBase)) {
          seenReviewTokens.push(headers.get('X-Review-Token'));
        }

        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && (!init?.method || init.method === 'GET')) {
          getPlanCalls += 1;
          return jsonResponse(currentView);
        }
        if (url === `${planApiBase}/comments` && init?.method === 'POST') {
          createCalls += 1;
          seenCsrfHeaders.push(headers.get('X-CSRF-Token'));
          seenIdempotencyKeys.push(headers.get('Idempotency-Key'));
          const payload = JSON.parse(String(init.body)) as {
            item_url: string;
            revision?: number;
            lines?: { start: number; end: number };
            body: string;
          };
          seenCreatePayloads.push(payload);

          if (conflictOnce) {
            conflictOnce = false;
            currentView = {
              ...currentView,
              items: currentView.items.map((item) =>
                item.url === PLAN_URL
                  ? { ...item, revision: item.revision + 1 }
                  : item,
              ),
            };
            return jsonResponse(
              {
                error: 'plan_item_changed',
                message: 'Plan item changed; reloaded latest item.',
              },
              409,
            );
          }

          const currentItem = currentView.items.find((item) => item.url === payload.item_url);
          if (currentItem && payload.revision !== currentItem.revision) {
            return jsonResponse(
              {
                error: 'plan_item_changed',
                message: `Stale item revision ${payload.revision}, expected ${currentItem.revision}`,
              },
              409,
            );
          }

          if (payload.lines && failRangeOnce) {
            failRangeOnce = false;
            return jsonResponse(
              { error: 'transient_error', message: 'Temporary server failure' },
              500,
            );
          }

          const newComment: ReviewComment = {
            id: `${createCalls}`.repeat(32).slice(0, 32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: payload.body,
            anchor: {
              plan: {
                item_url: payload.item_url,
                revision: payload.revision,
                lines: payload.lines ?? undefined,
                quote: payload.lines
                  ? { start: payload.lines.start, end: payload.lines.end, text: 'Line two' }
                  : null,
              },
              url: currentView.review.review.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:01:00Z',
            updated_at: '2026-12-11T00:01:00Z',
          };
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                comments: [...currentView.review.review.comments, newComment],
              },
            },
          };
          return jsonResponse({ ...currentView.review, comment_id: newComment.id });
        }
        if (url.startsWith(`${planApiBase}/comments/`) && url.endsWith('/replies') && init?.method === 'POST') {
          const payload = JSON.parse(String(init.body)) as { version: number; body: string };
          const commentId = url.split('/').slice(-2)[0];
          const target = currentView.review.review.comments.find((c) => c.id === commentId);
          seenReplyVersions.push(payload.version);
          if (!target || payload.version !== target.version) {
            return jsonResponse({ error: 'version_conflict', message: 'Stale comment version' }, 409);
          }
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                comments: currentView.review.review.comments.map((c) =>
                  c.id === commentId
                    ? {
                        ...c,
                        version: c.version + 1,
                        replies: [
                          ...c.replies,
                          {
                            id: 'r'.repeat(32),
                            author: { kind: 'github', github_user_id: 7, login: 'alice' },
                            body: payload.body,
                            created_at: '2026-12-11T00:02:00Z',
                          },
                        ],
                      }
                    : c,
                ),
              },
            },
          };
          return jsonResponse(currentView.review);
        }
        if (url.startsWith(`${planApiBase}/comments/`) && url.endsWith('/completed') && init?.method === 'PUT') {
          const payload = JSON.parse(String(init.body)) as { version: number; completed: boolean };
          const commentId = url.split('/').slice(-2)[0];
          const target = currentView.review.review.comments.find((c) => c.id === commentId);
          seenCompleteVersions.push(payload.version);
          if (!target || payload.version !== target.version) {
            return jsonResponse({ error: 'version_conflict', message: 'Stale comment version' }, 409);
          }
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                comments: currentView.review.review.comments.map((c) =>
                  c.id === commentId ? { ...c, version: c.version + 1, completed: payload.completed } : c,
                ),
              },
            },
          };
          return jsonResponse(currentView.review);
        }
        if (url === `${planApiBase}/submit` && init?.method === 'POST') {
          const payload = JSON.parse(String(init.body)) as {
            generation: string;
            expected_revision: number;
            selected: Array<{ id: string; content_version: number }>;
          };
          seenSubmitPayloads.push(payload);
          if (payload.expected_revision !== currentView.review.revision) {
            return jsonResponse({ error: 'revision_conflict', message: 'Stale revision' }, 409);
          }
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                reviewers: {
                  '7': {
                    author: { kind: 'github', github_user_id: 7, login: 'alice' },
                    selected: payload.selected,
                  },
                },
              },
            },
          };
          return jsonResponse(currentView.review);
        }

        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    // Plan loads, no SSE or /viewed calls
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();
    expect(eventSourceMock).not.toHaveBeenCalled();
    expect(requestedUrls.some((u) => new URL(u).pathname.endsWith('/viewed'))).toBe(false);

    // Sidebar has grouped Plan, Tasks, Notes, Attachments
    const sidebar = screen.getByRole('navigation', { name: 'Plan items navigation' });
    expect(within(sidebar).getByText('Plan')).toBeInTheDocument();
    expect(within(sidebar).getByText('Tasks')).toBeInTheDocument();
    expect(within(sidebar).getByText('Notes')).toBeInTheDocument();
    expect(within(sidebar).getByText('Attachments')).toBeInTheDocument();

    // SubmitBar wording for plans
    expect(
      screen.getByText(/Submit saves your ready selection \(or empty approval\) and attempts background delivery to the linked agent session; Ready shows saved readiness, not confirmed receipt\./i),
    ).toBeInTheDocument();

    // Stale line comment stays detached in top annotations with stored quote (never inline)
    const taskSection = screen.getByRole('region', {
      name: 'Task: T4: review-web plan review page',
    });
    expect(screen.getByText('Item changed since comment')).toBeInTheDocument();
    expect(screen.getByText('previous task line')).toBeInTheDocument();
    expect(
      within(taskSection.querySelector('.rv-file-annotations') as HTMLElement).getByText(
        'Old line feedback',
      ),
    ).toBeInTheDocument();
    expect(taskSection.querySelector('.rv-plan-inline-thread')).toBeNull();

    // Sidebar hides zero-count pills on items with no comments
    const planSidebarLink = within(sidebar).getByRole('button', { name: /Plan Review Tooling/i });
    expect(planSidebarLink.querySelector('.rv-count-pill')).toBeNull();

    // Attachment cards: no embedded HTML iframe, eligible HTML sidebar opens in new tab, <img> and metadata fallback remain
    expect(screen.queryByTitle(/HTML preview for/i)).toBeNull();
    const htmlCard = screen.getByRole('region', { name: /Attachment .*b9756446/i });
    const htmlCardLink = within(htmlCard).getByRole('link', { name: /b9756446.*opens in new tab/i });
    expect(htmlCardLink).toHaveAttribute('target', '_blank');
    expect(htmlCardLink).toHaveAttribute('rel', 'noopener noreferrer');
    expect(htmlCardLink).toHaveAttribute('href', HTML_HREF);
    expect(within(htmlCard).queryByText('sandboxed preview')).toBeNull();
    expect(within(htmlCard).queryByText(/Preview not available/i)).toBeNull();
    expect(within(htmlCard).getByRole('button', { name: 'Comment on attachment' })).toBeInTheDocument();
    const htmlSidebarLink = within(sidebar).getByRole('link', { name: /b9756446/i });
    expect(htmlSidebarLink).toHaveAttribute('target', '_blank');
    expect(htmlSidebarLink).toHaveAttribute('rel', 'noopener noreferrer');
    expect(htmlSidebarLink).toHaveAttribute('href', HTML_HREF);
    const preview = screen.getByAltText(/Attachment preview for/i);
    expect(preview).toHaveAttribute('src', PNG_HREF);
    const imageCard = preview.closest('section') as HTMLElement;
    const imageLinks = within(imageCard).getAllByRole('link');
    expect(imageLinks).toHaveLength(2);
    expect(imageLinks[0]).toHaveTextContent('opens in new tab');
    expect(imageLinks[1]).toContainElement(preview);
    for (const link of imageLinks) {
      expect(link).toHaveAttribute('href', PNG_HREF);
      expect(link).toHaveAttribute('target', '_blank');
      expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    }
    const refusedCard = screen
      .getByText('Attachment exceeds preview size limit')
      .closest('section') as HTMLElement;
    expect(within(refusedCard).queryByRole('link')).toBeNull();

    // Source / Rendered toggle strips front matter in Rendered mode
    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(within(planSection).getByRole('button', { name: 'Rendered' }));
    expect(within(planSection).getByRole('heading', { name: 'Overview' })).toBeInTheDocument();
    expect(within(planSection).queryByText(/title: Plan Review Tooling/)).not.toBeInTheDocument();
    await user.click(within(planSection).getByRole('button', { name: 'Source' }));

    // Whole-item comment: 409 plan_item_changed reloads new item rev 4 while keeping the draft, then retry sends rev 4
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    const itemTextarea = within(planSection).getByLabelText(/Item comment on/i);
    await user.type(itemTextarea, 'Whole plan comment draft');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));

    expect(await screen.findByText(/Plan item changed/i)).toBeInTheDocument();
    expect(itemTextarea).toHaveValue('Whole plan comment draft');
    await waitFor(() => expect(getPlanCalls).toBeGreaterThanOrEqual(2));
    expect(within(planSection).getByText('rev 4')).toBeInTheDocument();

    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await screen.findByText('Whole plan comment draft')).toBeInTheDocument();
    expect(seenCreatePayloads[0]).toMatchObject({ item_url: PLAN_URL, revision: 3 });
    expect(seenCreatePayloads[1]).toMatchObject({ item_url: PLAN_URL, revision: 4 });
    expect(seenCsrfHeaders.every((v) => v === 'csrf-plan-1')).toBe(true);
    expect(seenIdempotencyKeys.every((v) => typeof v === 'string' && v.length > 0)).toBe(true);

    // Line-range selection via Shift-click on lines 5..6 using userEvent, plus unchanged 500 retry reusing Idempotency-Key
    const line5Btn = within(planSection).getByRole('button', {
      name: 'Select line 5 of Plan Review Tooling',
    });
    const line6Btn = within(planSection).getByRole('button', {
      name: 'Select line 6 of Plan Review Tooling',
    });
    await user.click(line5Btn);
    await user.keyboard('{Shift>}');
    await user.click(line6Btn);
    await user.keyboard('{/Shift}');

    const lineTextarea = within(planSection).getByLabelText('Comment on L5–L6');
    await user.type(lineTextarea, 'Range note');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await screen.findByText(/Temporary server failure/i)).toBeInTheDocument();
    expect(lineTextarea).toHaveValue('Range note');

    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await screen.findByText('Range note')).toBeInTheDocument();
    expect(seenCreatePayloads[2]).toMatchObject({
      item_url: PLAN_URL,
      revision: 4,
      lines: { start: 5, end: 6 },
      body: 'Range note',
    });
    expect(seenCreatePayloads[3]).toEqual(seenCreatePayloads[2]);
    expect(seenIdempotencyKeys[2]).toBe(seenIdempotencyKeys[3]);

    // Reply (version 1 -> 2) and complete (requires version 2) on the stale comment
    const staleCard = screen.getByText('Old line feedback').closest('article')!;
    await user.click(within(staleCard).getByRole('button', { name: 'Reply' }));
    await user.type(within(staleCard).getByLabelText('Write a reply'), 'Follow-up reply');
    await user.click(within(staleCard).getByRole('button', { name: 'Add reply' }));
    expect(await screen.findByText('Follow-up reply')).toBeInTheDocument();

    await user.click(within(staleCard).getByRole('button', { name: 'Mark completed' }));
    await waitFor(() =>
      expect(within(staleCard).getByRole('button', { name: 'Reopen' })).toBeInTheDocument(),
    );
    expect(seenReplyVersions).toEqual([1]);
    expect(seenCompleteVersions).toEqual([2]);

    // Submit selected comments to agent and validate exact expected_revision + selected pairs
    const revisionBeforeSubmit = currentView.review.revision;
    await user.click(screen.getByRole('button', { name: /Submit 3 to agent/i }));
    await waitFor(() => expect(screen.getByText('Ready (3 selected)')).toBeInTheDocument());
    expect(seenSubmitPayloads).toEqual([
      {
        generation: currentView.review.review.generation,
        expected_revision: revisionBeforeSubmit,
        selected: [
          { id: '2'.repeat(32), content_version: 1 },
          { id: '4'.repeat(32), content_version: 1 },
          { id: 'c'.repeat(32), content_version: 1 },
        ],
      },
    ]);

    // Explicit Refresh triggers another GET /api/plan
    const callsBeforeRefresh = getPlanCalls;
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(getPlanCalls).toBe(callsBeforeRefresh + 1));
    // Every plan API call, reads and writes alike (comment, reply, complete, submit, refresh),
    // carried the plan link's token.
    expect(seenReviewTokens.length).toBeGreaterThan(10);
    expect(seenReviewTokens.every((v) => v === PLAN_TOKEN)).toBe(true);
  });

  it('supports comment edit with 409 baseline reconciliation, newer-draft preservation, and two-step delete', async () => {
    let currentView = makePlanView();
    let editConflictOnce = true;
    let patchCount = 0;
    let releaseRebasedPatch: (() => void) | null = null;
    const seenMethods: string[] = [];
    const seenPatchVersions: number[] = [];
    const seenCsrf: (string | null)[] = [];

    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const headers = new Headers(init?.headers);
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          return jsonResponse(currentView);
        }
        if (url.startsWith(`${planApiBase}/comments/`) && method === 'PATCH') {
          patchCount += 1;
          seenMethods.push('PATCH');
          seenCsrf.push(headers.get('X-CSRF-Token'));
          const payload = JSON.parse(String(init?.body)) as {
            content_version: number;
            body: string;
          };
          seenPatchVersions.push(payload.content_version);
          const commentId = url.split('/').pop()!;
          if (editConflictOnce) {
            editConflictOnce = false;
            currentView = {
              ...currentView,
              review: {
                revision: currentView.review.revision + 1,
                review: {
                  ...currentView.review.review,
                  comments: currentView.review.review.comments.map((c) =>
                    c.id === commentId
                      ? { ...c, content_version: 2, version: 2, body: 'Server v2 body' }
                      : c,
                  ),
                },
              },
            };
            return jsonResponse(
              { error: 'content_version_conflict', message: 'Comment edited concurrently.' },
              409,
            );
          }
          if (patchCount === 2) {
            await new Promise<void>((resolve) => {
              releaseRebasedPatch = resolve;
            });
          }
          const target = currentView.review.review.comments.find((c) => c.id === commentId)!;
          expect(payload.content_version).toBe(target.content_version);
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                comments: currentView.review.review.comments.map((c) =>
                  c.id === commentId
                    ? { ...c, content_version: c.content_version + 1, version: c.version + 1, body: payload.body }
                    : c,
                ),
              },
            },
          };
          return jsonResponse(currentView.review);
        }
        if (url.startsWith(`${planApiBase}/comments/`) && method === 'DELETE') {
          seenMethods.push('DELETE');
          seenCsrf.push(headers.get('X-CSRF-Token'));
          const payload = JSON.parse(String(init?.body)) as { content_version: number };
          const commentId = url.split('/').pop()!;
          expect(payload.content_version).toBe(4);
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                comments: currentView.review.review.comments.filter((c) => c.id !== commentId),
              },
            },
          };
          return jsonResponse(currentView.review);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();
    const commentCard = screen.getByText('Old line feedback').closest('article')!;

    await user.click(within(commentCard).getByRole('button', { name: 'Edit' }));
    const editBox = within(commentCard).getByLabelText('Edit comment');
    await user.clear(editBox);
    await user.type(editBox, 'My edited feedback');
    await user.click(within(commentCard).getByRole('button', { name: 'Save edit' }));

    expect(await screen.findByText(/Concurrent edit detected/i)).toBeInTheDocument();
    expect(editBox).toHaveValue('My edited feedback');

    await user.click(
      within(commentCard).getByRole('button', { name: /Keep my draft \(rebase to v2\)/i }),
    );
    await user.click(within(commentCard).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(releaseRebasedPatch).not.toBeNull());

    // Type newer text while the rebased PATCH is in flight; editor must stay open with newer text
    await user.type(editBox, ' + more');
    await act(async () => {
      releaseRebasedPatch!();
      await Promise.resolve();
    });
    expect(within(commentCard).getByLabelText('Edit comment')).toHaveValue(
      'My edited feedback + more',
    );

    // Next save sends the acknowledged content_version (3)
    await user.click(within(commentCard).getByRole('button', { name: 'Save edit' }));
    expect(await screen.findByText('My edited feedback + more')).toBeInTheDocument();
    expect(seenPatchVersions).toEqual([1, 2, 3]);

    // First Delete click shows confirmation without deleting or sending DELETE
    await user.click(within(commentCard).getByRole('button', { name: 'Delete' }));
    expect(screen.getByText('My edited feedback + more')).toBeInTheDocument();
    expect(seenMethods.filter((m) => m === 'DELETE')).toHaveLength(0);

    // Confirm delete sends a single DELETE and removes comment
    await user.click(within(commentCard).getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => expect(screen.queryByText('My edited feedback + more')).not.toBeInTheDocument());

    expect(seenMethods).toEqual(['PATCH', 'PATCH', 'PATCH', 'DELETE']);
    expect(seenCsrf.every((token) => token === 'csrf-plan-1')).toBe(true);
  });

  it('clears mutation busy flags when Refresh bumps the read epoch mid-request', async () => {
    const currentView = makePlanView();
    let patchCount = 0;
    let releaseFirstPatch: (() => void) | null = null;
    let releaseSecondPatch: (() => void) | null = null;
    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          return jsonResponse(currentView);
        }
        if (url.startsWith(`${planApiBase}/comments/`) && method === 'PATCH') {
          patchCount += 1;
          if (patchCount === 1) {
            await new Promise<void>((resolve) => {
              releaseFirstPatch = resolve;
            });
          } else {
            await new Promise<void>((resolve) => {
              releaseSecondPatch = resolve;
            });
          }
          return jsonResponse(currentView.review);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const commentCard = screen.getByText('Old line feedback').closest('article')!;
    await user.click(within(commentCard).getByRole('button', { name: 'Edit' }));
    await user.type(within(commentCard).getByLabelText('Edit comment'), ' (edited)');
    await user.click(within(commentCard).getByRole('button', { name: 'Save edit' }));
    expect(within(commentCard).getByRole('button', { name: 'Saving...' })).toBeDisabled();
    await waitFor(() => expect(releaseFirstPatch).not.toBeNull());

    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() =>
      expect(within(commentCard).getByRole('button', { name: 'Save edit' })).toBeEnabled(),
    );

    // Start a second save before releasing the first PATCH; late first response must leave second save busy and editor open
    await user.click(within(commentCard).getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(releaseSecondPatch).not.toBeNull());
    expect(within(commentCard).getByRole('button', { name: 'Saving...' })).toBeDisabled();

    await act(async () => {
      releaseFirstPatch!();
      await Promise.resolve();
    });
    expect(within(commentCard).getByRole('button', { name: 'Saving...' })).toBeDisabled();
    expect(within(commentCard).getByLabelText('Edit comment')).toHaveValue(
      'Old line feedback (edited)',
    );

    await act(async () => {
      releaseSecondPatch!();
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(within(commentCard).queryByLabelText('Edit comment')).not.toBeInTheDocument(),
    );
  });

  it('does not swallow the next line click after a mouse drag selection', async () => {
    const currentView = makePlanView();
    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase) {
          return jsonResponse(currentView);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    const line1 = within(planSection).getByRole('button', {
      name: 'Select line 1 of Plan Review Tooling',
    });
    const line3 = within(planSection).getByRole('button', {
      name: 'Select line 3 of Plan Review Tooling',
    });
    const line5 = within(planSection).getByRole('button', {
      name: 'Select line 5 of Plan Review Tooling',
    });

    fireEvent.mouseDown(line1, { button: 0 });
    fireEvent.mouseEnter(line3);
    fireEvent.mouseUp(window);

    expect(within(planSection).getByLabelText('Comment on L1–L3')).toBeInTheDocument();

    await user.click(line5);
    expect(within(planSection).getByLabelText('Comment on L5')).toBeInTheDocument();
  });

  it('centers initial load error without mobile Items button, filters sidebar, renders orphan comments, and handles read 429 cooldown', async () => {
    vi.useFakeTimers();
    const flushMicrotasks = async () => {
      await act(async () => {
        for (let i = 0; i < 12; i += 1) {
          await Promise.resolve();
        }
      });
    };

    try {
      const orphanComment: ReviewComment = {
        id: 'd'.repeat(32),
        author: { kind: 'github', github_user_id: 7, login: 'alice' },
        content_version: 1,
        version: 1,
        body: 'Orphaned item feedback',
        anchor: {
          plan: {
            item_url: `${PLAN_URL}/tasks/deleted-task`,
            revision: 1,
            quote: null,
          },
          url: `http://localhost${buildPlanUrl('http://localhost/', PLAN_URL)}`,
        },
        replies: [],
        completed: false,
        created_at: '2026-12-11T00:00:00Z',
        updated_at: '2026-12-11T00:00:00Z',
      };
      const baseView = makePlanView();
      const viewWithOrphan = makePlanView({
        review: {
          ...baseView.review,
          review: {
            ...baseView.review.review,
            comments: [...baseView.review.review.comments, orphanComment],
          },
        },
        stale_comments: {
          ...baseView.stale_comments,
          [orphanComment.id]: { current_revision: null },
        },
      });

      let getCount = 0;
      vi.stubGlobal('EventSource', vi.fn());
      const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.endsWith('/api/config')) {
            return jsonResponse({
              public_base: 'http://localhost/',
              api_base: 'http://localhost/api/',
              auth_required: false,
            });
          }
          if (url.endsWith('/api/auth/session')) {
            return jsonResponse(SESSION);
          }
          if (url === planApiBase) {
            getCount += 1;
            if (getCount === 1) {
              return jsonResponse({ error: 'backend_down', message: 'NATS unavailable' }, 503);
            }
            if (getCount === 2 || getCount >= 4) {
              return jsonResponse(viewWithOrphan);
            }
            return new Response(
              JSON.stringify({
                error: 'rate_limited',
                message: 'Slow down',
                retry_after_seconds: 120,
              }),
              {
                status: 429,
                headers: { 'content-type': 'application/json', 'retry-after': '120' },
              },
            );
          }
          return jsonResponse({ error: 'unexpected', message: url }, 500);
        }),
      );

      const { container } = render(<App />);
      await flushMicrotasks();

      // Initial error renders inside .rv-center-stage and hides mobile Items toggle
      expect(screen.getByRole('heading', { name: 'Unable to load plan review' })).toBeInTheDocument();
      expect(container.querySelector('.rv-center-stage')).not.toBeNull();
      expect(screen.queryByRole('button', { name: /plan items sidebar/i })).not.toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Back to review home' })).toBeInTheDocument();

      // Reload recovers and shows Items button, orphan comment, and sidebar filter
      fireEvent.click(screen.getByRole('button', { name: 'Reload plan' }));
      await flushMicrotasks();
      expect(screen.getByText('Orphaned item feedback')).toBeInTheDocument();
      expect(screen.getByText('removed from plan')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: /Show plan items sidebar/i })).toBeInTheDocument();

      const filterInput = screen.getByLabelText('Filter plan items');
      fireEvent.change(filterInput, { target: { value: 'no-such-item-xyz' } });
      expect(screen.getByText('No items match current filter.')).toBeInTheDocument();
      fireEvent.change(filterInput, { target: { value: '' } });

      // Leave a draft, then hit a 429 on Refresh and check formatted duration + draft notice
      const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
      fireEvent.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(planSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Unsaved draft' },
      });
      fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
      await flushMicrotasks();

      expect(screen.getByRole('heading', { name: 'Rate limit reached' })).toBeInTheDocument();
      expect(screen.getByText(/Wait 2m before explicitly retrying/i)).toBeInTheDocument();
      expect(screen.getByText(/Your unsaved edits are preserved/i)).toBeInTheDocument();

      // Advance past cooldown, click Retry, and verify Retry restores the item editor draft
      await act(async () => {
        vi.advanceTimersByTime(120_000);
      });
      await flushMicrotasks();
      const retryBtn = screen.getByRole('button', { name: 'Retry' });
      expect(retryBtn).toBeEnabled();
      fireEvent.click(retryBtn);
      await flushMicrotasks();

      const restoredPlanSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
      expect(within(restoredPlanSection).getByLabelText(/Item comment on/i)).toHaveValue(
        'Unsaved draft',
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it('flushes deferred pendingReloadRef after 429 cooldown with loading guard, settles concurrent write 429, and surfaces non-429 reload errors', async () => {
    vi.useFakeTimers();
    const flushMicrotasks = async () => {
      await act(async () => {
        for (let i = 0; i < 12; i += 1) {
          await Promise.resolve();
        }
      });
    };

    try {
      let currentView = makePlanView();
      let getCount = 0;
      let postCount = 0;
      let releaseFirstPost: (() => void) | null = null;
      let releaseAutoReload: (() => void) | null = null;
      let releaseConcurrentWrite429: (() => void) | null = null;
      let releaseMutationCooldownWrite: (() => void) | null = null;
      let failNextGet503 = false;

      vi.stubGlobal('EventSource', vi.fn());
      const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          const method = init?.method ?? 'GET';
          if (url.endsWith('/api/config')) {
            return jsonResponse({
              public_base: 'http://localhost/',
              api_base: 'http://localhost/api/',
              auth_required: false,
            });
          }
          if (url.endsWith('/api/auth/session')) {
            return jsonResponse(SESSION);
          }
          if (url === planApiBase && method === 'GET') {
            getCount += 1;
            if (getCount === 1) {
              return jsonResponse(currentView);
            }
            if (getCount === 2) {
              return new Response(
                JSON.stringify({
                  error: 'github_rate_limited',
                  message: 'Read throttled',
                  retry_after_seconds: 5,
                }),
                {
                  status: 429,
                  headers: { 'content-type': 'application/json', 'retry-after': '5' },
                },
              );
            }
            if (getCount === 3) {
              await new Promise<void>((resolve) => {
                releaseAutoReload = resolve;
              });
              return jsonResponse(currentView);
            }
            if (failNextGet503) {
              failNextGet503 = false;
              return jsonResponse({ error: 'backend_down', message: 'Reload failed 503' }, 503);
            }
            return jsonResponse(currentView);
          }
          if (url === `${planApiBase}/comments` && method === 'POST') {
            postCount += 1;
            const payload = JSON.parse(String(init?.body)) as {
              body: string;
              item_url: string;
              revision?: number;
            };
            if (postCount === 1) {
              await new Promise<void>((resolve) => {
                releaseFirstPost = resolve;
              });
              const created: ReviewComment = {
                id: 'e'.repeat(32),
                author: { kind: 'github', github_user_id: 7, login: 'alice' },
                content_version: 1,
                version: 1,
                body: payload.body,
                anchor: {
                  plan: { item_url: payload.item_url, revision: payload.revision, quote: null },
                  url: currentView.review.review.url,
                },
                replies: [],
                completed: false,
                created_at: '2026-12-11T00:05:00Z',
                updated_at: '2026-12-11T00:05:00Z',
              };
              currentView = {
                ...currentView,
                items: currentView.items.map((item) =>
                  item.url === PLAN_URL
                    ? { ...item, revision: item.revision + 1, content: `${item.content}\nReloaded line` }
                    : item,
                ),
                review: {
                  revision: 2,
                  review: {
                    ...currentView.review.review,
                    comments: [...currentView.review.review.comments, created],
                  },
                },
              };
              return jsonResponse({ ...currentView.review, comment_id: created.id });
            }
            if (postCount === 2) {
              await new Promise<void>((resolve) => {
                releaseConcurrentWrite429 = resolve;
              });
              return new Response(
                JSON.stringify({
                  error: 'github_rate_limited',
                  message: 'Write throttled',
                  retry_after_seconds: 10,
                }),
                {
                  status: 429,
                  headers: { 'content-type': 'application/json', 'retry-after': '10' },
                },
              );
            }
            if (postCount === 3) {
              await new Promise<void>((resolve) => {
                releaseMutationCooldownWrite = resolve;
              });
            }
            const created3: ReviewComment = {
              id: (postCount === 3 ? '0' : 'f').repeat(32),
              author: { kind: 'github', github_user_id: 7, login: 'alice' },
              content_version: 1,
              version: 1,
              body: payload.body,
              anchor: {
                plan: { item_url: payload.item_url, revision: payload.revision, quote: null },
                url: currentView.review.review.url,
              },
              replies: [],
              completed: false,
              created_at: '2026-12-11T00:06:00Z',
              updated_at: '2026-12-11T00:06:00Z',
            };
            currentView = {
              ...currentView,
              review: {
                revision: 3,
                review: {
                  ...currentView.review.review,
                  comments: [...currentView.review.review.comments, created3],
                },
              },
            };
            return jsonResponse({ ...currentView.review, comment_id: created3.id });
          }
          return jsonResponse({ error: 'unexpected', message: url }, 500);
        }),
      );

      render(<App />);
      await flushMicrotasks();
      expect(screen.getByText('Old line feedback')).toBeInTheDocument();
      expect(getCount).toBe(1);

      // Start three item comments: first succeeds during read 429 cooldown; second hits write 429 while auto-reload is in flight; third succeeds during mutation cooldown
      const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
      const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
      const taskSection = screen.getByRole('region', { name: /Task: t4/i });
      fireEvent.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(planSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Queued during cooldown' },
      });
      fireEvent.click(within(planSection).getByRole('button', { name: 'Save comment' }));

      fireEvent.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(noteSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Concurrent write 429' },
      });
      fireEvent.click(within(noteSection).getByRole('button', { name: 'Save comment' }));

      fireEvent.click(within(taskSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(taskSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Queued during mutation cooldown' },
      });
      fireEvent.click(within(taskSection).getByRole('button', { name: 'Save comment' }));
      await flushMicrotasks();

      // Trigger read 429 via Refresh while all three writes are in flight
      fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
      await flushMicrotasks();
      expect(screen.getByRole('heading', { name: 'Rate limit reached' })).toBeInTheDocument();
      expect(getCount).toBe(2);

      // First write finishes during active cooldown -> reloadPlanAfterMutation() queues pendingReloadRef without sending GET
      releaseFirstPost!();
      await flushMicrotasks();
      expect(getCount).toBe(2);

      // Advance past the 5s cooldown -> auto-reload fires GET #3 and marks loading (Retry + Refresh disabled)
      await act(async () => {
        vi.advanceTimersByTime(5_000);
      });
      await flushMicrotasks();
      expect(getCount).toBe(3);
      expect(screen.getByRole('button', { name: 'Retrying...' })).toBeDisabled();
      expect(screen.getByRole('button', { name: /Refresh/i })).toBeDisabled();

      // While GET #3 is in flight, second write hits 429 (App keeps rateLimitMode === 'read' until reload settles)
      releaseConcurrentWrite429!();
      await flushMicrotasks();

      // GET #3 settles -> settleCooldownAfterReload downgrades 'read' to 'mutation', revealing reloaded view & comment
      releaseAutoReload!();
      await flushMicrotasks();
      expect(screen.queryByRole('heading', { name: 'Rate limit reached' })).not.toBeInTheDocument();
      expect(screen.getByText('Queued during cooldown')).toBeInTheDocument();
      expect(screen.getByText('Reloaded line')).toBeInTheDocument();
      const remountedNoteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
      expect(screen.getByText(/Write throttled.*wait 10s/i)).toBeInTheDocument();
      expect(within(remountedNoteSection).getByRole('alert')).toHaveTextContent('Write throttled');

      // Third pre-429 write settles during active 'mutation' cooldown (planView !== null) -> queues pendingReloadRef
      releaseMutationCooldownWrite!();
      await flushMicrotasks();
      expect(getCount).toBe(3);

      // Advance past the 10s write cooldown -> flushes pendingReloadRef via reloadPlanAfterMutation() (GET #4)
      await act(async () => {
        vi.advanceTimersByTime(10_000);
      });
      await flushMicrotasks();
      expect(getCount).toBe(4);
      expect(screen.getByText('Queued during mutation cooldown')).toBeInTheDocument();

      // Verify non-429 reloadPlanAfterMutation error surfaces in banner
      failNextGet503 = true;
      fireEvent.change(within(remountedNoteSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Trigger reload 503' },
      });
      fireEvent.click(within(remountedNoteSection).getByRole('button', { name: 'Save comment' }));
      await flushMicrotasks();
      expect(screen.getByText(/Reload failed 503/i)).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Reload plan' })).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('guards loadPlan and reloadPlanAfterMutation against stale revisions, keeps newer line composer on closeOnSuccess, and deduplicates attachment CID labels', async () => {
    const pngAttComment: ReviewComment = {
      id: 'a'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Attachment label check',
      anchor: {
        plan: { item_url: PNG_ATT_URL, quote: null },
        url: `http://localhost${buildPlanUrl('http://localhost/', PLAN_URL)}`,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const baseView = makePlanView();
    const initialView = makePlanView({
      review: {
        ...baseView.review,
        review: {
          ...baseView.review.review,
          comments: [...baseView.review.review.comments, pngAttComment],
        },
      },
    });

    let getCount = 0;
    let releaseStaleRefresh: (() => void) | null = null;
    let releaseL1Post: (() => void) | null = null;
    let releaseStaleReloadAfterMutation: (() => void) | null = null;

    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          getCount += 1;
          if (getCount === 1) {
            return jsonResponse(initialView);
          }
          if (getCount === 2) {
            await new Promise<void>((resolve) => {
              releaseStaleRefresh = resolve;
            });
            // Stale rev 1 arrives after concurrent write already committed rev 2
            return jsonResponse(initialView);
          }
          await new Promise<void>((resolve) => {
            releaseStaleReloadAfterMutation = resolve;
          });
          // Stale rev 1 in reloadPlanAfterMutation must also be ignored
          return jsonResponse(initialView);
        }
        if (url === `${planApiBase}/comments` && method === 'POST') {
          const payload = JSON.parse(String(init?.body)) as {
            body: string;
            item_url: string;
            revision?: number;
            lines?: { start: number; end: number };
          };
          await new Promise<void>((resolve) => {
            releaseL1Post = resolve;
          });
          const created: ReviewComment = {
            id: 'b'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: payload.body,
            anchor: {
              plan: {
                item_url: payload.item_url,
                revision: payload.revision,
                lines: payload.lines,
                quote: payload.lines
                  ? { start: payload.lines.start, end: payload.lines.end, text: 'line' }
                  : null,
              },
              url: initialView.review.review.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:05:00Z',
            updated_at: '2026-12-11T00:05:00Z',
          };
          return jsonResponse({
            revision: 2,
            comment_id: created.id,
            review: {
              ...initialView.review.review,
              comments: [...initialView.review.review.comments, created],
            },
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Attachment label check')).toBeInTheDocument();

    // thalia-F6: Attachment comment header shows shortCidLabel once (no "label (label)" duplication)
    const attCommentCard = screen.getByText('Attachment label check').closest('article')!;
    const attAnchorText = attCommentCard.querySelector('.rv-comment-anchor-meta')?.textContent ?? '';
    expect(attAnchorText).toContain('cid:media:…/11111111…111111');
    expect(attAnchorText).not.toContain('(cid:media:');

    // Start Refresh (GET #2, will resolve late with stale rev 1)
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(getCount).toBe(2));

    // Start L1 line comment while GET #2 is in flight, then open a line composer on another item before L1 POST resolves
    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'L1 feedback');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));

    await user.click(
      within(noteSection).getByRole('button', { name: 'Select line 1 of t2-api-contract' }),
    );
    const noteLineBox = within(noteSection).getByLabelText('Comment on L1');
    await user.type(noteLineBox, 'Note L1 draft kept');

    // L1 POST resolves with rev 2 while Refresh GET #2 is still in flight; Note L1 composer must remain open
    await act(async () => {
      releaseL1Post!();
      await Promise.resolve();
    });
    expect(
      await within(planSection).findByText('L1 feedback', { selector: '.rv-comment-body p' }),
    ).toBeInTheDocument();
    expect(within(noteSection).getByLabelText('Comment on L1')).toHaveValue('Note L1 draft kept');

    // Stale rev 1 from Refresh (loadPlan) and from reloadPlanAfterMutation must NOT wipe rev 2 comment
    releaseStaleRefresh!();
    await waitFor(() => expect(getCount).toBe(3));
    expect(screen.getByText('L1 feedback')).toBeInTheDocument();
    // Overlapping reloadPlanAfterMutation (GET #3) is still in flight, so Refresh stays disabled
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();

    releaseStaleReloadAfterMutation!();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled());
    expect(screen.getByText('L1 feedback')).toBeInTheDocument();
  });

  it('reloads the plan with the new token when the link token changes', async () => {
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const first = makePlanView();
    const second: PlanReviewView = {
      ...first,
      items: first.items.map((item) =>
        item.kind === 'index' ? { ...item, title: 'Second Token Plan' } : item,
      ),
    };
    const seen: (string | null)[] = [];
    let releaseSecond: (() => void) | null = null;
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiBase && method === 'GET') {
        const token = new Headers(init?.headers).get('X-Review-Token');
        seen.push(token);
        if (token === 'second') {
          await new Promise<void>((resolve) => {
            releaseSecond = resolve;
          });
          return jsonResponse(second);
        }
        return jsonResponse(first);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });
    const planPath = buildPlanUrl('http://localhost/', PLAN_URL);
    window.history.replaceState(null, '', `${planPath}?token=first`);

    render(<App />);
    await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });
    expect(seen).toEqual(['first']);

    act(() => {
      window.history.pushState(null, '', `${planPath}?token=second`);
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    await waitFor(() => expect(seen).toEqual(['first', 'second']));
    // While the new token's read is in flight, the plan read with the old token is gone.
    expect(screen.queryByRole('region', { name: 'Plan: Plan Review Tooling' })).toBeNull();
    await act(async () => {
      releaseSecond!();
    });
    await screen.findByRole('region', { name: 'Plan: Second Token Plan' });
  });

  it('loads a plan opened during a read cooldown once the cooldown ends', async () => {
    vi.useFakeTimers();
    const flushMicrotasks = async () => {
      await act(async () => {
        for (let i = 0; i < 12; i += 1) {
          await Promise.resolve();
        }
      });
    };
    try {
      const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
      const seen: (string | null)[] = [];
      stubPlanFetch(async (url, method, init) => {
        if (url === planApiBase && method === 'GET') {
          const token = new Headers(init?.headers).get('X-Review-Token');
          seen.push(token);
          if (token === 'first') {
            return new Response(
              JSON.stringify({ error: 'rate_limited', message: 'Slow down', retry_after_seconds: 5 }),
              { status: 429, headers: { 'content-type': 'application/json', 'retry-after': '5' } },
            );
          }
          return jsonResponse(makePlanView());
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      });
      const planPath = buildPlanUrl('http://localhost/', PLAN_URL);
      window.history.replaceState(null, '', `${planPath}?token=first`);

      render(<App />);
      await flushMicrotasks();
      expect(screen.getByRole('heading', { name: 'Rate limit reached' })).toBeInTheDocument();

      // A new token remounts the workspace during the cooldown: its first read waits.
      act(() => {
        window.history.pushState(null, '', `${planPath}?token=second`);
        window.dispatchEvent(new PopStateEvent('popstate'));
      });
      await flushMicrotasks();
      expect(seen).toEqual(['first']);

      await act(async () => {
        vi.advanceTimersByTime(5_000);
      });
      await flushMicrotasks();
      expect(seen).toEqual(['first', 'second']);
      expect(screen.getByRole('region', { name: 'Plan: Plan Review Tooling' })).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('says attachments are not configured when the server has no attachment origin', async () => {
    const base = makePlanView();
    // What a hosted server without --attachment-base answers: eligible, but nowhere to load from.
    const view: PlanReviewView = {
      ...base,
      attachments_enabled: false,
      attachments: base.attachments.map((att) => ({ ...att, href: null })),
    };
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    stubPlanFetch(async (url, method) => {
      if (url === planApiBase && method === 'GET') {
        return jsonResponse(view);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    render(<App />);
    const htmlCard = await screen.findByRole('region', { name: /Attachment .*b9756446/i });
    const pngCard = screen.getByRole('region', { name: /Attachment .*11111111/i });
    for (const card of [htmlCard, pngCard]) {
      expect(within(card).getByText('not configured')).toBeInTheDocument();
      expect(
        within(card).getByText("Attachments aren't configured on this review server"),
      ).toBeInTheDocument();
      expect(within(card).getByRole('button', { name: 'Comment on attachment' })).toBeInTheDocument();
    }
    expect(screen.queryByAltText(/Attachment preview for/i)).toBeNull();
    // Nothing points at the old same-origin attachment route.
    for (const link of screen.queryAllByRole('link')) {
      expect(link.getAttribute('href') ?? '').not.toContain('/attachment');
    }
    // The oversized PDF still explains its own reason.
    expect(screen.getByText('Attachment exceeds preview size limit')).toBeInTheDocument();
  });

  it('shows transient retry message for unavailable attachments (not no-preview) and allows commenting on them', async () => {
    const unavailableUrl =
      'cid:media:pantheon%2Fdaedalus/ayLHiQ/3333333333333333333333333333333333333333333333333333333333333333';
    const missingUrl =
      'cid:media:pantheon%2Fdaedalus/ayLHiQ/4444444444444444444444444444444444444444444444444444444444444444';
    const baseView = makePlanView();
    let currentView: PlanReviewView = {
      ...baseView,
      attachments: [
        {
          url: unavailableUrl,
          mime_type: null,
          size: null,
          eligible: false,
          preview: 'none',
          reason: 'unavailable',
          referenced_by: [TASK_URL],
          href: null,
        },
        {
          url: missingUrl,
          mime_type: null,
          size: null,
          eligible: false,
          preview: 'none',
          reason: 'missing',
          referenced_by: [NOTE_URL],
          href: null,
        },
      ],
    };

    const postedPayloads: Array<{
      generation: string;
      body: string;
      item_url: string;
      revision?: number;
      lines?: { start: number; end: number };
    }> = [];

    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          return jsonResponse(currentView);
        }
        if (url === `${planApiBase}/comments` && method === 'POST') {
          const payload = JSON.parse(String(init?.body)) as {
            generation: string;
            body: string;
            item_url: string;
            revision?: number;
            lines?: { start: number; end: number };
          };
          postedPayloads.push(payload);
          const created: ReviewComment = {
            id: 'd'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: payload.body,
            anchor: {
              plan: { item_url: payload.item_url, quote: null },
              url: currentView.review.review.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:05:00Z',
            updated_at: '2026-12-11T00:05:00Z',
          };
          currentView = {
            ...currentView,
            review: {
              revision: 2,
              review: {
                ...currentView.review.review,
                comments: [...currentView.review.review.comments, created],
              },
            },
          };
          return jsonResponse({ ...currentView.review, comment_id: created.id });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByText('Attachment temporarily unavailable')).toBeInTheDocument();
    const unavailableSection = screen.getByRole('region', {
      name: /Attachment cid:media:…\/33333333…333333/,
    });
    expect(within(unavailableSection).getByText(/can't be read right now — retry/i)).toBeInTheDocument();
    expect(within(unavailableSection).queryByText(/Preview not available/i)).not.toBeInTheDocument();
    expect(within(unavailableSection).queryByText(/metadata only/i)).not.toBeInTheDocument();

    // Missing attachment still displays its distinct missing copy
    const missingSection = screen.getByRole('region', {
      name: /Attachment cid:media:…\/44444444…444444/,
    });
    expect(within(missingSection).getByText('Attachment missing from store')).toBeInTheDocument();

    // Commenting on an unavailable attachment behaves like missing (attachment-level comment, no revision/lines)
    await user.click(
      within(unavailableSection).getByRole('button', { name: 'Comment on attachment' }),
    );
    await user.type(
      within(unavailableSection).getByLabelText(/Attachment comment on/i),
      'Check attachment store permissions',
    );
    await user.click(within(unavailableSection).getByRole('button', { name: 'Save comment' }));

    expect(
      await within(unavailableSection).findByText('Check attachment store permissions'),
    ).toBeInTheDocument();
    expect(postedPayloads).toEqual([
      {
        generation: currentView.review.review.generation,
        body: 'Check attachment store permissions',
        item_url: unavailableUrl,
      },
    ]);
  });

  it('clears planLoading when overlapping plan GETs hit 429, clears stale planError on reloadPlanAfterMutation, and avoids nested alerts in the rate-limit card', async () => {
    vi.useFakeTimers();
    const flushMicrotasks = async () => {
      await act(async () => {
        for (let i = 0; i < 12; i += 1) {
          await Promise.resolve();
        }
      });
    };

    try {
      let currentView = makePlanView();
      let getCount = 0;
      let postCount = 0;
      let releaseNewerGet429: (() => void) | null = null;
      let olderGetAborted = false;

      vi.stubGlobal('EventSource', vi.fn());
      const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          const method = init?.method ?? 'GET';
          if (url.endsWith('/api/config')) {
            return jsonResponse({
              public_base: 'http://localhost/',
              api_base: 'http://localhost/api/',
              auth_required: false,
            });
          }
          if (url.endsWith('/api/auth/session')) {
            return jsonResponse(SESSION);
          }
          if (url === planApiBase && method === 'GET') {
            getCount += 1;
            if (getCount === 1) {
              return jsonResponse(currentView);
            }
            if (getCount === 2) {
              return jsonResponse({ error: 'backend_down', message: 'Stale reload error 503' }, 503);
            }
            if (getCount === 3) {
              return new Promise<Response>((_, reject) => {
                if (init?.signal?.aborted) {
                  olderGetAborted = true;
                  reject(new DOMException('Aborted', 'AbortError'));
                  return;
                }
                init?.signal?.addEventListener('abort', () => {
                  olderGetAborted = true;
                  reject(new DOMException('Aborted', 'AbortError'));
                });
              });
            }
            if (getCount === 4) {
              await new Promise<void>((resolve) => {
                releaseNewerGet429 = resolve;
              });
              return new Response(
                JSON.stringify({
                  error: 'github_rate_limited',
                  message: 'Read throttled',
                  retry_after_seconds: 5,
                }),
                {
                  status: 429,
                  headers: { 'content-type': 'application/json', 'retry-after': '5' },
                },
              );
            }
            return jsonResponse({ error: 'backend_down', message: 'Retry failed 503' }, 503);
          }
          if (url === `${planApiBase}/comments` && method === 'POST') {
            postCount += 1;
            const payload = JSON.parse(String(init?.body)) as {
              body: string;
              item_url: string;
              revision?: number;
            };
            const created: ReviewComment = {
              id: String(postCount).repeat(32),
              author: { kind: 'github', github_user_id: 7, login: 'alice' },
              content_version: 1,
              version: 1,
              body: payload.body,
              anchor: {
                plan: { item_url: payload.item_url, revision: payload.revision, quote: null },
                url: currentView.review.review.url,
              },
              replies: [],
              completed: false,
              created_at: '2026-12-11T00:05:00Z',
              updated_at: '2026-12-11T00:05:00Z',
            };
            currentView = {
              ...currentView,
              review: {
                revision: currentView.review.revision + 1,
                review: {
                  ...currentView.review.review,
                  comments: [...currentView.review.review.comments, created],
                },
              },
            };
            return jsonResponse({ ...currentView.review, comment_id: created.id });
          }
          return jsonResponse({ error: 'unexpected', message: url }, 500);
        }),
      );

      render(<App />);
      await flushMicrotasks();
      expect(screen.getByText('Old line feedback')).toBeInTheDocument();

      // Mutation #1 triggers reloadPlanAfterMutation() GET #2 -> 503 sets planError banner
      const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
      const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
      fireEvent.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(planSection).getByLabelText(/Item comment on/i), {
        target: { value: 'First comment' },
      });
      fireEvent.click(within(planSection).getByRole('button', { name: 'Save comment' }));
      await flushMicrotasks();
      expect(screen.getByText(/Stale reload error 503/i)).toBeInTheDocument();

      // Mutation #2 starts reloadPlanAfterMutation() GET #3 (clears stale 503 planError on start)
      fireEvent.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(noteSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Second comment' },
      });
      fireEvent.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
      await flushMicrotasks();
      expect(getCount).toBe(3);
      expect(screen.queryByText(/Stale reload error 503/i)).not.toBeInTheDocument();

      // Mutation #3 starts overlapping reloadPlanAfterMutation() GET #4 sharing the same epoch
      const taskSection = screen.getByRole('region', { name: /Task: t4/i });
      fireEvent.click(within(taskSection).getByRole('button', { name: 'Comment on item' }));
      fireEvent.change(within(taskSection).getByLabelText(/Item comment on/i), {
        target: { value: 'Third comment' },
      });
      fireEvent.click(within(taskSection).getByRole('button', { name: 'Save comment' }));
      await flushMicrotasks();
      expect(getCount).toBe(4);

      // Latest GET #4 hits 429 -> bumps read epoch and aborts overlapping GET #3; seq-owned finally clears planLoading
      releaseNewerGet429!();
      await flushMicrotasks();
      expect(olderGetAborted).toBe(true);

      const rateLimitCard = screen
        .getByRole('heading', { name: 'Rate limit reached' })
        .closest('section')!;
      expect(rateLimitCard).toHaveAttribute('role', 'alert');
      expect(rateLimitCard.querySelectorAll('[role="alert"]')).toHaveLength(0);
      expect(within(rateLimitCard).queryByText(/Stale reload error 503/i)).not.toBeInTheDocument();
      expect(within(rateLimitCard).getAllByText(/Read throttled/i)).toHaveLength(1);

      // After cooldown expires, Retry and header Refresh are enabled (not stuck in Retrying...)
      await act(async () => {
        vi.advanceTimersByTime(5_000);
      });
      await flushMicrotasks();
      const retryButton = screen.getByRole('button', { name: 'Retry' });
      expect(retryButton).toBeEnabled();
      expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

      // Subsequent non-429 Retry error renders inline inside rate-limit card without nested role="alert"
      fireEvent.click(retryButton);
      await flushMicrotasks();
      expect(getCount).toBe(5);
      const updatedCard = screen
        .getByRole('heading', { name: 'Rate limit reached' })
        .closest('section')!;
      expect(within(updatedCard).getByText(/Retry failed 503/i)).toBeInTheDocument();
      expect(updatedCard.querySelectorAll('[role="alert"]')).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not clear the replacement workspace loading flag when an unmounted plan GET settles after plan-to-plan navigation', async () => {
    const planBUrl = 'cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling-b';
    const planAView = makePlanView();
    const planBView: PlanReviewView = {
      ...makePlanView(),
      items: [
        {
          url: planBUrl,
          kind: 'index',
          title: 'Plan B Review',
          content: '# Plan B\nSecond plan body',
          revision: 1,
        },
      ],
      attachments: [],
      review: {
        revision: 1,
        review: {
          ...planAView.review.review,
          target: { kind: 'plan', plan_url: planBUrl },
          generation: 'gen-plan-b',
          comments: [],
        },
      },
      stale_comments: {},
    };

    const planAApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const planBApiUrl = `http://localhost/api/plans/${encodeURIComponent(planBUrl)}`;
    let releasePlanAGet: (() => void) | null = null;
    let releasePlanBGet: (() => void) | null = null;

    vi.stubGlobal('EventSource', vi.fn());
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planAApiUrl && method === 'GET') {
          await new Promise<void>((resolve) => {
            releasePlanAGet = resolve;
          });
          return jsonResponse(planAView);
        }
        if (url === planBApiUrl && method === 'GET') {
          await new Promise<void>((resolve) => {
            releasePlanBGet = resolve;
          });
          return jsonResponse(planBView);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await waitFor(() => expect(releasePlanAGet).not.toBeNull());
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();

    // Navigate directly from Plan A to Plan B while Plan A's GET is still pending
    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', planBUrl));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    await waitFor(() => expect(releasePlanBGet).not.toBeNull());
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();

    // Settling the unmounted Plan A GET must NOT clear Plan B's Refresh busy state
    releasePlanAGet!();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();

    // Settling Plan B's GET finishes loading and enables Refresh
    releasePlanBGet!();
    expect(await screen.findByRole('region', { name: 'Plan: Plan B Review' })).toBeInTheDocument();
    expect(screen.getByText('Second plan body')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();
  });

  it('keeps fragment-only GFM footnote and backlink anchors in the current tab while opening external links in a new tab', () => {
    const content = [
      'Footnote usage[^1] and [External](https://example.com).',
      '',
      '[^1]: Footnote explanation.',
    ].join('\n');

    const prevBase = document.querySelector('base')?.getAttribute('href') ?? null;
    const prevPath = window.location.pathname + window.location.search + window.location.hash;
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/r/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(
      null,
      '',
      '/r/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling',
    );

    try {
      render(<PlanMarkdown content={content} />);

      const expectedPageUrl = window.location.href.split('#')[0];
      const footnoteLink = screen.getByRole('link', { name: '1' }) as HTMLAnchorElement;
      expect(footnoteLink.href).toMatch(
        new RegExp(`^${expectedPageUrl.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}#user-content-`),
      );
      expect(footnoteLink.href).not.toContain('http://localhost/r/#');
      expect(footnoteLink).not.toHaveAttribute('target');
      expect(footnoteLink).not.toHaveAttribute('rel');

      const backlink = screen.getByRole('link', { name: /Back to/i }) as HTMLAnchorElement;
      expect(backlink.href).toMatch(
        new RegExp(`^${expectedPageUrl.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}#user-content-`),
      );
      expect(backlink.href).not.toContain('http://localhost/r/#');
      expect(backlink).not.toHaveAttribute('target');
      expect(backlink).not.toHaveAttribute('rel');

      const external = screen.getByRole('link', { name: 'External' });
      expect(external).toHaveAttribute('href', 'https://example.com');
      expect(external).toHaveAttribute('target', '_blank');
      expect(external).toHaveAttribute('rel', 'noopener noreferrer');

      // Multiple rendered cards with footnotes must not emit duplicate DOM ids or dangling aria-describedby
      const { container } = render(
        <>
          <div data-testid="md-card-1">
            <PlanMarkdown content={content} />
          </div>
          <div data-testid="md-card-2">
            <PlanMarkdown content={content} />
          </div>
        </>,
      );
      const allIds = Array.from(container.querySelectorAll('[id]')).map((el) => el.id);
      expect(allIds.length).toBeGreaterThanOrEqual(6);
      expect(new Set(allIds).size).toBe(allIds.length);

      const card1 = within(within(container).getByTestId('md-card-1'));
      const card2 = within(within(container).getByTestId('md-card-2'));
      const heading1 = card1.getByRole('heading', { name: 'Footnotes' });
      const heading2 = card2.getByRole('heading', { name: 'Footnotes' });
      expect(heading1.id).not.toBe('footnote-label');
      expect(heading2.id).not.toBe('footnote-label');
      expect(heading1.id).not.toBe(heading2.id);
      expect(card1.getByRole('link', { name: '1' })).toHaveAttribute('aria-describedby', heading1.id);
      expect(card2.getByRole('link', { name: '1' })).toHaveAttribute('aria-describedby', heading2.id);
    } finally {
      window.history.replaceState(null, '', prevPath || '/');
      if (prevBase !== null) {
        base.href = prevBase;
      } else {
        base.remove();
      }
    }
  });

  it('keeps line comments from a different item revision detached with stored quote even when applyReviewOnly runs before follow-up GET', async () => {
    const baseView = makePlanView();
    const initialView: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === TASK_URL
          ? { ...item, revision: 1, content: 'Task line 1\nTask line 2' }
          : item,
      ),
      review: {
        revision: 1,
        review: {
          ...baseView.review.review,
          comments: [
            {
              ...baseView.review.review.comments[0],
              body: 'Current rev 1 comment',
              anchor: {
                plan: {
                  item_url: TASK_URL,
                  revision: 1,
                  lines: { start: 1, end: 1 },
                  quote: { start: 1, end: 1, text: 'Task line 1' },
                },
                url: baseView.review.review.url,
              },
            },
          ],
        },
      },
      stale_comments: {},
    };

    const otherReviewerComment: ReviewComment = {
      id: '9'.repeat(32),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      content_version: 1,
      version: 1,
      body: 'From task rev 2',
      anchor: {
        plan: {
          item_url: TASK_URL,
          revision: 2,
          lines: { start: 1, end: 1 },
          quote: { start: 1, end: 1, text: 'Revised task line 1' },
        },
        url: baseView.review.review.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:03:00Z',
      updated_at: '2026-12-11T00:03:00Z',
    };

    let getCount = 0;
    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          getCount += 1;
          if (getCount === 1) {
            return jsonResponse(initialView);
          }
          return jsonResponse({ error: 'backend_down', message: 'Follow-up GET failed' }, 503);
        }
        if (url.endsWith('/replies') && method === 'POST') {
          return jsonResponse({
            revision: 2,
            review: {
              ...initialView.review.review,
              comments: [...initialView.review.review.comments, otherReviewerComment],
            },
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Current rev 1 comment')).toBeInTheDocument();

    const taskCard = screen.getByRole('region', { name: 'Task: T4: review-web plan review page' });
    const rev1Article = screen.getByText('Current rev 1 comment').closest('article')!;
    await user.click(within(rev1Article).getByRole('button', { name: 'Reply' }));
    await user.type(within(rev1Article).getByLabelText('Write a reply'), 'Ack');
    await user.click(within(rev1Article).getByRole('button', { name: 'Add reply' }));

    expect(await screen.findByText('From task rev 2')).toBeInTheDocument();
    expect(await screen.findByText(/Follow-up GET failed/i)).toBeInTheDocument();

    // Must stay detached in top annotations with stored quote and stale indicator, never inline on rev 1
    const detachedWrap = taskCard.querySelector('.rv-file-annotations') as HTMLElement;
    expect(detachedWrap).not.toBeNull();
    const detachedArticle = within(detachedWrap).getByText('From task rev 2').closest('article')!;
    expect(within(detachedArticle).getByText('Item changed since comment')).toBeInTheDocument();
    expect(within(detachedArticle).getByLabelText('Stored quoted lines')).toHaveTextContent(
      'Revised task line 1',
    );
    expect(
      within(taskCard.querySelector('.rv-plan-inline-thread') as HTMLElement).queryByText(
        'From task rev 2',
      ),
    ).not.toBeInTheDocument();
  });

  it('fences superseded full-view GET results and submit-conflict refreshes by load sequence', async () => {
    const baseView = makePlanView();
    const viewRev2Task2: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === TASK_URL ? { ...item, revision: 2, content: 'Task rev 2 body' } : item,
      ),
      review: {
        ...baseView.review,
        revision: 2,
      },
    };
    const viewOlderTask1SameReviewRev2: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === TASK_URL ? { ...item, revision: 1, content: 'Task rev 1 stale body' } : item,
      ),
      review: {
        ...baseView.review,
        revision: 2,
      },
    };

    let getCount = 0;
    let releaseSupersededGet: (() => void) | null = null;
    let releaseSupersededConflictGet: (() => void) | null = null;

    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          getCount += 1;
          if (getCount === 1) {
            return jsonResponse(baseView);
          }
          if (getCount === 2) {
            // POST /comments reloadPlanAfterMutation GET (superseded by Refresh GET #3)
            await new Promise<void>((resolve) => {
              releaseSupersededGet = resolve;
            });
            return jsonResponse(viewOlderTask1SameReviewRev2);
          }
          if (getCount === 3) {
            // Refresh GET resolves first with task rev 2
            return jsonResponse(viewRev2Task2);
          }
          if (getCount === 4) {
            // Submit 409 conflict refresh GET (superseded by Refresh GET #5)
            await new Promise<void>((resolve) => {
              releaseSupersededConflictGet = resolve;
            });
            return jsonResponse({ ...viewRev2Task2, review: { ...viewRev2Task2.review, revision: 5 } });
          }
          return jsonResponse({ ...viewRev2Task2, review: { ...viewRev2Task2.review, revision: 6 } });
        }
        if (url === `${planApiBase}/comments` && method === 'POST') {
          return jsonResponse({
            ...baseView.review,
            revision: 2,
            comment_id: baseView.review.review.comments[0].id,
          });
        }
        if (url === `${planApiBase}/submit` && method === 'POST') {
          return jsonResponse({ error: 'revision_conflict', message: 'Stale submit' }, 409);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    // Create comment -> triggers reloadPlanAfterMutation (GET #2, held open)
    const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Trigger reload');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(releaseSupersededGet).not.toBeNull());

    // Create comment #2 -> triggers newer reloadPlanAfterMutation (GET #3) which resolves immediately with Task rev 2
    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Trigger newer reload');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await screen.findByText('Task rev 2 body')).toBeInTheDocument();

    // Releasing superseded GET #2 (same review rev 2, older task rev 1) must NOT overwrite Task rev 2
    await act(async () => {
      releaseSupersededGet!();
      await Promise.resolve();
    });
    expect(screen.getByText('Task rev 2 body')).toBeInTheDocument();
    expect(screen.queryByText('Task rev 1 stale body')).not.toBeInTheDocument();

    // Submit hits 409 and starts conflict GET #4 (held open); Refresh GET #5 (new epoch) supersedes it
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => expect(releaseSupersededConflictGet).not.toBeNull());
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(getCount).toBe(5));

    await act(async () => {
      releaseSupersededConflictGet!();
      await Promise.resolve();
    });
    expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();
  });

  it('guards 409 submit-conflict refresh against same-epoch superseding reloads, unchanged revisions, and 503 failures while surfacing the rejected submit', async () => {
    const baseView = makePlanView();
    const viewWithRev = (rev: number, taskRev = 2, taskBody = 'Task rev 2 fresh body'): PlanReviewView => ({
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === TASK_URL ? { ...item, revision: taskRev, content: taskBody } : item,
      ),
      review: {
        ...baseView.review,
        revision: rev,
      },
    });

    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    let getCount = 0;
    let nextCommentRev = 2;
    let conflictGetGate: ReturnType<typeof deferred<Response>> | null = null;
    let newerReloadGate: ReturnType<typeof deferred<Response>> | null = null;
    let olderReloadGate: ReturnType<typeof deferred<Response>> | null = null;
    let holdNextCommentReload = false;
    let holdNextSubmitConflictGet = false;
    let holdOlderReloadGet = false;

    stubPlanFetch(async (url, method) => {
      if (url === planApiBase && method === 'GET') {
        getCount += 1;
        if (getCount === 1) {
          return jsonResponse(baseView);
        }
        if (holdNextSubmitConflictGet) {
          holdNextSubmitConflictGet = false;
          conflictGetGate = deferred<Response>();
          return conflictGetGate.promise;
        }
        if (holdNextCommentReload) {
          holdNextCommentReload = false;
          newerReloadGate = deferred<Response>();
          return newerReloadGate.promise;
        }
        if (holdOlderReloadGet) {
          holdOlderReloadGet = false;
          olderReloadGate = deferred<Response>();
          return olderReloadGate.promise;
        }
        return jsonResponse(viewWithRev(nextCommentRev));
      }
      if (url === `${planApiBase}/comments` && method === 'POST') {
        return jsonResponse({
          ...baseView.review,
          revision: nextCommentRev,
          comment_id: baseView.review.review.comments[0].id,
        });
      }
      if (url === `${planApiBase}/submit` && method === 'POST') {
        return jsonResponse({ error: 'revision_conflict', message: 'Stale submit' }, 409);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });

    // Case 1: Same-epoch reloadPlanAfterMutation (GET #3) supersedes 409 conflict refresh (GET #2).
    // GET #2 resolves with same review rev 2 and older task rev 1; guard must prevent view overwrite,
    // while rejected Submit still surfaces Submit conflict banner.
    holdNextSubmitConflictGet = true;
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => expect(conflictGetGate).not.toBeNull());

    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Same-epoch comment');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    expect(await screen.findByText('Task rev 2 fresh body')).toBeInTheDocument();

    await act(async () => {
      conflictGetGate!.resolve(
        jsonResponse(viewWithRev(2, 1, 'Task rev 1 stale conflict body')),
      );
      await Promise.resolve();
    });
    expect(screen.getByText('Task rev 2 fresh body')).toBeInTheDocument();
    expect(screen.queryByText('Task rev 1 stale conflict body')).not.toBeInTheDocument();
    expect(screen.getByText(/Submit conflict detected \(revision 1 → 2\)/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    // Case 2: Superseded 409 conflict refresh resolves with HTTP 503 while newer same-epoch reload
    // (rev 3) is in flight -> no leaked 503 error, Refresh stays disabled until newer GET finishes,
    // and rejected Submit still surfaces Submit conflict banner (revision 2 → 3).
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    conflictGetGate = null;
    holdNextSubmitConflictGet = true;
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => expect(conflictGetGate).not.toBeNull());

    nextCommentRev = 3;
    holdNextCommentReload = true;
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Second concurrent');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(newerReloadGate).not.toBeNull());
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();

    await act(async () => {
      conflictGetGate!.resolve(
        jsonResponse({ error: 'unavailable', message: 'Stale 409 refresh 503' }, 503),
      );
      await Promise.resolve();
    });
    expect(screen.queryByText(/Stale 409 refresh 503/i)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();
    expect(screen.getByText(/Submit conflict detected \(revision 2 → 3\)/i)).toBeInTheDocument();

    await act(async () => {
      newerReloadGate!.resolve(jsonResponse(viewWithRev(3)));
      await Promise.resolve();
    });
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    // Case 3 (thalia-fe-F3): Superseded 409 conflict refresh resolves HTTP 503 when concurrent comment
    // keeps reviewRevisionRef === expectedRevision (3) -> must show plain 409 error, not "3 → 3" banner.
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    conflictGetGate = null;
    newerReloadGate = null;
    holdNextSubmitConflictGet = true;
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => expect(conflictGetGate).not.toBeNull());

    holdNextCommentReload = true;
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Unchanged rev reload');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(newerReloadGate).not.toBeNull());

    await act(async () => {
      conflictGetGate!.resolve(
        jsonResponse({ error: 'unavailable', message: 'Superseded 503 same rev' }, 503),
      );
      await Promise.resolve();
    });
    expect(screen.queryByText(/Superseded 503 same rev/i)).not.toBeInTheDocument();
    expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    expect(screen.getByText('Stale submit')).toBeInTheDocument();

    nextCommentRev = 4;
    await act(async () => {
      newerReloadGate!.resolve(jsonResponse(viewWithRev(4)));
      await Promise.resolve();
    });
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    // Case 4 (nemesis-g3-F4): Superseded 409 conflict refresh SUCCEEDS BEFORE concurrent reload,
    // while reviewRevisionRef is still expectedRevision (4) -> must show plain 409 error, not "4 → 4".
    conflictGetGate = null;
    newerReloadGate = null;
    holdNextSubmitConflictGet = true;
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => expect(conflictGetGate).not.toBeNull());

    holdNextCommentReload = true;
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Slow superseding reload');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(newerReloadGate).not.toBeNull());

    await act(async () => {
      conflictGetGate!.resolve(jsonResponse(viewWithRev(5, 1, 'Task rev 1 superseded body')));
      await Promise.resolve();
    });
    expect(screen.queryByText('Task rev 1 superseded body')).not.toBeInTheDocument();
    expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    expect(screen.getByText('Stale submit')).toBeInTheDocument();

    await act(async () => {
      newerReloadGate!.resolve(jsonResponse(viewWithRev(5)));
      await Promise.resolve();
    });
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    // Case 5 (thalia-fe-F4): Same-epoch older reloadPlanAfterMutation GET resolving HTTP 503
    // after newer reloadPlanAfterMutation GET succeeded must NOT show an error banner.
    holdOlderReloadGet = true;
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Older reload');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(olderReloadGate).not.toBeNull());

    nextCommentRev = 6;
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Newer reload');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    await act(async () => {
      olderReloadGate!.resolve(
        jsonResponse({ error: 'unavailable', message: 'Older reload 503' }, 503),
      );
      await Promise.resolve();
    });
    expect(screen.queryByText(/Older reload 503/i)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    // Case 6 (thalia-F2): Latest 409 conflict refresh applies (applied === true),
    // but refreshed revision still equals expectedRevision (6) -> plain 409 error, no "6 → 6" banner.
    conflictGetGate = null;
    holdNextSubmitConflictGet = true;
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => expect(conflictGetGate).not.toBeNull());

    await act(async () => {
      conflictGetGate!.resolve(jsonResponse(viewWithRev(6, 2, 'Task rev 2 applied same rev')));
      await Promise.resolve();
    });
    expect(screen.getByText('Task rev 2 applied same rev')).toBeInTheDocument();
    expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    expect(screen.getByText('Stale submit')).toBeInTheDocument();
  });

  it('blocks moving a line draft range while its save is in flight while keeping other drafts usable', async () => {
    const currentView = makePlanView();
    let releasePost: (() => void) | null = null;
    const postedRanges: Array<{ start: number; end: number }> = [];

    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          return jsonResponse(currentView);
        }
        if (url === `${planApiBase}/comments` && method === 'POST') {
          const payload = JSON.parse(String(init?.body)) as {
            lines?: { start: number; end: number };
            body: string;
          };
          if (payload.lines) {
            postedRanges.push(payload.lines);
          }
          await new Promise<void>((resolve) => {
            releasePost = resolve;
          });
          const created: ReviewComment = {
            id: '7'.repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: payload.body,
            anchor: {
              plan: {
                item_url: PLAN_URL,
                revision: 3,
                lines: payload.lines ?? undefined,
                quote: payload.lines
                  ? { start: payload.lines.start, end: payload.lines.end, text: '---' }
                  : null,
              },
              url: currentView.review.review.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:05:00Z',
            updated_at: '2026-12-11T00:05:00Z',
          };
          return jsonResponse({
            revision: 2,
            comment_id: created.id,
            review: {
              ...currentView.review.review,
              comments: [...currentView.review.review.comments, created],
            },
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    const line1 = within(planSection).getByRole('button', {
      name: 'Select line 1 of Plan Review Tooling',
    });
    const line3 = within(planSection).getByRole('button', {
      name: 'Select line 3 of Plan Review Tooling',
    });

    await user.click(line1);
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'In-flight line note');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(releasePost).not.toBeNull());

    // Shift-click and drag attempts on the same item must be ignored while L1 save is busy,
    // and line buttons advertise aria-disabled="true"
    expect(line3).toHaveAttribute('aria-disabled', 'true');
    await user.keyboard('{Shift>}');
    await user.click(line3);
    await user.keyboard('{/Shift}');
    expect(within(planSection).getByLabelText('Comment on L1')).toHaveValue('In-flight line note');
    expect(within(planSection).queryByLabelText('Comment on L1–L3')).not.toBeInTheDocument();

    fireEvent.mouseDown(line1, { button: 0 });
    fireEvent.mouseEnter(line3);
    fireEvent.mouseUp(window);
    expect(within(planSection).getByLabelText('Comment on L1')).toHaveValue('In-flight line note');
    expect(within(planSection).queryByLabelText('Comment on L1–L3')).not.toBeInTheDocument();

    // Another item's draft remains interactive
    const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Other item draft');
    expect(within(noteSection).getByLabelText(/Item comment on/i)).toHaveValue('Other item draft');

    await act(async () => {
      releasePost!();
      await Promise.resolve();
    });
    expect(await screen.findByText('In-flight line note')).toBeInTheDocument();
    expect(line3).not.toHaveAttribute('aria-disabled');
    expect(postedRanges).toEqual([{ start: 1, end: 1 }]);
  });

  it('selects the exact comment_id returned by idempotent replay and skips auto-select when comment_id is absent', async () => {
    const baseView = makePlanView();
    const firstId = '1'.repeat(32);
    const secondId = '2'.repeat(32);
    const thirdId = '3'.repeat(32);
    const duplicateBase = (id: string): ReviewComment => ({
      id,
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Identical body',
      anchor: {
        plan: { item_url: NOTE_URL, revision: 1, quote: null },
        url: baseView.review.review.url,
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:01:00Z',
      updated_at: '2026-12-11T00:01:00Z',
    });

    const initialView: PlanReviewView = {
      ...baseView,
      review: {
        revision: 3,
        review: {
          ...baseView.review.review,
          comments: [baseView.review.review.comments[0], duplicateBase(secondId)],
        },
      },
    };
    const afterFirstCreate: PlanReviewView = {
      ...baseView,
      review: {
        revision: 4,
        review: {
          ...baseView.review.review,
          // Put newly introduced firstId before already-visible secondId so findLast would pick secondId
          comments: [baseView.review.review.comments[0], duplicateBase(firstId), duplicateBase(secondId)],
        },
      },
    };
    const afterSecondCreate: PlanReviewView = {
      ...baseView,
      review: {
        revision: 5,
        review: {
          ...baseView.review.review,
          comments: [...afterFirstCreate.review.review.comments, duplicateBase(thirdId)],
        },
      },
    };

    let postCount = 0;
    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          return jsonResponse(
            postCount >= 2 ? afterSecondCreate : postCount === 1 ? afterFirstCreate : initialView,
          );
        }
        if (url === `${planApiBase}/comments` && method === 'POST') {
          postCount += 1;
          if (postCount === 1) {
            return jsonResponse({ ...afterFirstCreate.review, comment_id: firstId });
          }
          // Missing/null comment_id on ambiguous match must NOT auto-select newly introduced thirdId
          return jsonResponse({ ...afterSecondCreate.review, comment_id: null });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    // Unselect all first so only explicit auto-selection changes checkbox state
    await user.click(screen.getByRole('button', { name: /Clear \(empty approval\)/i }));

    const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Identical body');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));

    await waitFor(() => {
      const firstCard = noteSection.querySelector(`article[data-comment-id="${firstId}"]`)!;
      const secondCard = noteSection.querySelector(`article[data-comment-id="${secondId}"]`)!;
      expect(within(firstCard as HTMLElement).getByRole('checkbox')).toBeChecked();
      expect(within(secondCard as HTMLElement).getByRole('checkbox')).not.toBeChecked();
    });

    // Second create returns comment_id: null -> must NOT auto-select secondId or newly added thirdId
    await user.click(screen.getByRole('button', { name: /Clear \(empty approval\)/i }));
    await user.click(within(noteSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(noteSection).getByLabelText(/Item comment on/i), 'Identical body');
    await user.click(within(noteSection).getByRole('button', { name: 'Save comment' }));

    await waitFor(() => expect(postCount).toBe(2));
    const firstCard = noteSection.querySelector(`article[data-comment-id="${firstId}"]`)!;
    const secondCard = noteSection.querySelector(`article[data-comment-id="${secondId}"]`)!;
    const thirdCard = noteSection.querySelector(`article[data-comment-id="${thirdId}"]`)!;
    expect(within(firstCard as HTMLElement).getByRole('checkbox')).not.toBeChecked();
    expect(within(secondCard as HTMLElement).getByRole('checkbox')).not.toBeChecked();
    expect(within(thirdCard as HTMLElement).getByRole('checkbox')).not.toBeChecked();
  });

  it('restores focus to Items button on mobile sidebar dismissal and moves focus to selected card on mobile selection without changing desktop behavior', async () => {
    const currentView = makePlanView();
    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase) {
          return jsonResponse(currentView);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const itemsButton = await screen.findByRole('button', { name: /Show plan items sidebar/i });
    const sidebar = screen.getByRole('navigation', { name: 'Plan items navigation' });

    // Desktop selection (sidebarOpen === false) keeps focus on sidebar item button and HTML link
    const desktopTaskBtn = within(sidebar).getByRole('button', {
      name: /T4: review-web plan review page/i,
    });
    await user.click(desktopTaskBtn);
    expect(document.activeElement).toBe(desktopTaskBtn);

    const htmlSidebarLink = within(sidebar).getByRole('link', { name: /b9756446/i });
    const htmlCard = screen.getByRole('region', { name: /Attachment .*b9756446/i });
    let linkDefaultPrevented: boolean | null = null;
    const captureClickDefault = (event: MouseEvent) => {
      linkDefaultPrevented = event.defaultPrevented;
    };
    htmlSidebarLink.addEventListener('click', captureClickDefault);
    try {
      await user.click(htmlSidebarLink);
      expect(linkDefaultPrevented).toBe(false);
      expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      expect(document.activeElement).toBe(htmlSidebarLink);
      expect(document.activeElement).not.toBe(htmlCard);

      // Open mobile sidebar, focus filter, dismiss with Escape -> focus returns to Items button
      await user.click(itemsButton);
      expect(itemsButton).toHaveAttribute('aria-expanded', 'true');
      const filterInput = screen.getByLabelText('Filter plan items');
      filterInput.focus();
      await user.keyboard('{Escape}');
      expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      expect(document.activeElement).toBe(itemsButton);

      // Open mobile sidebar, click Close -> focus returns to Items button
      await user.click(itemsButton);
      await user.click(screen.getByRole('button', { name: 'Close plan items sidebar' }));
      expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      expect(document.activeElement).toBe(itemsButton);

      // Open mobile sidebar, activate eligible HTML link -> closes sidebar, preserves native link, restores focus to Items button
      await user.click(itemsButton);
      expect(itemsButton).toHaveAttribute('aria-expanded', 'true');
      linkDefaultPrevented = null;
      await user.click(htmlSidebarLink);
      expect(linkDefaultPrevented).toBe(false);
      expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      expect(document.activeElement).toBe(itemsButton);
      expect(document.activeElement).not.toBe(htmlCard);

      // Open mobile sidebar, select task -> closes sidebar and focuses selected task card
      await user.click(itemsButton);
      await user.click(desktopTaskBtn);
      expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      const taskSection = screen.getByRole('region', {
        name: 'Task: T4: review-web plan review page',
      });
      expect(document.activeElement).toBe(taskSection);

      // Open mobile sidebar, select non-HTML attachment -> closes sidebar and focuses selected attachment card
      await user.click(itemsButton);
      const attachmentBtn = within(sidebar).getByRole('button', { name: /11111111/i });
      await user.click(attachmentBtn);
      expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      const attachmentSection = screen.getByRole('region', {
        name: /Attachment .*11111111/i,
      });
      expect(document.activeElement).toBe(attachmentSection);

      // If Items button is hidden at desktop breakpoint when Escape is pressed or HTML link is clicked, do not focus hidden button
      await user.click(itemsButton);
      filterInput.focus();
      const origGetComputedStyle = window.getComputedStyle;
      const styleSpy = vi.spyOn(window, 'getComputedStyle').mockImplementation((elt, pseudoElt) => {
        const style = origGetComputedStyle.call(window, elt, pseudoElt);
        if (elt === itemsButton) {
          return { ...style, display: 'none' } as CSSStyleDeclaration;
        }
        return style;
      });
      try {
        await user.keyboard('{Escape}');
        expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
        expect(document.activeElement).not.toBe(itemsButton);

        await user.click(itemsButton);
        await user.click(htmlSidebarLink);
        expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
        expect(document.activeElement).not.toBe(itemsButton);
      } finally {
        styleSpy.mockRestore();
      }
    } finally {
      htmlSidebarLink.removeEventListener('click', captureClickDefault);
    }
  });

  it('ignores hash-only fragment popstate navigation without resetting plan UI state while still resetting on path or search changes', async () => {
    const currentView = makePlanView();
    let planGetCount = 0;
    let holdRefreshGate: ReturnType<typeof deferred<Response>> | null = null;
    let heldRefreshSignal: AbortSignal | undefined;

    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    stubPlanFetch(async (url, _method, init) => {
      if (url === planApiBase) {
        planGetCount += 1;
        if (planGetCount === 3) {
          heldRefreshSignal = init?.signal ?? undefined;
          holdRefreshGate = deferred<Response>();
          return holdRefreshGate.promise;
        }
        return jsonResponse(currentView);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();
    expect(planGetCount).toBe(1);

    // Exercise navigateTo's locationUrlRef sync (plan -> home -> popstate back to plan)
    await user.click(screen.getByRole('button', { name: 'Harnx Review home' }));
    expect(await screen.findByRole('heading', { name: 'Open a GitHub diff review' })).toBeInTheDocument();

    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', PLAN_URL));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();
    expect(planGetCount).toBe(2);

    const header = document.querySelector('header.rv-header') as HTMLElement;
    expect(within(header).getByText('Plan Review Tooling')).toBeInTheDocument();
    expect(within(header).getByRole('button', { name: /Show plan items sidebar/i })).toBeInTheDocument();

    // Open a draft comment and start an in-flight Refresh so any accidental resetCompareView()
    // would clear header title/Items button and abort the epoch AbortSignal
    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Keep me across hash');

    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(holdRefreshGate).not.toBeNull());
    expect(heldRefreshSignal?.aborted).toBe(false);

    // Hash-only popstate (same pathname & search) must be ignored
    await act(async () => {
      const current = new URL(window.location.href);
      window.history.pushState(null, '', `${current.pathname}${current.search}#user-content-fn-1`);
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    expect(planGetCount).toBe(3);
    expect(heldRefreshSignal?.aborted).toBe(false);
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toBeDisabled();
    expect(within(header).getByText('Plan Review Tooling')).toBeInTheDocument();
    expect(within(header).queryByText('Plan review')).not.toBeInTheDocument();
    expect(within(header).getByRole('button', { name: /Show plan items sidebar/i })).toBeInTheDocument();
    expect(within(planSection).getByLabelText(/Item comment on/i)).toHaveValue(
      'Keep me across hash',
    );

    await act(async () => {
      holdRefreshGate!.resolve(jsonResponse(currentView));
      await Promise.resolve();
    });
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();

    // Search/path popstate change must still trigger resetCompareView() and clear plan header state
    await act(async () => {
      window.history.pushState(null, '', '/');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(await screen.findByRole('heading', { name: 'Open a GitHub diff review' })).toBeInTheDocument();
    expect(within(header).queryByText('Plan Review Tooling')).not.toBeInTheDocument();
    expect(
      within(header).queryByRole('button', { name: /Show plan items sidebar/i }),
    ).not.toBeInTheDocument();
  });

  it('requires reviewer confirmation or a new line selection before retrying a line draft after plan_item_changed', async () => {
    let currentView = makePlanView();
    let conflictToRev: number | null = 4;
    let createSeq = 0;
    const seenCreates: Array<{ revision?: number; lines?: { start: number; end: number } }> = [];

    vi.stubGlobal('EventSource', vi.fn());
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        if (url.endsWith('/api/config')) {
          return jsonResponse({
            public_base: 'http://localhost/',
            api_base: 'http://localhost/api/',
            auth_required: false,
          });
        }
        if (url.endsWith('/api/auth/session')) {
          return jsonResponse(SESSION);
        }
        if (url === planApiBase && method === 'GET') {
          return jsonResponse(currentView);
        }
        if (url === `${planApiBase}/comments` && method === 'POST') {
          const payload = JSON.parse(String(init?.body)) as {
            revision?: number;
            lines?: { start: number; end: number };
            body: string;
            item_url: string;
          };
          seenCreates.push({ revision: payload.revision, lines: payload.lines });
          if (conflictToRev !== null) {
            const nextRev = conflictToRev;
            conflictToRev = null;
            currentView = {
              ...currentView,
              items: currentView.items.map((item) =>
                item.url === PLAN_URL
                  ? {
                      ...item,
                      revision: nextRev,
                      content: '---\ntitle: Plan Review Tooling\n---\n# Overview\nReplaced line five\nLine six\n',
                    }
                  : item,
              ),
            };
            return jsonResponse(
              { error: 'plan_item_changed', message: `Item updated to rev ${nextRev}.` },
              409,
            );
          }
          createSeq += 1;
          const created: ReviewComment = {
            id: (createSeq === 1 ? '8' : '9').repeat(32),
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            content_version: 1,
            version: 1,
            body: payload.body,
            anchor: {
              plan: {
                item_url: payload.item_url,
                revision: payload.revision,
                lines: payload.lines ?? undefined,
                quote: payload.lines
                  ? { start: payload.lines.start, end: payload.lines.end, text: 'Replaced line five' }
                  : null,
              },
              url: currentView.review.review.url,
            },
            replies: [],
            completed: false,
            created_at: '2026-12-11T00:05:00Z',
            updated_at: '2026-12-11T00:05:00Z',
          };
          currentView = {
            ...currentView,
            review: {
              revision: currentView.review.revision + 1,
              review: {
                ...currentView.review.review,
                comments: [...currentView.review.review.comments, created],
              },
            },
          };
          return jsonResponse({ ...currentView.review, comment_id: created.id });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 5 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L5'), 'Line 5 feedback');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));

    // After 409 reload to rev 4, Save comment stays disabled until reviewer confirms rev 4
    expect(await within(planSection).findByText(/Item changed from rev 3 to rev 4/i)).toBeInTheDocument();
    expect(within(planSection).getByText('Item updated to rev 4.')).toBeInTheDocument();
    expect(within(planSection).getByText('Replaced line five')).toBeInTheDocument();
    expect(within(planSection).getByRole('button', { name: 'Save comment' })).toBeDisabled();
    expect(seenCreates).toEqual([{ revision: 3, lines: { start: 5, end: 5 } }]);

    await user.click(within(planSection).getByRole('button', { name: 'Confirm rev 4' }));
    const saveBtn = within(planSection).getByRole('button', { name: 'Save comment' });
    expect(saveBtn).toBeEnabled();
    expect(document.activeElement).toBe(saveBtn);
    expect(within(planSection).queryByText('Item updated to rev 4.')).not.toBeInTheDocument();
    await user.click(saveBtn);

    expect(await within(planSection).findByText('Line 5 feedback')).toBeInTheDocument();
    expect(seenCreates).toEqual([
      { revision: 3, lines: { start: 5, end: 5 } },
      { revision: 4, lines: { start: 5, end: 5 } },
    ]);

    // Selecting a new line range after 409 plan_item_changed also clears stale banner and 409 error
    conflictToRev = 5;
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 5 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L5'), 'Re-range draft');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText(/Item changed from rev 4 to rev 5/i)).toBeInTheDocument();
    expect(within(planSection).getByText('Item updated to rev 5.')).toBeInTheDocument();

    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    expect(within(planSection).queryByText(/Item changed from rev 4 to rev 5/i)).not.toBeInTheDocument();
    expect(within(planSection).queryByText('Item updated to rev 5.')).not.toBeInTheDocument();
    expect(within(planSection).getByLabelText('Comment on L1')).toHaveValue('Re-range draft');
    const rerangeSaveBtn = within(planSection).getByRole('button', { name: 'Save comment' });
    expect(rerangeSaveBtn).toBeEnabled();
    await user.click(rerangeSaveBtn);
    expect(await within(planSection).findByText('Re-range draft')).toBeInTheDocument();
    expect(seenCreates).toEqual([
      { revision: 3, lines: { start: 5, end: 5 } },
      { revision: 4, lines: { start: 5, end: 5 } },
      { revision: 4, lines: { start: 5, end: 5 } },
      { revision: 5, lines: { start: 1, end: 1 } },
    ]);
  });

  it('disables confirmation and save when a line draft becomes out of range after item shrink, and disables Confirm rev during rate-limit cooldown', async () => {
    let currentView = makePlanView();
    let conflictOnce = true;
    let holdWrite429Gate: ReturnType<typeof deferred<Response>> | null = null;
    let holdNextWrite429 = false;
    const seenCreates: Array<{ revision?: number; lines?: { start: number; end: number } }> = [];
    const planApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    stubPlanFetch(async (url, method, init) => {
      if (url === planApiBase && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiBase}/comments` && method === 'POST') {
        const payload = JSON.parse(String(init?.body)) as {
          revision?: number;
          lines?: { start: number; end: number };
          body: string;
          item_url: string;
        };
        if (holdNextWrite429) {
          holdNextWrite429 = false;
          holdWrite429Gate = deferred<Response>();
          return holdWrite429Gate.promise;
        }
        seenCreates.push({ revision: payload.revision, lines: payload.lines });
        if (conflictOnce) {
          conflictOnce = false;
          currentView = {
            ...currentView,
            items: currentView.items.map((item) =>
              item.url === PLAN_URL
                ? {
                    ...item,
                    revision: 4,
                    content: '---\ntitle: Plan Review Tooling\n---\n',
                  }
                : item,
            ),
          };
          return jsonResponse(
            { error: 'plan_item_changed', message: 'Item shrunk to 3 lines.' },
            409,
          );
        }
        const created = makeCreatedPlanComment('a'.repeat(32), payload.body, PLAN_URL, currentView.review.review.url, {
          itemUrl: payload.item_url,
          revision: payload.revision,
          lines: payload.lines,
        });
        currentView = {
          ...currentView,
          review: {
            revision: currentView.review.revision + 1,
            review: {
              ...currentView.review.review,
              comments: [...currentView.review.review.comments, created],
            },
          },
        };
        return jsonResponse({ ...currentView.review, comment_id: created.id });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 5 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L5'), 'Out of range draft');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));

    expect(
      await within(planSection).findByText(/The selected lines exceed the updated item length/i),
    ).toBeInTheDocument();
    expect(within(planSection).queryByRole('button', { name: /Confirm rev/i })).not.toBeInTheDocument();
    expect(within(planSection).getByRole('button', { name: 'Save comment' })).toBeDisabled();

    // Selecting an in-range line migrates the draft and re-enables Save at rev 4
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 2 of Plan Review Tooling' }),
    );
    expect(within(planSection).getByLabelText('Comment on L2')).toHaveValue('Out of range draft');
    const saveBtn = within(planSection).getByRole('button', { name: 'Save comment' });
    expect(saveBtn).toBeEnabled();
    await user.click(saveBtn);

    expect(await within(planSection).findByText('Out of range draft')).toBeInTheDocument();
    expect(seenCreates).toEqual([
      { revision: 3, lines: { start: 5, end: 5 } },
      { revision: 4, lines: { start: 2, end: 2 } },
    ]);

    // erato-F1 & thalia-F3: If rate-limit cooldown arrives in the same commit as Confirm rev,
    // Save is disabled so focus falls back to Cancel; and Confirm rev stays disabled during cooldown
    const noteSection = screen.getByRole('region', { name: 'Note: t2-api-contract' });
    await user.click(within(noteSection).getByRole('button', { name: 'Select line 1 of t2-api-contract' }));
    await user.type(within(noteSection).getByLabelText('Comment on L1'), 'Stale during cooldown');
    currentView = {
      ...currentView,
      items: currentView.items.map((item) =>
        item.url === NOTE_URL ? { ...item, revision: 2 } : item,
      ),
    };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    const noteConfirmBtn = await within(noteSection).findByRole('button', { name: 'Confirm rev 2' });
    expect(noteConfirmBtn).toBeEnabled();

    // Create a second stale line draft on Task to test disabled Confirm rev during cooldown
    const taskSection = screen.getByRole('region', { name: 'Task: T4: review-web plan review page' });
    await user.click(
      within(taskSection).getByRole('button', {
        name: 'Select line 1 of T4: review-web plan review page',
      }),
    );
    await user.type(within(taskSection).getByLabelText('Comment on L1'), 'Task stale draft');
    currentView = {
      ...currentView,
      items: currentView.items.map((item) =>
        item.url === TASK_URL ? { ...item, revision: 3 } : item,
      ),
    };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await within(taskSection).findByRole('button', { name: 'Confirm rev 3' })).toBeEnabled();

    holdNextWrite429 = true;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Trigger 429');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => expect(holdWrite429Gate).not.toBeNull());

    await act(async () => {
      holdWrite429Gate!.resolve(
        jsonResponse(
          { error: 'rate_limited', message: 'Slow down writes', retry_after_seconds: 10 },
          429,
        ),
      );
      await new Promise((resolve) => setTimeout(resolve, 0));
      fireEvent.click(noteConfirmBtn);
    });
    expect(await screen.findByText(/wait 10s before explicitly retrying/i)).toBeInTheDocument();
    expect(within(noteSection).getByRole('button', { name: 'Save comment' })).toBeDisabled();
    expect(document.activeElement).toBe(within(noteSection).getByRole('button', { name: 'Cancel' }));
    expect(within(taskSection).getByRole('button', { name: 'Confirm rev 3' })).toBeDisabled();
  });

  it('requires confirming restored line drafts after plan-to-plan remount and blocks out-of-range restored drafts', async () => {
    const planAView = makePlanView();
    const planBUrl = 'cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling-b';
    const planBView: PlanReviewView = {
      ...planAView,
      items: [
        {
          url: planBUrl,
          kind: 'index',
          title: 'Plan B',
          content: 'Line B1',
          revision: 1,
        },
      ],
      attachments: [],
      review: {
        revision: 1,
        review: {
          ...planAView.review.review,
          target: { kind: 'plan', plan_url: planBUrl },
          generation: 'gen-plan-b',
          comments: [],
        },
      },
      stale_comments: {},
    };
    let currentPlanAView = planAView;
    const seenCreates: Array<{ revision?: number; lines?: { start: number; end: number } }> = [];
    const planAApiBase = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const planBApiBase = `http://localhost/api/plans/${encodeURIComponent(planBUrl)}`;

    stubPlanFetch(async (url, method, init) => {
      if (url === planAApiBase && method === 'GET') {
        return jsonResponse(currentPlanAView);
      }
      if (url === planBApiBase && method === 'GET') {
        return jsonResponse(planBView);
      }
      if (url === `${planAApiBase}/comments` && method === 'POST') {
        const payload = JSON.parse(String(init?.body)) as {
          revision?: number;
          lines?: { start: number; end: number };
          body: string;
          item_url: string;
        };
        seenCreates.push({ revision: payload.revision, lines: payload.lines });
        const created = makeCreatedPlanComment('b'.repeat(32), payload.body, PLAN_URL, currentPlanAView.review.review.url, {
          itemUrl: payload.item_url,
          revision: payload.revision,
          lines: payload.lines,
        });
        return jsonResponse({
          ...currentPlanAView.review,
          revision: currentPlanAView.review.revision + 1,
          comment_id: created.id,
          review: {
            ...currentPlanAView.review.review,
            comments: [...currentPlanAView.review.review.comments, created],
          },
        });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByText('Old line feedback')).toBeInTheDocument();

    const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'Restored draft');

    // Navigate away to Plan B and back to Plan A while Plan A updates to rev 4
    currentPlanAView = {
      ...planAView,
      items: planAView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision: 4 } : item,
      ),
    };
    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', planBUrl));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(await screen.findByRole('region', { name: 'Plan: Plan B' })).toBeInTheDocument();

    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', PLAN_URL));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    const restoredSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });
    expect(within(restoredSection).getByLabelText('Comment on L1')).toHaveValue('Restored draft');
    expect(
      within(restoredSection).getByText(/Draft restored without a verified revision \(current rev 4\)/i),
    ).toBeInTheDocument();
    expect(within(restoredSection).getByRole('button', { name: 'Save comment' })).toBeDisabled();

    await user.click(within(restoredSection).getByRole('button', { name: 'Confirm rev 4' }));
    const saveBtn = within(restoredSection).getByRole('button', { name: 'Save comment' });
    expect(saveBtn).toBeEnabled();
    expect(document.activeElement).toBe(saveBtn);
    await user.click(saveBtn);

    expect(await within(restoredSection).findByText('Restored draft')).toBeInTheDocument();
    expect(seenCreates).toEqual([{ revision: 4, lines: { start: 1, end: 1 } }]);

    // thalia-fe-F3: Restored draft (draftRevision === null) whose line range is now out of range
    await user.click(
      within(restoredSection).getByRole('button', { name: 'Select line 5 of Plan Review Tooling' }),
    );
    await user.type(within(restoredSection).getByLabelText('Comment on L5'), 'Out of range restored');

    currentPlanAView = {
      ...planAView,
      items: planAView.items.map((item) =>
        item.url === PLAN_URL
          ? { ...item, revision: 5, content: '---\ntitle: Plan Review Tooling\n---\n' }
          : item,
      ),
    };
    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', planBUrl));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(await screen.findByRole('region', { name: 'Plan: Plan B' })).toBeInTheDocument();

    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', PLAN_URL));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    const shrunkSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });
    expect(
      within(shrunkSection).getByText('Selected line range is no longer in range.'),
    ).toBeInTheDocument();
    expect(within(shrunkSection).queryByRole('button', { name: /Confirm rev/i })).not.toBeInTheDocument();
    expect(within(shrunkSection).getByRole('button', { name: 'Save comment' })).toBeDisabled();
  });

  it('keeps the read cooldown card visible if Retry returns a stale review revision rejected by applyFullPlanView', async () => {
    vi.useFakeTimers();
    try {
      const baseView = makePlanView();
      const rev2View: PlanReviewView = {
        ...baseView,
        review: { ...baseView.review, revision: 2 },
      };
      const staleRev1View: PlanReviewView = {
        ...baseView,
        review: { ...baseView.review, revision: 1 },
      };
      const rev3View: PlanReviewView = {
        ...baseView,
        items: baseView.items.map((item) =>
          item.url === TASK_URL ? { ...item, content: 'Task rev 3 loaded' } : item,
        ),
        review: { ...baseView.review, revision: 3 },
      };

      const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
      let getCount = 0;
      vi.stubGlobal('EventSource', vi.fn());
      stubPlanFetch(async (url, method) => {
        if (url === planApiUrl && method === 'GET') {
          getCount += 1;
          if (getCount === 1) return jsonResponse(rev2View);
          if (getCount === 2) {
            return jsonResponse(
              { error: 'rate_limited', message: 'Read throttled', retry_after_seconds: 5 },
              429,
            );
          }
          if (getCount === 3) return jsonResponse(staleRev1View);
          return jsonResponse(rev3View);
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      });

      const flushMicrotasks = async () => {
        await act(async () => {
          await Promise.resolve();
          await Promise.resolve();
          await Promise.resolve();
        });
      };

      render(<App />);
      await flushMicrotasks();
      expect(screen.getByText('Old line feedback')).toBeInTheDocument();

      fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
      await flushMicrotasks();
      expect(screen.getByRole('heading', { name: 'Rate limit reached' })).toBeInTheDocument();

      await act(async () => {
        vi.advanceTimersByTime(5_000);
      });
      await flushMicrotasks();

      // Retry receives stale rev 1 (rejected by applyFullPlanView): read cooldown card must stay visible
      fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
      await flushMicrotasks();
      expect(getCount).toBe(3);
      expect(screen.getByRole('heading', { name: 'Rate limit reached' })).toBeInTheDocument();
      expect(screen.queryByText('Task rev 3 loaded')).not.toBeInTheDocument();

      // Next Retry receives rev 3 (accepted): read cooldown clears and workspace renders rev 3
      fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
      await flushMicrotasks();
      expect(getCount).toBe(4);
      expect(screen.queryByRole('heading', { name: 'Rate limit reached' })).not.toBeInTheDocument();
      expect(screen.getByText('Task rev 3 loaded')).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('retains original create payload with unsettled idempotency key across refresh to rev 4 for whole-item and line comments', async () => {
    const baseView = makePlanView();
    const rev3View: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision: 3 } : item,
      ),
    };
    const rev4View: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL
          ? {
              ...item,
              revision: 4,
              content: '---\ntitle: Plan Review Tooling\n---\n# Overview\nLine two updated\nLine three\n',
            }
          : item,
      ),
    };
    let currentItems = rev3View.items;
    let storedReview: ReviewVersion = baseView.review;
    const initialCommentCount = storedReview.review.comments.length;

    interface RecordedCreate {
      key: string;
      item_url: string;
      revision?: number;
      lines?: { start: number; end: number };
      body: string;
    }
    const recordedCreates: RecordedCreate[] = [];
    const committedKeys = new Map<
      string,
      { payload: RecordedCreate; comment: ReviewComment }
    >();
    let failMode: '500_commit' | '500_drop' | 'none' = '500_commit';
    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    const currentPlanView = (): PlanReviewView => ({
      ...baseView,
      items: currentItems,
      review: storedReview,
    });

    const commitIntoStoredReview = (
      key: string,
      payload: RecordedCreate,
      idPrefix: string,
    ): ReviewComment => {
      const created = makeCreatedPlanComment(
        `${idPrefix}-${recordedCreates.length}`.padEnd(32, '0').slice(0, 32),
        payload.body,
        PLAN_URL,
        storedReview.review.url,
        {
          itemUrl: payload.item_url,
          revision: payload.revision,
          lines: payload.lines,
        },
      );
      storedReview = {
        ...storedReview,
        revision: storedReview.revision + 1,
        review: {
          ...storedReview.review,
          comments: [...storedReview.review.comments, created],
        },
      };
      committedKeys.set(key, { payload, comment: created });
      return created;
    };

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentPlanView());
      }
      if (url === `${planApiUrl}/comments` && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body)) as {
          generation: string;
          body: string;
          item_url: string;
          revision?: number;
          lines?: { start: number; end: number };
        };
        const recorded: RecordedCreate = { key, ...payload };
        recordedCreates.push(recorded);

        const existing = committedKeys.get(key);
        if (existing) {
          const sameRequest =
            existing.payload.item_url === payload.item_url &&
            existing.payload.revision === payload.revision &&
            existing.payload.body === payload.body &&
            existing.payload.lines?.start === payload.lines?.start &&
            existing.payload.lines?.end === payload.lines?.end;
          if (!sameRequest) {
            return jsonResponse(
              {
                error: 'idempotency_key_reused',
                message: 'Idempotency key reused with different request',
              },
              422,
            );
          }
          return jsonResponse({
            ...storedReview,
            comment_id: existing.comment.id,
          });
        }

        if (failMode === '500_commit') {
          commitIntoStoredReview(key, recorded, 'c');
          return jsonResponse({ error: 'internal', message: 'Response lost after commit' }, 500);
        }

        if (failMode === '500_drop') {
          return jsonResponse({ error: 'internal', message: 'Failed before commit' }, 500);
        }

        const item = currentItems.find((entry) => entry.url === payload.item_url);
        if (item && payload.revision !== undefined && payload.revision !== item.revision) {
          return jsonResponse(
            { error: 'plan_item_changed', message: 'Plan item changed since draft' },
            409,
          );
        }

        const created = commitIntoStoredReview(key, recorded, 'd');
        return jsonResponse({
          ...storedReview,
          comment_id: created.id,
        });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // Part A: Whole-item & line comment commit at rev 3 with lost response -> refresh to rev 4 -> replay succeeds
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Whole item rev 3');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Response lost after commit')).toBeInTheDocument();

    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'Line rev 3');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[1]);
    expect(await within(planSection).findAllByText('Response lost after commit')).toHaveLength(2);

    // Refresh to rev 4 (stored review on server already holds both committed rev 3 comments)
    currentItems = rev4View.items;
    failMode = 'none';
    await user.click(screen.getByRole('button', { name: 'Refresh' }));

    await waitFor(() => {
      expect(
        within(planSection).getAllByText(/Previous save at rev 3 may have committed \(item is now rev 4\)/i),
      ).toHaveLength(2);
    });

    // Both retries send revision: 3 with their original Idempotency-Keys and are acknowledged
    // without duplicating or erasing either comment.
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    await waitFor(() => {
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    await waitFor(() => {
      expect(within(planSection).queryByLabelText('Comment on L1')).not.toBeInTheDocument();
    });

    await waitFor(() => {
      const wholeRendered = within(planSection)
        .getAllByText('Whole item rev 3')
        .filter((el) => el.tagName !== 'TEXTAREA');
      const lineRendered = within(planSection)
        .getAllByText('Line rev 3')
        .filter((el) => el.tagName !== 'TEXTAREA');
      expect(wholeRendered).toHaveLength(1);
      expect(lineRendered).toHaveLength(1);
    });
    expect(storedReview.review.comments).toHaveLength(initialCommentCount + 2);
    expect(screen.getByRole('button', { name: `Submit ${initialCommentCount + 2} to agent` })).toBeInTheDocument();

    expect(recordedCreates[2].key).toBe(recordedCreates[0].key);
    expect(recordedCreates[2].revision).toBe(3);
    expect(recordedCreates[3].key).toBe(recordedCreates[1].key);
    expect(recordedCreates[3].revision).toBe(3);
    expect(recordedCreates[3].lines).toEqual({ start: 1, end: 1 });

    // Part B: Uncommitted rev 3 create -> refresh to rev 4 -> retry gets 409 -> rebase to rev 4 reusing original key
    currentItems = rev3View.items;
    storedReview = { ...storedReview, revision: 10 };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 3')).toBeInTheDocument();
    });

    recordedCreates.length = 0;
    failMode = '500_drop';

    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Whole drop rev 3');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Failed before commit')).toBeInTheDocument();

    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 2 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L2'), 'Line drop rev 3');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[1]);
    expect(await within(planSection).findAllByText('Failed before commit')).toHaveLength(2);

    currentItems = rev4View.items;
    failMode = 'none';
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 4')).toBeInTheDocument();
    });

    // Retry whole-item: sends rev 3 + original key -> gets 409 -> keeps original key -> next Save sends rev 4 + original key
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    expect(recordedCreates[2].key).toBe(recordedCreates[0].key);
    expect(recordedCreates[2].revision).toBe(3);

    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Whole drop rev 3')).toBeInTheDocument();
    expect(recordedCreates[3].key).toBe(recordedCreates[0].key);
    expect(recordedCreates[3].revision).toBe(4);

    // Retry line comment: sends rev 3 + original key -> gets 409 -> Confirm rev 4 -> Save sends rev 4 + original key
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    expect(recordedCreates[4].key).toBe(recordedCreates[1].key);
    expect(recordedCreates[4].revision).toBe(3);

    await user.click(within(planSection).getByRole('button', { name: 'Confirm rev 4' }));
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Line drop rev 3')).toBeInTheDocument();
    expect(recordedCreates[5].key).toBe(recordedCreates[1].key);
    expect(recordedCreates[5].revision).toBe(4);
    expect(storedReview.review.comments).toHaveLength(initialCommentCount + 4);
    expect(within(planSection).getByText('Whole item rev 3')).toBeInTheDocument();
    expect(within(planSection).getByText('Line rev 3')).toBeInTheDocument();
  });

  it('prevents duplicate comments when a deferred uncertain create commits after retry returns 409', async () => {
    const baseView = makePlanView();
    const rev3View: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision: 3 } : item,
      ),
    };
    const rev4View: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL
          ? {
              ...item,
              revision: 4,
              content: '---\ntitle: Plan Review Tooling\n---\n# Overview\nLine two updated\nLine three\n',
            }
          : item,
      ),
    };
    const rev5View: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL
          ? {
              ...item,
              revision: 5,
              content:
                '---\ntitle: Plan Review Tooling\n---\n# Overview\nLine two updated\nLine three\nLine four\n',
            }
          : item,
      ),
    };

    let currentView: PlanReviewView = {
      ...rev3View,
      review: { ...rev3View.review, revision: 1 },
    };
    const initialCommentCount = currentView.review.review.comments.length;
    const committedRequests = new Map<
      string,
      {
        payload: {
          item_url: string;
          revision?: number;
          body: string;
          lines?: { start: number; end: number };
        };
        comment: ReviewComment;
      }
    >();
    const deferredCommits = new Map<
      string,
      {
        payload: {
          item_url: string;
          revision?: number;
          body: string;
          lines?: { start: number; end: number };
        };
      }
    >();
    const recordedCreates: Array<{
      key: string;
      item_url: string;
      revision?: number;
      body: string;
      lines?: { start: number; end: number };
    }> = [];
    let deferNextCreate = false;

    const commitPayload = (
      key: string,
      payload: {
        item_url: string;
        revision?: number;
        body: string;
        lines?: { start: number; end: number };
      },
      idPrefix: string,
    ): ReviewComment => {
      const comment = makeCreatedPlanComment(
        `${idPrefix}-${committedRequests.size + 1}`.padEnd(32, '0').slice(0, 32),
        payload.body,
        PLAN_URL,
        currentView.review.review.url,
        {
          itemUrl: payload.item_url,
          revision: payload.revision,
          lines: payload.lines,
        },
      );
      committedRequests.set(key, { payload, comment });
      currentView = {
        ...currentView,
        review: {
          ...currentView.review,
          revision: currentView.review.revision + 1,
          review: {
            ...currentView.review.review,
            comments: [...currentView.review.review.comments, comment],
          },
        },
      };
      return comment;
    };

    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const commentsApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}/comments`;

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === commentsApiUrl && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body ?? '{}')) as {
          item_url: string;
          revision?: number;
          body: string;
          lines?: { start: number; end: number };
        };
        recordedCreates.push({ key, ...payload });

        const existing = committedRequests.get(key);
        if (existing) {
          const sameRequest =
            existing.payload.item_url === payload.item_url &&
            existing.payload.revision === payload.revision &&
            existing.payload.body === payload.body &&
            existing.payload.lines?.start === payload.lines?.start &&
            existing.payload.lines?.end === payload.lines?.end;
          if (!sameRequest) {
            return jsonResponse(
              {
                error: 'idempotency_key_reused',
                message: 'Idempotency key reused with different request',
              },
              422,
            );
          }
          return jsonResponse({
            ...currentView.review,
            comment_id: existing.comment.id,
          });
        }

        if (deferNextCreate) {
          deferNextCreate = false;
          deferredCommits.set(key, { payload });
          return jsonResponse({ error: 'internal', message: 'Gateway timeout while saving' }, 500);
        }

        const item = currentView.items.find((entry) => entry.url === payload.item_url);
        if (item && payload.revision !== undefined && payload.revision !== item.revision) {
          return jsonResponse(
            { error: 'plan_item_changed', message: 'Plan item changed since draft' },
            409,
          );
        }

        const created = commitPayload(key, payload, 'fresh');
        return jsonResponse({
          ...currentView.review,
          comment_id: created.id,
        });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // 1. Whole-item uncertain create at rev 3 (deferred on backend, not yet committed)
    deferNextCreate = true;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Deferred whole rev 3');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Gateway timeout while saving')).toBeInTheDocument();
    const wholeKey = recordedCreates[0].key;

    // 2. Line uncertain create at rev 3 (deferred on backend, not yet committed)
    deferNextCreate = true;
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'Deferred line rev 3');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[1]);
    expect(
      await within(planSection).findAllByText('Gateway timeout while saving'),
    ).toHaveLength(2);
    const lineKey = recordedCreates[1].key;

    // Refresh to rev 4 before either deferred create commits
    currentView = { ...rev4View, review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 4')).toBeInTheDocument();
    });

    // 3. Manual retry on whole-item sends (wholeKey, rev 3) -> server returns 409
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    expect(recordedCreates[2].key).toBe(wholeKey);
    expect(recordedCreates[2].revision).toBe(3);

    // Advance item to rev 5 before next whole-item save -> second 409 still preserves wholeKey
    currentView = { ...rev5View, review: currentView.review };
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(recordedCreates[3].key).toBe(wholeKey);
    expect(recordedCreates[3].revision).toBe(4);
    await waitFor(() => {
      expect(within(planSection).getByText('rev 5')).toBeInTheDocument();
    });

    // Now the deferred whole-item create commits on the backend at rev 3!
    const deferredWhole = deferredCommits.get(wholeKey);
    expect(deferredWhole).toBeDefined();
    commitPayload(wholeKey, deferredWhole!.payload, 'deferred');
    deferredCommits.delete(wholeKey);

    // Later whole-item Save at rev 5 MUST reuse wholeKey -> server rejects with 422 and reloads the single comment
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    expect(
      await within(planSection).findByText('Idempotency key reused with different request'),
    ).toBeInTheDocument();
    expect(recordedCreates[4].key).toBe(wholeKey);
    expect(recordedCreates[4].revision).toBe(5);
    await waitFor(() => {
      const renderedComments = within(planSection)
        .getAllByText('Deferred whole rev 3')
        .filter((el) => el.tagName !== 'TEXTAREA');
      expect(renderedComments).toHaveLength(1);
    });
    expect(currentView.review.review.comments).toHaveLength(initialCommentCount + 1);

    // 4. Manual retry on line comment sends (lineKey, rev 3) -> server returns 409
    // Reload after whole-item 422 already refreshed the item to rev 5; index [1] is the line composer.
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[1]);
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    expect(recordedCreates[5].key).toBe(lineKey);
    expect(recordedCreates[5].revision).toBe(3);

    // Deferred line create commits on the backend at rev 3 before user confirms rev 5 and saves
    const deferredLine = deferredCommits.get(lineKey);
    expect(deferredLine).toBeDefined();
    commitPayload(lineKey, deferredLine!.payload, 'deferred');
    deferredCommits.delete(lineKey);

    await user.click(within(planSection).getByRole('button', { name: 'Confirm rev 5' }));
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[1]);
    await waitFor(() => {
      expect(
        within(planSection).getAllByText('Idempotency key reused with different request'),
      ).toHaveLength(2);
    });
    expect(recordedCreates[6].key).toBe(lineKey);
    expect(recordedCreates[6].revision).toBe(5);
    expect(recordedCreates[6].lines).toEqual({ start: 1, end: 1 });
    await waitFor(() => {
      const renderedComments = within(planSection)
        .getAllByText('Deferred line rev 3')
        .filter((el) => el.tagName !== 'TEXTAREA');
      expect(renderedComments).toHaveLength(1);
    });
    expect(currentView.review.review.comments).toHaveLength(initialCommentCount + 2);

    // Both drafts are now in reconcile_original mode; saving each acknowledges the already-saved
    // rev-3 comment with its original key (no duplicate!), selects it, and closes the draft.
    expect(
      within(planSection).getAllByText(/Earlier save at rev 3 already committed \(item is now rev 5\)/i),
    ).toHaveLength(2);

    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    await waitFor(() => {
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    expect(recordedCreates[7].key).toBe(wholeKey);
    expect(recordedCreates[7].revision).toBe(3);

    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(planSection).queryByLabelText('Comment on L1')).not.toBeInTheDocument();
    });
    expect(recordedCreates[8].key).toBe(lineKey);
    expect(recordedCreates[8].revision).toBe(3);
    expect(recordedCreates[8].lines).toEqual({ start: 1, end: 1 });

    expect(currentView.review.review.comments).toHaveLength(initialCommentCount + 2);
    expect(
      screen.getByRole('button', { name: `Submit ${initialCommentCount + 2} to agent` }),
    ).toBeInTheDocument();
  });

  it('clears submit conflict confirmation when review revision or generation changes', async () => {
    const baseView = makePlanView();
    let currentView: PlanReviewView = {
      ...baseView,
      review: { ...baseView.review, revision: 1 },
    };
    const submittedPayloads: Array<{ generation: string; expected_revision: number }> = [];
    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiUrl}/submit` && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as {
          generation: string;
          expected_revision: number;
        };
        submittedPayloads.push(body);
        if (body.expected_revision === 1 || body.expected_revision === 3) {
          currentView = {
            ...currentView,
            review: { ...currentView.review, revision: body.expected_revision + 1 },
          };
          return jsonResponse(
            { error: 'revision_conflict', message: `Stale rev ${body.expected_revision}` },
            409,
          );
        }
        return jsonResponse({
          ...currentView.review,
          revision: body.expected_revision + 1,
        });
      }
      if (
        url === `${planApiUrl}/comments/${encodeURIComponent('c'.repeat(32))}/completed` &&
        method === 'PUT'
      ) {
        currentView = {
          ...currentView,
          review: {
            ...currentView.review,
            revision: 3,
            review: {
              ...currentView.review.review,
              comments: currentView.review.review.comments.map((c) => ({ ...c, completed: true })),
            },
          },
        };
        return jsonResponse(currentView.review);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText('Old line feedback');

    // Trigger submit conflict at (gen1, rev 1) -> refreshed to (gen1, rev 2)
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    expect(
      await screen.findByText(/Submit conflict detected \(revision 1 → 2\)/i),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Confirm Submit 1 to agent/i })).toBeInTheDocument();

    // Completing a comment advances revision to rev 3 -> conflict banner must clear, requiring fresh Submit
    // while retaining a visible rejection notice that the earlier Submit did not succeed.
    await user.click(screen.getByRole('button', { name: 'Mark completed' }));
    await waitFor(() => {
      expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    });
    expect(
      screen.queryByRole('button', { name: /Confirm Submit 1 to agent/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByText(
        'Stale rev 1 Review updated again (revision 2 → 3); review the current state and submit again.',
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Submit 1 to agent/i })).toBeInTheDocument();

    // Trigger another conflict (rev 3 -> 4), then change generation via Refresh
    currentView = {
      ...baseView,
      review: { ...baseView.review, revision: 3 },
    };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await screen.findByRole('button', { name: /Submit 1 to agent/i });
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    expect(
      await screen.findByText(/Submit conflict detected \(revision 3 → 4\)/i),
    ).toBeInTheDocument();

    currentView = {
      ...baseView,
      review: {
        revision: 2,
        review: {
          ...baseView.review.review,
          generation: 'h'.repeat(32),
        },
      },
    };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    });
    expect(
      screen.queryByRole('button', { name: /Confirm Submit 1 to agent/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByText(
        'Stale rev 3 Review generation changed (revision 4 → 2); review the current state and submit again.',
      ),
    ).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Submit 1 to agent/i }));
    await waitFor(() => {
      expect(screen.queryByText(/Stale rev 3/i)).not.toBeInTheDocument();
    });
    expect(submittedPayloads.map((p) => p.expected_revision)).toEqual([1, 3, 2]);
  });

  it('remounts image previews on explicit Refresh without mounting HTML iframes or opening tabs, while preserving attachment cards and open comment editors', async () => {
    const view = makePlanView();
    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const openSpy = vi.spyOn(window, 'open').mockImplementation(() => null);

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(view);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    try {
      const user = userEvent.setup();
      const { container } = render(<App />);

      const imgBefore = (await screen.findByAltText(/Attachment preview for/i)) as HTMLImageElement;
      const htmlCardBefore = screen.getByRole('region', { name: /Attachment .*b9756446/i });
      const imgCardBefore = imgBefore.closest('section')!;
      expect(container.querySelector('iframe')).toBeNull();
      expect(openSpy).not.toHaveBeenCalled();

      await user.click(within(htmlCardBefore).getByRole('button', { name: 'Comment on attachment' }));
      const editorBefore = within(htmlCardBefore).getByLabelText(/Attachment comment on/i);
      await user.type(editorBefore, 'Unsaved attachment draft');

      await user.click(screen.getByRole('button', { name: 'Refresh' }));
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();
      });

      const imgAfter = screen.getByAltText(/Attachment preview for/i) as HTMLImageElement;
      const htmlCardAfter = screen.getByRole('region', { name: /Attachment .*b9756446/i });
      const imgCardAfter = imgAfter.closest('section')!;
      const editorAfter = within(htmlCardAfter).getByLabelText(/Attachment comment on/i);

      expect(container.querySelector('iframe')).toBeNull();
      expect(openSpy).not.toHaveBeenCalled();
      expect(imgAfter).not.toBe(imgBefore);
      expect(htmlCardAfter).toBe(htmlCardBefore);
      expect(imgCardAfter).toBe(imgCardBefore);
      expect(editorAfter).toBe(editorBefore);
      expect(editorAfter).toHaveValue('Unsaved attachment draft');
    } finally {
      openSpy.mockRestore();
    }
  });

  it('preserves deselection of already-visible comments when replaying an unsettled create draft after refresh while auto-selecting newly introduced replays', async () => {
    const planBUrl = 'cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling-b';
    const baseView = makePlanView();
    const existingId = baseView.review.review.comments[0].id;
    const planBView: PlanReviewView = {
      ...baseView,
      items: [
        {
          kind: 'index',
          url: planBUrl,
          title: 'Plan B',
          revision: 1,
          content: '# Plan B\nBody',
        },
      ],
      attachments: [],
      review: {
        revision: 1,
        review: {
          ...baseView.review.review,
          target: { kind: 'plan', plan_url: planBUrl },
          generation: 'gen-plan-b',
          comments: [],
        },
      },
      stale_comments: {},
    };

    let currentView: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision: 3 } : item,
      ),
    };
    const committedByKey = new Map<string, ReviewComment>();
    const postedCreates: Array<{ key: string; revision?: number; body: string }> = [];
    let failFirstWith500 = true;

    const planAApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const planBApiUrl = `http://localhost/api/plans/${encodeURIComponent(planBUrl)}`;

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planAApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === planBApiUrl && method === 'GET') {
        return jsonResponse(planBView);
      }
      if (url === `${planAApiUrl}/comments` && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body)) as {
          body: string;
          item_url: string;
          revision?: number;
          lines?: { start: number; end: number };
        };
        postedCreates.push({ key, revision: payload.revision, body: payload.body });

        const existingReplay = committedByKey.get(key);
        if (existingReplay) {
          return jsonResponse({
            ...currentView.review,
            comment_id: existingReplay.id,
          });
        }

        const created = makeCreatedPlanComment(
          `r${postedCreates.length}`.padEnd(32, '0').slice(0, 32),
          payload.body,
          PLAN_URL,
          currentView.review.review.url,
          {
            itemUrl: payload.item_url,
            revision: payload.revision,
            lines: payload.lines,
          },
        );
        committedByKey.set(key, created);
        currentView = {
          ...currentView,
          review: {
            ...currentView.review,
            revision: currentView.review.revision + 1,
            review: {
              ...currentView.review.review,
              comments: [...currentView.review.review.comments, created],
            },
          },
        };
        if (failFirstWith500) {
          return jsonResponse({ error: 'internal', message: 'Committed but response lost' }, 500);
        }
        return jsonResponse({
          ...currentView.review,
          comment_id: created.id,
        });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // 1. Committed comment response lost at rev 3 (unsettled payload retained)
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Committed lost rev 3');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Committed but response lost')).toBeInTheDocument();
    expect(within(planSection).getByLabelText(/Item comment on/i)).toHaveValue(
      'Committed lost rev 3',
    );

    // 2. Refresh / remount after plan item advances to rev 4 -> committed comment is now visible
    currentView = {
      ...currentView,
      items: currentView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision: 4 } : item,
      ),
    };
    failFirstWith500 = false;
    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', planBUrl));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(await screen.findByRole('region', { name: 'Plan: Plan B' })).toBeInTheDocument();
    await act(async () => {
      window.history.pushState(null, '', buildPlanUrl('http://localhost/', PLAN_URL));
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    const reloadedPlan = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });
    const committedArticle = reloadedPlan.querySelector(
      `article[data-comment-id="${'r1'.padEnd(32, '0').slice(0, 32)}"]`,
    )! as HTMLElement;
    expect(within(committedArticle).getByRole('checkbox')).toBeChecked();

    // Reviewer intentionally deselects the already-visible committed comment (keeping existingId checked)
    await user.click(within(committedArticle).getByRole('checkbox'));
    expect(within(committedArticle).getByRole('checkbox')).not.toBeChecked();
    expect(screen.getByRole('button', { name: 'Submit 1 to agent' })).toBeInTheDocument();

    // Reviewer retries the retained old draft -> replays original rev-3 payload + key ->
    // returns existing comment_id, which MUST remain deselected!
    await user.click(within(reloadedPlan).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(reloadedPlan).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    expect(postedCreates[1]).toEqual({
      key: postedCreates[0].key,
      revision: 3,
      body: 'Committed lost rev 3',
    });
    expect(within(committedArticle).getByRole('checkbox')).not.toBeChecked();
    const existingArticle = document.querySelector(
      `article[data-comment-id="${existingId}"]`,
    )! as HTMLElement;
    expect(within(existingArticle).getByRole('checkbox')).toBeChecked();
    expect(screen.getByRole('button', { name: 'Submit 1 to agent' })).toBeInTheDocument();

    // 3. Converse: lost-response replay WITHOUT any prior refresh/reload showing the new ID -> auto-selects it
    failFirstWith500 = true;
    await user.click(
      within(reloadedPlan).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(reloadedPlan).getByLabelText('Comment on L1'), 'Newly introduced replay');
    await user.click(within(reloadedPlan).getByRole('button', { name: 'Save comment' }));
    expect(await within(reloadedPlan).findByText('Committed but response lost')).toBeInTheDocument();

    failFirstWith500 = false;
    await user.click(within(reloadedPlan).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(reloadedPlan).getByText('Newly introduced replay')).toBeInTheDocument();
    });
    const newReplayId = Array.from(committedByKey.values())[1].id;
    const newReplayArticle = reloadedPlan.querySelector(
      `article[data-comment-id="${newReplayId}"]`,
    )! as HTMLElement;
    expect(within(newReplayArticle).getByRole('checkbox')).toBeChecked();
    expect(within(committedArticle).getByRole('checkbox')).not.toBeChecked();
    expect(screen.getByRole('button', { name: 'Submit 2 to agent' })).toBeInTheDocument();
  });

  it('reconciles late-committed 422 drafts, supports edited-body new keys, out-of-range rev reconciliation, and double-422 guard', async () => {
    const baseView = makePlanView();
    const rev3View: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL
          ? {
              ...item,
              revision: 3,
              content: 'Line 1\nLine 2\nLine 3\nLine 4 target\n',
            }
          : item,
      ),
    };
    const rev4ShortView: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL
          ? {
              ...item,
              revision: 4,
              content: 'Line 1\nLine 2 short\n',
            }
          : item,
      ),
    };

    let currentView: PlanReviewView = {
      ...rev3View,
      review: { ...rev3View.review, revision: 1 },
    };
    const initialCount = currentView.review.review.comments.length;

    interface StoredCreate {
      key: string;
      item_url: string;
      revision?: number;
      body: string;
      lines?: { start: number; end: number };
    }
    const recordedCreates: StoredCreate[] = [];
    const committedByKey = new Map<string, { payload: StoredCreate; comment: ReviewComment }>();
    const deferredByKey = new Map<string, StoredCreate>();
    let deferNextCreate = false;
    let force422OnKey: string | null = null;

    const commitCreate = (payload: StoredCreate, prefix: string) => {
      const comment = makeCreatedPlanComment(
        `${prefix}-${committedByKey.size + 1}`.padEnd(32, '0').slice(0, 32),
        payload.body,
        PLAN_URL,
        currentView.review.review.url,
        {
          itemUrl: payload.item_url,
          revision: payload.revision,
          lines: payload.lines,
        },
      );
      committedByKey.set(payload.key, { payload, comment });
      currentView = {
        ...currentView,
        review: {
          ...currentView.review,
          revision: currentView.review.revision + 1,
          review: {
            ...currentView.review.review,
            comments: [...currentView.review.review.comments, comment],
          },
        },
      };
      return comment;
    };

    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiUrl}/comments` && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body ?? '{}')) as Omit<StoredCreate, 'key'>;
        const recorded: StoredCreate = { key, ...payload };
        recordedCreates.push(recorded);

        if (force422OnKey === key) {
          return jsonResponse(
            {
              error: 'idempotency_key_reused',
              message: 'Idempotency key reused with different request',
            },
            422,
          );
        }

        const existing = committedByKey.get(key);
        if (existing) {
          const matches =
            existing.payload.item_url === payload.item_url &&
            existing.payload.revision === payload.revision &&
            existing.payload.body === payload.body &&
            existing.payload.lines?.start === payload.lines?.start &&
            existing.payload.lines?.end === payload.lines?.end;
          if (!matches) {
            return jsonResponse(
              {
                error: 'idempotency_key_reused',
                message: 'Idempotency key reused with different request',
              },
              422,
            );
          }
          return jsonResponse({ ...currentView.review, comment_id: existing.comment.id });
        }

        if (deferNextCreate) {
          deferNextCreate = false;
          deferredByKey.set(key, recorded);
          return jsonResponse({ error: 'internal', message: 'Network drop before ack' }, 500);
        }

        const item = currentView.items.find((entry) => entry.url === payload.item_url);
        if (item && payload.revision !== undefined && payload.revision !== item.revision) {
          return jsonResponse(
            { error: 'plan_item_changed', message: 'Plan item changed since draft' },
            409,
          );
        }

        const created = commitCreate(recorded, 'rec');
        return jsonResponse({ ...currentView.review, comment_id: created.id });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // 1. Out-of-range line draft after 500 -> 409 -> late commit -> "Check rev 3 save" recovers cleanly
    deferNextCreate = true;
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 4 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L4'), 'Out of range rev 3');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Network drop before ack')).toBeInTheDocument();
    const oobKey = recordedCreates[0].key;

    currentView = { ...rev4ShortView, review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 4')).toBeInTheDocument();
    });

    // Retry rev 3 -> gets 409 -> now in 'rebase' phase and out of range on 2-line rev 4
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    expect(within(planSection).getByRole('button', { name: 'Save comment' })).toBeDisabled();
    const checkRev3Btn = within(planSection).getByRole('button', { name: 'Check rev 3 save' });

    // Deferred rev 3 create now commits on backend; Check rev 3 save acknowledges without duplicating
    commitCreate(deferredByKey.get(oobKey)!, 'oob');
    deferredByKey.delete(oobKey);
    await user.click(checkRev3Btn);
    await waitFor(() => {
      expect(within(planSection).queryByLabelText('Comment on L4')).not.toBeInTheDocument();
    });
    expect(recordedCreates[2]).toMatchObject({ key: oobKey, revision: 3, lines: { start: 4, end: 4 } });
    expect(currentView.review.review.comments).toHaveLength(initialCount + 1);

    // 2. Reconcile 422 -> editing body creates a new logical comment with a fresh key
    currentView = { ...rev3View, review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 3')).toBeInTheDocument();
    });

    deferNextCreate = true;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Original whole');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Network drop before ack')).toBeInTheDocument();
    const origWholeKey = recordedCreates[3].key;

    currentView = { ...rev4ShortView, review: currentView.review };
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();

    // Deferred rev 3 commits -> rebase at rev 4 hits 422 -> reconcile_original banner appears
    commitCreate(deferredByKey.get(origWholeKey)!, 'whole');
    deferredByKey.delete(origWholeKey);
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(
      await within(planSection).findByText(/Earlier save at rev 3 already committed \(item is now rev 4\)/i),
    ).toBeInTheDocument();

    // Editing the body turns the draft into a new logical comment with a brand-new key
    const itemInput = within(planSection).getByLabelText(/Item comment on/i);
    await user.clear(itemInput);
    await user.type(itemInput, 'Follow-up edited whole');
    expect(
      within(planSection).queryByText(/Earlier save at rev 3 already committed/i),
    ).not.toBeInTheDocument();
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    const editedCreate = recordedCreates[recordedCreates.length - 1];
    expect(editedCreate.key).not.toBe(origWholeKey);
    expect(editedCreate.revision).toBe(4);
    expect(editedCreate.body).toBe('Follow-up edited whole');
    expect(currentView.review.review.comments).toHaveLength(initialCount + 3);

    // 3. Double-422 guard: if replaying original during reconcile_original itself gets 422, clears
    // pinned payload so the UI never loops in reconcile_original.
    currentView = { ...rev3View, review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 3')).toBeInTheDocument();
    });

    deferNextCreate = true;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Double 422 draft');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Network drop before ack')).toBeInTheDocument();
    const doubleKey = recordedCreates[recordedCreates.length - 1].key;

    currentView = { ...rev4ShortView, review: currentView.review };
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();

    force422OnKey = doubleKey;
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(
      await within(planSection).findByText(/Earlier save at rev 3 already committed \(item is now rev 4\)/i),
    ).toBeInTheDocument();

    // Second 422 while in reconcile_original exits reconcile_original instead of looping
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(
        within(planSection).queryByText(/Earlier save at rev 3 already committed/i),
      ).not.toBeInTheDocument();
    });
    expect(
      await within(planSection).findByText('Idempotency key reused with different request'),
    ).toBeInTheDocument();
  });

  it('auto-selects a delayed fresh create after manual Refresh reveals it unless reviewer explicitly changed its selection, while preserving in-place replay deselection', async () => {
    const baseView = makePlanView();
    const baseId = baseView.review.review.comments[0].id;
    let currentView: PlanReviewView = {
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision: 3 } : item,
      ),
    };

    let holdNextPost: {
      resolve: () => void;
    } | null = null;
    let failNextPost500AfterCommit = false;
    const committedByKey = new Map<string, ReviewComment>();
    let seq = 0;
    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiUrl}/comments` && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body ?? '{}')) as {
          body: string;
          item_url: string;
          revision?: number;
          lines?: { start: number; end: number };
        };

        const existing = committedByKey.get(key);
        if (existing) {
          return jsonResponse({ ...currentView.review, comment_id: existing.id });
        }

        seq += 1;
        const created = makeCreatedPlanComment(
          `f-${seq}`.padEnd(32, '0').slice(0, 32),
          payload.body,
          PLAN_URL,
          currentView.review.review.url,
          {
            itemUrl: payload.item_url,
            revision: payload.revision,
            lines: payload.lines,
          },
        );
        committedByKey.set(key, created);
        currentView = {
          ...currentView,
          review: {
            ...currentView.review,
            revision: currentView.review.revision + 1,
            review: {
              ...currentView.review.review,
              comments: [...currentView.review.review.comments, created],
            },
          },
        };

        if (holdNextPost) {
          const gate = holdNextPost;
          holdNextPost = null;
          await new Promise<void>((resolve) => {
            gate.resolve = resolve;
          });
        }

        if (failNextPost500AfterCommit) {
          failNextPost500AfterCommit = false;
          return jsonResponse({ error: 'internal', message: 'Committed but response lost' }, 500);
        }

        return jsonResponse({
          ...currentView.review,
          comment_id: created.id,
        });
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // Clicking "Clear (empty approval)" BEFORE creating a comment must not prevent auto-selecting the new comment.
    await user.click(screen.getByRole('button', { name: 'Clear (empty approval)' }));
    expect(screen.getByRole('button', { name: 'Submit to agent' })).toBeInTheDocument();

    // 1. Delayed fresh POST + manual Refresh reveals newId1 before POST resolves (no user touch)
    const gate1 = { resolve: () => {} };
    holdNextPost = gate1;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Delayed fresh auto');
    fireEvent.click(within(planSection).getByRole('button', { name: 'Save comment' }));

    await waitFor(() => {
      expect(committedByKey.size).toBe(1);
    });
    const freshId1 = Array.from(committedByKey.values())[0].id;

    // Refresh completes while POST is still in-flight; newId1 renders unchecked
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(
        within(planSection)
          .getAllByText('Delayed fresh auto')
          .filter((el) => el.tagName !== 'TEXTAREA'),
      ).toHaveLength(1);
    });
    const freshArticle1 = planSection.querySelector(
      `article[data-comment-id="${freshId1}"]`,
    )! as HTMLElement;
    expect(within(freshArticle1).getByRole('checkbox')).not.toBeChecked();

    // Delayed POST resolves -> auto-selects freshId1!
    await act(async () => {
      gate1.resolve();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(within(freshArticle1).getByRole('checkbox')).toBeChecked();
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    expect(screen.getByRole('button', { name: 'Submit 1 to agent' })).toBeInTheDocument();

    // 2. Delayed fresh POST + manual Refresh + reviewer explicitly toggles selection -> preserved!
    const gate2 = { resolve: () => {} };
    holdNextPost = gate2;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Delayed fresh deselected');
    fireEvent.click(within(planSection).getByRole('button', { name: 'Save comment' }));

    await waitFor(() => {
      expect(committedByKey.size).toBe(2);
    });
    const freshId2 = Array.from(committedByKey.values())[1].id;

    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(
        within(planSection)
          .getAllByText('Delayed fresh deselected')
          .filter((el) => el.tagName !== 'TEXTAREA'),
      ).toHaveLength(1);
    });
    const freshArticle2 = planSection.querySelector(
      `article[data-comment-id="${freshId2}"]`,
    )! as HTMLElement;
    // Reviewer explicitly toggles freshId2 on then off before delayed POST settles
    await user.click(within(freshArticle2).getByRole('checkbox'));
    expect(within(freshArticle2).getByRole('checkbox')).toBeChecked();
    await user.click(within(freshArticle2).getByRole('checkbox'));
    expect(within(freshArticle2).getByRole('checkbox')).not.toBeChecked();

    await act(async () => {
      gate2.resolve();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    expect(within(freshArticle2).getByRole('checkbox')).not.toBeChecked();
    expect(screen.getByRole('button', { name: 'Submit 1 to agent' })).toBeInTheDocument();

    // 3. In-place Refresh (no remount) after 500_commit:
    //    (a) untouched replay auto-selects; (b) explicitly deselected replay stays deselected.
    failNextPost500AfterCommit = true;
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'In-place replay auto');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Committed but response lost')).toBeInTheDocument();

    failNextPost500AfterCommit = true;
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'In-place replay deselected');
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[1]);
    expect(await within(planSection).findAllByText('Committed but response lost')).toHaveLength(2);

    const replayIdAuto = Array.from(committedByKey.values())[2].id;
    const replayIdDeselected = Array.from(committedByKey.values())[3].id;

    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(
        within(planSection)
          .getAllByText('In-place replay deselected')
          .filter((el) => el.tagName !== 'TEXTAREA'),
      ).toHaveLength(1);
    });

    const replayAutoArticle = planSection.querySelector(
      `article[data-comment-id="${replayIdAuto}"]`,
    )! as HTMLElement;
    const replayDeselectedArticle = planSection.querySelector(
      `article[data-comment-id="${replayIdDeselected}"]`,
    )! as HTMLElement;

    // Explicitly touch replayIdDeselected (select then deselect); leave replayIdAuto untouched
    await user.click(within(replayDeselectedArticle).getByRole('checkbox'));
    await user.click(within(replayDeselectedArticle).getByRole('checkbox'));
    expect(within(replayDeselectedArticle).getByRole('checkbox')).not.toBeChecked();

    // Replay whole-item (untouched -> auto-selected) and line (explicitly deselected -> stays unchecked)
    await user.click(within(planSection).getAllByRole('button', { name: 'Save comment' })[0]);
    await waitFor(() => {
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });
    expect(within(replayAutoArticle).getByRole('checkbox')).toBeChecked();

    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(planSection).queryByLabelText('Comment on L1')).not.toBeInTheDocument();
    });
    expect(within(replayDeselectedArticle).getByRole('checkbox')).not.toBeChecked();
    expect(
      within(document.querySelector(`article[data-comment-id="${baseId}"]`)! as HTMLElement).getByRole(
        'checkbox',
      ),
    ).not.toBeChecked();
    expect(screen.getByRole('button', { name: 'Submit 2 to agent' })).toBeInTheDocument();
  });

  it('retains visible submit rejection notice across manual Refresh rev advance while rejecting out-of-order reads and clearing notice on fresh submit', async () => {
    const baseView = makePlanView();
    const rev1View: PlanReviewView = {
      ...baseView,
      review: { ...baseView.review, revision: 1 },
    };
    const rev2View: PlanReviewView = {
      ...baseView,
      review: { ...baseView.review, revision: 2 },
    };
    const rev3View: PlanReviewView = {
      ...baseView,
      review: { ...baseView.review, revision: 3 },
    };
    let currentView: PlanReviewView = rev1View;
    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const submittedPayloads: Array<{ generation: string; expected_revision: number }> = [];

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiUrl}/submit` && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as {
          generation: string;
          expected_revision: number;
        };
        submittedPayloads.push({
          generation: body.generation,
          expected_revision: body.expected_revision,
        });
        if (body.expected_revision === 1) {
          currentView = rev2View;
          return jsonResponse(
            { error: 'revision_conflict', message: 'Stale submit rev 1' },
            409,
          );
        }
        currentView = {
          ...currentView,
          review: {
            ...currentView.review,
            revision: body.expected_revision + 1,
            review: {
              ...currentView.review.review,
              reviewers: {
                '7': {
                  author: { kind: 'github', github_user_id: 7, login: 'alice' },
                  selected: [{ id: 'c'.repeat(32), content_version: 1 }],
                },
              },
            },
          },
        };
        return jsonResponse(currentView.review);
      }
      return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText('Old line feedback');

    // 1. Submit at rev 1 -> 409 -> full-view GET applies rev 2 and shows Confirm
    await user.click(screen.getByRole('button', { name: 'Submit 1 to agent' }));
    expect(
      await screen.findByText(/Submit conflict detected \(revision 1 → 2\)/i),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Confirm Submit 1 to agent/i })).toBeEnabled();

    // 2. Reverse-order protection: manual Refresh returns stale rev 1 -> ignored, Confirm stays active
    currentView = rev1View;
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();
    });
    expect(screen.getByText(/Submit conflict detected \(revision 1 → 2\)/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Confirm Submit 1 to agent/i })).toBeEnabled();

    // 3. Forward manual Refresh applies rev 3 -> stale Confirm removed, rejection notice stays visible
    currentView = rev3View;
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(screen.queryByText(/Submit conflict detected/i)).not.toBeInTheDocument();
    });
    expect(
      screen.queryByRole('button', { name: /Confirm Submit 1 to agent/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByText(
        'Stale submit rev 1 Review updated again (revision 2 → 3); review the current state and submit again.',
      ),
    ).toBeInTheDocument();

    // 4. Fresh Submit uses rev 3, succeeds, clears rejection notice, and shows Ready state
    await user.click(screen.getByRole('button', { name: 'Submit 1 to agent' }));
    await waitFor(() => {
      expect(screen.getByText(/Ready \(1 selected\)/i)).toBeInTheDocument();
    });
    expect(screen.queryByText(/Stale submit rev 1/i)).not.toBeInTheDocument();
    expect(submittedPayloads).toEqual([
      { generation: rev1View.review.review.generation, expected_revision: 1 },
      { generation: rev1View.review.review.generation, expected_revision: 3 },
    ]);
  });

  it('recovers a committed same-key rebase after lost response and further item advance without duplicating or prematurely clearing the draft', async () => {
    const baseView = makePlanView();
    const withRev = (revision: number, content: string): PlanReviewView => ({
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision, content } : item,
      ),
    });

    const rev3View = withRev(3, 'Line 1\nLine 2\nLine 3\n');
    const rev4View = withRev(4, 'Line 1 updated\nLine 2\nLine 3\n');
    const rev5View = withRev(5, 'Line 1 updated again\nLine 2\nLine 3\n');

    let currentView: PlanReviewView = {
      ...rev3View,
      review: { ...rev3View.review, revision: 1 },
    };
    const initialCount = currentView.review.review.comments.length;

    interface RecordedCreate {
      key: string;
      item_url: string;
      revision?: number;
      body: string;
      lines?: { start: number; end: number };
    }
    const recordedCreates: RecordedCreate[] = [];
    const committedByKey = new Map<string, { payload: RecordedCreate; comment: ReviewComment }>();
    let next500Mode: 'none' | 'no_commit' | 'commit_then_500' = 'no_commit';

    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiUrl}/comments` && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body ?? '{}')) as Omit<RecordedCreate, 'key'>;
        const recorded: RecordedCreate = { key, ...payload };
        recordedCreates.push(recorded);

        // Backend order (create.rs + idempotency.rs): check idempotency before comment_anchor (409).
        const existing = committedByKey.get(key);
        if (existing) {
          const matches =
            existing.payload.item_url === payload.item_url &&
            existing.payload.revision === payload.revision &&
            existing.payload.body === payload.body &&
            existing.payload.lines?.start === payload.lines?.start &&
            existing.payload.lines?.end === payload.lines?.end;
          if (!matches) {
            return jsonResponse(
              {
                error: 'idempotency_key_reused',
                message: 'Idempotency key reused with different request',
              },
              422,
            );
          }
          return jsonResponse({ ...currentView.review, comment_id: existing.comment.id });
        }

        if (next500Mode === 'no_commit') {
          next500Mode = 'none';
          return jsonResponse({ error: 'internal', message: 'Network drop before commit' }, 500);
        }

        const item = currentView.items.find((entry) => entry.url === payload.item_url);
        if (item && payload.revision !== undefined && payload.revision !== item.revision) {
          return jsonResponse(
            { error: 'plan_item_changed', message: 'Plan item changed since draft' },
            409,
          );
        }

        const comment = makeCreatedPlanComment(
          `reb-${committedByKey.size + 1}`.padEnd(32, '0').slice(0, 32),
          payload.body,
          PLAN_URL,
          currentView.review.review.url,
          {
            itemUrl: payload.item_url,
            revision: payload.revision,
            lines: payload.lines,
          },
        );
        committedByKey.set(key, { payload: recorded, comment });
        currentView = {
          ...currentView,
          review: {
            ...currentView.review,
            revision: currentView.review.revision + 1,
            review: {
              ...currentView.review.review,
              comments: [...currentView.review.review.comments, comment],
            },
          },
        };

        if (next500Mode === 'commit_then_500') {
          next500Mode = 'none';
          return jsonResponse({ error: 'internal', message: 'Response lost after commit' }, 500);
        }

        return jsonResponse({ ...currentView.review, comment_id: comment.id });
      }
      return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // 1. Original rev 3 request fails before committing (500_no_commit).
    await user.click(
      within(planSection).getByRole('button', { name: 'Select line 1 of Plan Review Tooling' }),
    );
    await user.type(within(planSection).getByLabelText('Comment on L1'), 'Rebase commit recovery');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Network drop before commit')).toBeInTheDocument();
    const idempKey = recordedCreates[0].key;

    // 2. Item advances to rev 4; retrying rev 3 receives 409 -> user explicitly confirms rev 4.
    currentView = { ...rev4View, review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 4')).toBeInTheDocument();
    });
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    await user.click(within(planSection).getByRole('button', { name: 'Confirm rev 4' }));

    // 3. Explicit same-key rebase at rev 4 COMMITS on server, but its response is lost (500).
    next500Mode = 'commit_then_500';
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Response lost after commit')).toBeInTheDocument();
    // Draft must remain open until the saved comment is actually acknowledged.
    expect(within(planSection).getByLabelText('Comment on L1')).toHaveValue('Rebase commit recovery');

    // 4. Item advances further to rev 5; UI surfaces the uncertain rev 4 attempt and replays rev 4.
    currentView = { ...rev5View, review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 5')).toBeInTheDocument();
    });
    expect(
      within(planSection).getByText(/Previous save at rev 4 may have committed \(item is now rev 5\)/i),
    ).toBeInTheDocument();
    expect(within(planSection).getByLabelText('Comment on L1')).toHaveValue('Rebase commit recovery');

    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(planSection).queryByLabelText('Comment on L1')).not.toBeInTheDocument();
    });

    const expectedGen = rev3View.review.review.generation;
    expect(recordedCreates).toEqual([
      {
        key: idempKey,
        generation: expectedGen,
        item_url: PLAN_URL,
        revision: 3,
        body: 'Rebase commit recovery',
        lines: { start: 1, end: 1 },
      },
      {
        key: idempKey,
        generation: expectedGen,
        item_url: PLAN_URL,
        revision: 3,
        body: 'Rebase commit recovery',
        lines: { start: 1, end: 1 },
      },
      {
        key: idempKey,
        generation: expectedGen,
        item_url: PLAN_URL,
        revision: 4,
        body: 'Rebase commit recovery',
        lines: { start: 1, end: 1 },
      },
      {
        key: idempKey,
        generation: expectedGen,
        item_url: PLAN_URL,
        revision: 4,
        body: 'Rebase commit recovery',
        lines: { start: 1, end: 1 },
      },
    ]);
    expect(currentView.review.review.comments).toHaveLength(initialCount + 1);
    expect(currentView.review.review.comments.at(-1)?.anchor.plan?.revision).toBe(4);
    expect(within(planSection).getByText('Rebase commit recovery')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Submit 2 to agent' })).toBeInTheDocument();
  });

  it('steps back through multiple uncertain rebase candidates on 422 without dropping an earlier late commit', async () => {
    const baseView = makePlanView();
    const withRev = (revision: number): PlanReviewView => ({
      ...baseView,
      items: baseView.items.map((item) =>
        item.url === PLAN_URL ? { ...item, revision } : item,
      ),
    });

    let currentView: PlanReviewView = {
      ...withRev(3),
      review: { ...baseView.review, revision: 1 },
    };
    const initialCount = currentView.review.review.comments.length;

    interface RecordedCreate {
      key: string;
      item_url: string;
      revision?: number;
      body: string;
      lines?: { start: number; end: number };
    }
    const recordedCreates: RecordedCreate[] = [];
    const committedByKey = new Map<string, { payload: RecordedCreate; comment: ReviewComment }>();
    const deferredByKey = new Map<string, RecordedCreate>();
    let failNext500Mode: 'none' | 'defer' | 'no_commit' = 'defer';

    const commitCreate = (payload: RecordedCreate) => {
      const comment = makeCreatedPlanComment(
        `step-${committedByKey.size + 1}`.padEnd(32, '0').slice(0, 32),
        payload.body,
        PLAN_URL,
        currentView.review.review.url,
        {
          itemUrl: payload.item_url,
          revision: payload.revision,
          lines: payload.lines,
        },
      );
      committedByKey.set(payload.key, { payload, comment });
      currentView = {
        ...currentView,
        review: {
          ...currentView.review,
          revision: currentView.review.revision + 1,
          review: {
            ...currentView.review.review,
            comments: [...currentView.review.review.comments, comment],
          },
        },
      };
      return comment;
    };

    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method, init) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(currentView);
      }
      if (url === `${planApiUrl}/comments` && method === 'POST') {
        const headers = new Headers(init?.headers);
        const key = headers.get('Idempotency-Key') ?? '';
        const payload = JSON.parse(String(init?.body ?? '{}')) as Omit<RecordedCreate, 'key'>;
        const recorded: RecordedCreate = { key, ...payload };
        recordedCreates.push(recorded);

        const existing = committedByKey.get(key);
        if (existing) {
          const matches =
            existing.payload.item_url === payload.item_url &&
            existing.payload.revision === payload.revision &&
            existing.payload.body === payload.body &&
            existing.payload.lines?.start === payload.lines?.start &&
            existing.payload.lines?.end === payload.lines?.end;
          if (!matches) {
            return jsonResponse(
              {
                error: 'idempotency_key_reused',
                message: 'Idempotency key reused with different request',
              },
              422,
            );
          }
          return jsonResponse({ ...currentView.review, comment_id: existing.comment.id });
        }

        if (failNext500Mode === 'defer') {
          failNext500Mode = 'none';
          deferredByKey.set(key, recorded);
          return jsonResponse({ error: 'internal', message: 'Deferred create' }, 500);
        }
        if (failNext500Mode === 'no_commit') {
          failNext500Mode = 'none';
          return jsonResponse({ error: 'internal', message: 'Transient 500 no commit' }, 500);
        }

        const item = currentView.items.find((entry) => entry.url === payload.item_url);
        if (item && payload.revision !== undefined && payload.revision !== item.revision) {
          return jsonResponse(
            { error: 'plan_item_changed', message: 'Plan item changed since draft' },
            409,
          );
        }

        const created = commitCreate(recorded);
        return jsonResponse({ ...currentView.review, comment_id: created.id });
      }
      return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });

    // 1. Rev 3 item comment gets 500 (deferred).
    await user.click(within(planSection).getByRole('button', { name: 'Comment on item' }));
    await user.type(within(planSection).getByLabelText(/Item comment on/i), 'Multi-hop item comment');
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Deferred create')).toBeInTheDocument();
    const sharedKey = recordedCreates[0].key;

    // 2. Item advances to rev 4 -> replay rev 3 gets 409 -> rebase rev 4 gets 500 (no commit).
    currentView = { ...withRev(4), review: currentView.review };
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Plan item changed since draft')).toBeInTheDocument();
    failNext500Mode = 'no_commit';
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(await within(planSection).findByText('Transient 500 no commit')).toBeInTheDocument();

    // 3. Item advances to rev 5, and the deferred rev 3 create finally commits late on the server.
    currentView = { ...withRev(5), review: currentView.review };
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(within(planSection).getByText('rev 5')).toBeInTheDocument();
    });
    expect(
      within(planSection).getByText(/Previous save at rev 4 may have committed \(item is now rev 5\)/i),
    ).toBeInTheDocument();
    commitCreate(deferredByKey.get(sharedKey)!);
    deferredByKey.delete(sharedKey);

    // 4. Replaying rev 4 collides with committed rev 3 (422) -> steps back to reconcile rev 3!
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    expect(
      await within(planSection).findByText(/Earlier save at rev 3 already committed \(item is now rev 5\)/i),
    ).toBeInTheDocument();
    expect(within(planSection).getByLabelText(/Item comment on/i)).toHaveValue('Multi-hop item comment');

    // 5. Saving again acknowledges the rev 3 comment under the same key and clears the draft.
    await user.click(within(planSection).getByRole('button', { name: 'Save comment' }));
    await waitFor(() => {
      expect(within(planSection).queryByLabelText(/Item comment on/i)).not.toBeInTheDocument();
    });

    expect(recordedCreates.map((c) => [c.key, c.revision])).toEqual([
      [sharedKey, 3],
      [sharedKey, 3],
      [sharedKey, 4],
      [sharedKey, 4],
      [sharedKey, 3],
    ]);
    expect(currentView.review.review.comments).toHaveLength(initialCount + 1);
    expect(currentView.review.review.comments.at(-1)?.anchor.plan?.revision).toBe(3);
    expect(within(planSection).getByText('Multi-hop item comment')).toBeInTheDocument();
  });

  it('routes eligible HTML attachments to new-tab links in sidebar and rendered Markdown while keeping ineligible HTML selecting its refusal card', async () => {
    const oversizedHtmlUrl =
      'cid:media:pantheon%2Fdaedalus/ayLHiQ/9999999999999999999999999999999999999999999999999999999999999999';
    const baseView = makePlanView();
    const view: PlanReviewView = {
      ...baseView,
      items: [
        {
          ...baseView.items[0],
          content: [
            '---',
            'title: Plan Review Tooling',
            '---',
            '# Overview',
            `[Eligible HTML](${HTML_ATT_URL})`,
            `![Eligible HTML Image](${HTML_ATT_URL})`,
            `[Oversized HTML](${oversizedHtmlUrl})`,
          ].join('\n'),
        },
        ...baseView.items.slice(1),
      ],
      attachments: [
        baseView.attachments[0],
        {
          url: oversizedHtmlUrl,
          mime_type: 'text/html',
          size: 9_000_000,
          eligible: false,
          preview: 'html',
          reason: 'too_large',
          referenced_by: [PLAN_URL],
          href: null,
        },
      ],
    };

    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    const expectedHtmlHref = HTML_HREF;
    const openSpy = vi.spyOn(window, 'open').mockImplementation(() => null);
    const scrollIntoViewMock = vi.fn();
    Element.prototype.scrollIntoView = scrollIntoViewMock;

    vi.stubGlobal('EventSource', vi.fn());
    stubPlanFetch(async (url, method) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(view);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    try {
      const user = userEvent.setup();
      const { container } = render(<App />);

      const sidebar = await screen.findByRole('navigation', { name: 'Plan items navigation' });
      expect(container.querySelector('iframe')).toBeNull();
      expect(openSpy).not.toHaveBeenCalled();

      // Sidebar: eligible HTML is a native _blank link; ineligible HTML is a button selecting its refusal card.
      const eligibleSidebarLink = within(sidebar).getByRole('link', { name: /b9756446/i });
      expect(eligibleSidebarLink).toHaveAttribute('href', expectedHtmlHref);
      expect(eligibleSidebarLink).toHaveAttribute('target', '_blank');
      expect(eligibleSidebarLink).toHaveAttribute('rel', 'noopener noreferrer');

      const ineligibleSidebarBtn = within(sidebar).getByRole('button', { name: /99999999/i });
      await user.click(ineligibleSidebarBtn);
      const ineligibleCard = screen.getByRole('region', { name: /Attachment .*99999999/i });
      expect(within(ineligibleCard).getByText('Attachment exceeds preview size limit')).toBeInTheDocument();
      expect(scrollIntoViewMock).toHaveBeenCalled();

      // Rendered Markdown: eligible ordinary & image-style links open in new tab; ineligible HTML selects refusal card.
      const planSection = screen.getByRole('region', { name: 'Plan: Plan Review Tooling' });
      await user.click(within(planSection).getByRole('button', { name: 'Rendered' }));

      const mdEligibleLink = within(planSection).getByRole('link', { name: 'Eligible HTML' });
      expect(mdEligibleLink).toHaveAttribute('href', expectedHtmlHref);
      expect(mdEligibleLink).toHaveAttribute('target', '_blank');
      expect(mdEligibleLink).toHaveAttribute('rel', 'noopener noreferrer');

      const mdEligibleImageLink = within(planSection).getByRole('link', {
        name: '[Image: Eligible HTML Image]',
      });
      expect(mdEligibleImageLink).toHaveAttribute('href', expectedHtmlHref);
      expect(mdEligibleImageLink).toHaveAttribute('target', '_blank');
      expect(mdEligibleImageLink).toHaveAttribute('rel', 'noopener noreferrer');

      scrollIntoViewMock.mockClear();
      const mdIneligibleLink = within(planSection).getByRole('link', { name: 'Oversized HTML' });
      expect(mdIneligibleLink).toHaveAttribute('href', oversizedHtmlUrl);
      expect(mdIneligibleLink).not.toHaveAttribute('target');
      await user.click(mdIneligibleLink);
      expect(scrollIntoViewMock).toHaveBeenCalled();
      expect(openSpy).not.toHaveBeenCalled();
    } finally {
      openSpy.mockRestore();
    }
  });

  it('renders cid links to absent items as plain references in both plan text and comments while keeping in-plan links clickable', async () => {
    const otherPlanTaskUrl = 'cid:plan:pantheon%2Fdaedalus/other/other-plan/tasks/t9';
    const unknownAttUrl = 'cid:media:pantheon%2Fdaedalus/other/deadbeef';
    const view = makePlanView();
    view.items = [
      {
        ...view.items[0],
        content: [
          '---',
          'title: Plan Review Tooling',
          '---',
          `[Open Task](${TASK_URL})`,
          '',
          `[Other Plan Task](${otherPlanTaskUrl})`,
          '',
          `[Unknown Att](${unknownAttUrl})`,
        ].join('\n'),
      },
      view.items[1],
    ];
    view.review.review.comments = [
      makeCreatedPlanComment(
        'f'.repeat(32),
        [
          `Comment [Open Task](${TASK_URL})`,
          `Comment [Other Plan Task](${otherPlanTaskUrl})`,
          `Comment [Unknown Att](${unknownAttUrl})`,
        ].join('\n'),
        PLAN_URL,
        view.review.review.url,
        { itemUrl: PLAN_URL, revision: 1 },
      ),
    ];

    const planApiUrl = `http://localhost/api/plans/${encodeURIComponent(PLAN_URL)}`;
    stubPlanFetch(async (url, method) => {
      if (url === planApiUrl && method === 'GET') {
        return jsonResponse(view);
      }
      return jsonResponse({ error: 'unexpected', message: url }, 500);
    });

    const user = userEvent.setup();
    render(<App />);
    const planSection = await screen.findByRole('region', { name: 'Plan: Plan Review Tooling' });
    await user.click(within(planSection).getByRole('button', { name: 'Rendered' }));

    const commentBody = planSection.querySelector('.rv-comment-body') as HTMLElement;
    expect(within(commentBody).getByRole('link', { name: 'Open Task' })).toHaveAttribute(
      'href',
      TASK_URL,
    );
    expect(within(commentBody).getByText('Other Plan Task').tagName).toBe('SPAN');
    expect(within(commentBody).getByText('Unknown Att').tagName).toBe('SPAN');
    expect(commentBody.querySelector(`a[href="${otherPlanTaskUrl}"]`)).toBeNull();
    expect(commentBody.querySelector(`a[href="${unknownAttUrl}"]`)).toBeNull();

    const planMarkdown = planSection.querySelector('.rv-plan-markdown') as HTMLElement;
    expect(within(planMarkdown).getByRole('link', { name: 'Open Task' })).toHaveAttribute(
      'href',
      TASK_URL,
    );
    expect(within(planMarkdown).getByText('Other Plan Task').tagName).toBe('SPAN');
    expect(within(planMarkdown).getByText('Unknown Att').tagName).toBe('SPAN');
    expect(planMarkdown.querySelector(`a[href="${otherPlanTaskUrl}"]`)).toBeNull();
    expect(planMarkdown.querySelector(`a[href="${unknownAttUrl}"]`)).toBeNull();
  });
});
