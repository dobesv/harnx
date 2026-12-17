// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App.tsx';
import {
  FILE_FETCH_CONCURRENCY,
  FILE_FETCH_TIMEOUT_MS,
  FILE_PREFETCH_ROOT_MARGIN,
  FileFetchScheduler,
} from '../lib/fileScheduler.ts';
import { fileKey } from '../lib/reviewState.ts';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  ReviewVersion,
  Snapshot,
  ViewedFile,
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

class ControlledIntersectionObserver implements IntersectionObserver {
  static instances: ControlledIntersectionObserver[] = [];
  static initialVisiblePaths: Set<string> | null = null;

  readonly root: Element | Document | null;
  readonly rootMargin: string;
  readonly scrollMargin: string = '0px';
  readonly thresholds: ReadonlyArray<number>;
  private readonly callback: IntersectionObserverCallback;
  private readonly observedByPath = new Map<string, Element>();
  private readonly pathByElement = new Map<Element, string>();

  constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
    this.callback = callback;
    this.root = options?.root ?? null;
    this.rootMargin = options?.rootMargin ?? '0px';
    const t = options?.threshold ?? 0;
    this.thresholds = Array.isArray(t) ? t : [t];
    ControlledIntersectionObserver.instances.push(this);
  }

  observe(target: Element): void {
    const path = target.getAttribute('data-file-path');
    if (!path) return;
    this.observedByPath.set(path, target);
    this.pathByElement.set(target, path);
    const initialSet = ControlledIntersectionObserver.initialVisiblePaths;
    if (initialSet !== null) {
      const visible = initialSet.has(path);
      queueMicrotask(() => {
        if (this.pathByElement.get(target) === path) {
          this.emitPaths([{ path, isIntersecting: visible }]);
        }
      });
    }
  }

  unobserve(target: Element): void {
    const path = this.pathByElement.get(target);
    if (path !== undefined) {
      this.observedByPath.delete(path);
      this.pathByElement.delete(target);
    }
  }

  disconnect(): void {
    this.observedByPath.clear();
    this.pathByElement.clear();
  }

  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }

  emitPaths(updates: { path: string; isIntersecting: boolean }[]): void {
    const entries: IntersectionObserverEntry[] = [];
    for (const { path, isIntersecting } of updates) {
      const target = this.observedByPath.get(path);
      if (!target) continue;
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
      entries.push({
        boundingClientRect: rect,
        intersectionRatio: isIntersecting ? 1 : 0,
        intersectionRect: rect,
        isIntersecting,
        rootBounds: rect,
        target,
        time: Date.now(),
      });
    }
    if (entries.length > 0) {
      this.callback(entries, this);
    }
  }

  static latest(): ControlledIntersectionObserver {
    const observer = ControlledIntersectionObserver.instances.at(-1);
    if (!observer) {
      throw new Error('No ControlledIntersectionObserver instance created');
    }
    return observer;
  }

  static async waitForLatest(minCount = 1): Promise<ControlledIntersectionObserver> {
    await waitFor(() => {
      expect(ControlledIntersectionObserver.instances.length).toBeGreaterThanOrEqual(minCount);
    });
    return ControlledIntersectionObserver.latest();
  }
}

async function settleFakeTimersUntil(condition: () => boolean, maxTicks = 50): Promise<void> {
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

function makeFiles(count: number, prefix = 'src/file'): FileEntry[] {
  return Array.from({ length: count }, (_, index) => {
    const padded = String(index).padStart(3, '0');
    const path = `${prefix}-${padded}.ts`;
    return {
      status: 'M',
      old_path: path,
      new_path: path,
      old_id: String(index + 1).padStart(40, '0'),
      new_id: String(index + 1001).padStart(40, '0'),
      old_mode: '100644',
      new_mode: '100644',
      additions: 1,
      deletions: 1,
      binary: false,
      large: false,
    };
  });
}

function makeReview(revision: number, gen = generation, sha = headSha): ReviewVersion {
  return {
    revision,
    review: {
      repository: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      target: { kind: 'commit', repo_id: 42, head_sha: sha },
      generation: gen,
      url: `http://localhost/review/owner/repo/compare/${baseSha}...${sha}?repo_id=42&merge_base_sha=${mergeBaseSha}&base_label=main&head_label=feature`,
      comments: [],
      reviewers: {},
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    },
  };
}

function makeComparison(files: FileEntry[], review: ReviewVersion): ComparisonWithReview {
  return {
    snapshot: {
      repo: review.review.repository!,
      source: 'github',
      base_sha: baseSha,
      head_sha: review.review.target.kind === 'plan' ? headSha : review.review.target.head_sha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    },
    target: review.review.target,
    files,
    url: review.review.url,
    branches: {
      base: 'main',
      head: 'feature',
      remote_head_matches_pin: true,
    },
    pr: {
      pull_request: null,
      open_url: 'https://github.com/owner/repo/compare/main...feature?expand=1',
      unavailable: false,
    },
    review,
  };
}

interface DeferredFileRequest {
  path: string;
  signal: AbortSignal | undefined;
  settled: boolean;
  resolve: (response: Response) => void;
  reject: (reason?: unknown) => void;
}

function makeFileContent(file: FileEntry, tag = 'loaded'): FileContent {
  return {
    file,
    old_content: `// old ${tag}\nexport const v = 1;\n`,
    new_content: `// new ${tag}\nexport const v = 2;\n`,
    patch: null,
    placeholder: null,
  };
}

async function flushMicrotasks(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe('Lazy file-fetch scheduler (R6 / D9)', () => {
  beforeEach(() => {
    MockEventSource.instances = [];
    ControlledIntersectionObserver.instances = [];
    ControlledIntersectionObserver.initialVisiblePaths = null;
    vi.stubGlobal('EventSource', MockEventSource);
    vi.stubGlobal('IntersectionObserver', ControlledIntersectionObserver);

    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/review/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(null, '', '/review/owner/repo/compare/main...feature');
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('200-file comparison fetches only visible/near cards in initial viewport (and skips collapsed viewed cards)', async () => {
    const files = makeFiles(200);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const requestedPaths: string[] = [];

    // Viewport + 400px rootMargin covers the first 6 cards (out of 200).
    // Card 002 is marked viewed (collapsed), so only 5 visible uncollapsed cards should fetch.
    const visibleNearPaths = new Set([
      'src/file-000.ts',
      'src/file-001.ts',
      'src/file-002.ts',
      'src/file-003.ts',
      'src/file-004.ts',
      'src/file-005.ts',
    ]);
    ControlledIntersectionObserver.initialVisiblePaths = visibleNearPaths;

    const viewedFiles: Record<string, ViewedFile> = {
      'src/file-002.ts': {
        base_sha: baseSha,
        merge_base_sha: mergeBaseSha,
        path: 'src/file-002.ts',
        old_id: files[2].old_id,
        new_id: files[2].new_id,
        viewed: true,
        collapsed: true,
      },
    };

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-200',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 1,
            viewed: {
              generation,
              github_user_id: 7,
              files: viewedFiles,
            },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          return jsonResponse(makeFileContent(payload.file));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await screen.findByText('@alice');

    await waitFor(() => {
      expect(requestedPaths).toHaveLength(5);
    });
    expect(ControlledIntersectionObserver.latest().rootMargin).toBe(FILE_PREFETCH_ROOT_MARGIN);
    expect(requestedPaths).toEqual([
      'src/file-000.ts',
      'src/file-001.ts',
      'src/file-003.ts',
      'src/file-004.ts',
      'src/file-005.ts',
    ]);
  });

  it('caps concurrent api/file reads at 4 while scrolling through 10 visible cards', async () => {
    const files = makeFiles(12);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending: DeferredFileRequest[] = [];
    const requestedPaths: string[] = [];
    let currentInFlight = 0;
    let maxInFlight = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-cap',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          currentInFlight += 1;
          maxInFlight = Math.max(maxInFlight, currentInFlight);
          return new Promise<Response>((resolve, reject) => {
            const req: DeferredFileRequest = {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve: (res) => {
                if (!req.settled) {
                  req.settled = true;
                  currentInFlight -= 1;
                }
                resolve(res);
              },
              reject: (err) => {
                if (!req.settled) {
                  req.settled = true;
                  currentInFlight -= 1;
                }
                reject(err);
              },
            };
            pending.push(req);
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await screen.findByLabelText('Diff for src/file-011.ts');

    const observer = await ControlledIntersectionObserver.waitForLatest();
    await act(async () => {
      observer.emitPaths(
        Array.from({ length: 10 }, (_, idx) => ({
          path: `src/file-${String(idx).padStart(3, '0')}.ts`,
          isIntersecting: true,
        })),
      );
    });

    await waitFor(() => {
      expect(pending).toHaveLength(FILE_FETCH_CONCURRENCY);
    });
    expect(currentInFlight).toBe(4);
    expect(maxInFlight).toBe(4);
    expect(requestedPaths).toEqual([
      'src/file-000.ts',
      'src/file-001.ts',
      'src/file-002.ts',
      'src/file-003.ts',
    ]);

    // Resolve one at a time and verify each frees a slot for the next queued card
    for (let i = 0; i < 10; i += 1) {
      await waitFor(() => expect(pending[i]).toBeDefined());
      await act(async () => {
        pending[i].resolve(jsonResponse(makeFileContent(files[i])));
        await Promise.resolve();
      });
    }

    await waitFor(() => expect(requestedPaths).toHaveLength(10));
    expect(maxInFlight).toBeLessThanOrEqual(4);
    expect(currentInFlight).toBe(0);
  });

  it('prioritizes expanding a collapsed or queued file ahead of visibility queue without duplicate fetches', async () => {
    const files = makeFiles(8);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending = new Map<string, DeferredFileRequest>();
    const requestedPaths: string[] = [];

    const viewedFiles: Record<string, ViewedFile> = {
      'src/file-007.ts': {
        base_sha: baseSha,
        merge_base_sha: mergeBaseSha,
        path: 'src/file-007.ts',
        old_id: files[7].old_id,
        new_id: files[7].new_id,
        viewed: true,
        collapsed: true,
      },
    };

    let viewedRevision = 1;
    let putViewedCalls = 0;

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
            csrf_token: 'csrf-expand',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed') && method === 'GET') {
          return jsonResponse({
            revision: viewedRevision,
            viewed: {
              generation,
              github_user_id: 7,
              files: { ...viewedFiles },
            },
            review,
          } satisfies ViewedVersion);
        }
        if (url.includes('/viewed') && method === 'PUT') {
          putViewedCalls += 1;
          viewedRevision += 1;
          const payload = JSON.parse(String(init?.body)) as { file: ViewedFile };
          viewedFiles[payload.file.path] = payload.file;
          return jsonResponse({
            revision: viewedRevision,
            viewed: {
              generation,
              github_user_id: 7,
              files: { ...viewedFiles },
            },
          });
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          return new Promise<Response>((resolve, reject) => {
            pending.set(path, {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            });
          });
        }
        return jsonResponse({ error: 'unexpected', message: `${method} ${url}` }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    await screen.findByLabelText('Diff for src/file-007.ts');

    const observer = await ControlledIntersectionObserver.waitForLatest();
    // Fill all 4 slots (0..3) and queue 4..6 via visibility
    await act(async () => {
      observer.emitPaths(
        Array.from({ length: 7 }, (_, idx) => ({
          path: `src/file-${String(idx).padStart(3, '0')}.ts`,
          isIntersecting: true,
        })),
      );
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(4));

    // Also expand collapsed file-007 (triggers PUT /viewed then priority enqueue)
    await user.click(screen.getByRole('button', { name: 'Expand src/file-007.ts' }));
    await waitFor(() => expect(putViewedCalls).toBe(1));

    // Free one slot: file-007 (priority) must dispatch BEFORE queued visibility files (004..006)
    await act(async () => {
      pending.get('src/file-000.ts')!.resolve(jsonResponse(makeFileContent(files[0])));
      await Promise.resolve();
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(5));
    expect(requestedPaths[4]).toBe('src/file-007.ts');

    // While 4 slots are busy (001, 002, 003, 007), collapse then expand file-006 (which was queued).
    // Expanding re-enqueues it at priority ahead of 004 and 005 without duplicating requests.
    await user.click(screen.getByRole('button', { name: 'Collapse src/file-006.ts' }));
    await user.click(await screen.findByRole('button', { name: 'Expand src/file-006.ts' }));
    await waitFor(() => expect(putViewedCalls).toBe(3));

    // Resolve remaining in-flight requests so all queued files drain
    await act(async () => {
      pending.get('src/file-001.ts')!.resolve(jsonResponse(makeFileContent(files[1])));
      await Promise.resolve();
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(6));
    expect(requestedPaths[5]).toBe('src/file-006.ts');

    for (const path of ['src/file-002.ts', 'src/file-003.ts', 'src/file-007.ts', 'src/file-006.ts', 'src/file-004.ts', 'src/file-005.ts']) {
      await waitFor(() => expect(pending.has(path)).toBe(true));
      await act(async () => {
        const idx = Number(path.slice(-6, -3));
        pending.get(path)!.resolve(jsonResponse(makeFileContent(files[idx])));
        await Promise.resolve();
      });
    }

    await waitFor(() => expect(requestedPaths).toHaveLength(8));
    // Every file fetched exactly once
    expect(new Set(requestedPaths).size).toBe(8);
  });

  it('prioritizes Retry on a failed file ahead of queued visibility reads', async () => {
    const files = makeFiles(7);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending = new Map<string, DeferredFileRequest>();
    const requestedPaths: string[] = [];
    let failFile0First = true;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-retry',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          if (path === 'src/file-000.ts' && failFile0First) {
            failFile0First = false;
            return jsonResponse({ error: 'backend_error', message: 'Temporary file failure' }, 500);
          }
          return new Promise<Response>((resolve, reject) => {
            pending.set(path, {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            });
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    await screen.findByLabelText('Diff for src/file-006.ts');

    const observer = await ControlledIntersectionObserver.waitForLatest();
    // Observe file-000 first so it fails with 500
    await act(async () => {
      observer.emitPaths([{ path: 'src/file-000.ts', isIntersecting: true }]);
    });

    const file0Card = screen.getByLabelText('Diff for src/file-000.ts');
    expect(await within(file0Card).findByText('Temporary file failure')).toBeInTheDocument();

    // Fill all 4 slots (001..004) and queue 005..006
    await act(async () => {
      observer.emitPaths([
        { path: 'src/file-001.ts', isIntersecting: true },
        { path: 'src/file-002.ts', isIntersecting: true },
        { path: 'src/file-003.ts', isIntersecting: true },
        { path: 'src/file-004.ts', isIntersecting: true },
        { path: 'src/file-005.ts', isIntersecting: true },
        { path: 'src/file-006.ts', isIntersecting: true },
      ]);
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(5));

    // Click Retry on failed file-000 while slots 001..004 are busy
    await user.click(within(file0Card).getByRole('button', { name: 'Retry' }));

    // Resolve one busy slot; Retry for file-000 must jump ahead of queued 005/006
    await act(async () => {
      pending.get('src/file-001.ts')!.resolve(jsonResponse(makeFileContent(files[1])));
      await Promise.resolve();
    });

    await waitFor(() => expect(requestedPaths).toHaveLength(6));
    expect(requestedPaths[5]).toBe('src/file-000.ts');

    // Resolve file-000 retry and verify error clears
    await act(async () => {
      pending.get('src/file-000.ts')!.resolve(jsonResponse(makeFileContent(files[0])));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(within(file0Card).queryByText('Temporary file failure')).not.toBeInTheDocument();
    });
  });

  it('drops queued cards that leave the viewport before dispatch and re-enqueues them when visible again', async () => {
    const files = makeFiles(6);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending = new Map<string, DeferredFileRequest>();
    const requestedPaths: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-leave',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          return new Promise<Response>((resolve, reject) => {
            pending.set(path, {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            });
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await screen.findByLabelText('Diff for src/file-005.ts');

    const observer = await ControlledIntersectionObserver.waitForLatest();
    // 000..003 fill slots, 004 and 005 are queued
    await act(async () => {
      observer.emitPaths(
        Array.from({ length: 6 }, (_, idx) => ({
          path: `src/file-${String(idx).padStart(3, '0')}.ts`,
          isIntersecting: true,
        })),
      );
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(4));

    // file-004 leaves viewport before dispatch
    await act(async () => {
      observer.emitPaths([{ path: 'src/file-004.ts', isIntersecting: false }]);
    });

    // Drain 000..003 and 005
    for (const idx of [0, 1, 2, 3, 5]) {
      const path = `src/file-${String(idx).padStart(3, '0')}.ts`;
      await waitFor(() => expect(pending.has(path)).toBe(true));
      await act(async () => {
        pending.get(path)!.resolve(jsonResponse(makeFileContent(files[idx])));
        await Promise.resolve();
      });
    }

    await flushMicrotasks();
    expect(requestedPaths).not.toContain('src/file-004.ts');
    expect(requestedPaths).toHaveLength(5);

    // file-004 scrolls back into viewport -> now fetched
    await act(async () => {
      observer.emitPaths([{ path: 'src/file-004.ts', isIntersecting: true }]);
    });
    await waitFor(() => expect(requestedPaths).toContain('src/file-004.ts'));
    await act(async () => {
      pending.get('src/file-004.ts')!.resolve(jsonResponse(makeFileContent(files[4])));
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(6);
  });

  it('clears queue, aborts in-flight reads, and ignores stale responses on comparison switch including shared file keys', async () => {
    const headShaA = '1'.repeat(40);
    const headShaB = '2'.repeat(40);
    const genA = 'a'.repeat(32);
    const genB = 'b'.repeat(32);
    const sharedFile: FileEntry = {
      status: 'M',
      old_path: 'src/shared.ts',
      new_path: 'src/shared.ts',
      old_id: '9'.repeat(40),
      new_id: '8'.repeat(40),
      old_mode: '100644',
      new_mode: '100644',
      additions: 1,
      deletions: 1,
      binary: false,
      large: false,
    };
    const filesA = [sharedFile, ...makeFiles(5, 'compA/file')];
    const filesB = [sharedFile, ...makeFiles(4, 'compB/file')];
    const compA = makeComparison(filesA, makeReview(1, genA, headShaA));
    const compB = makeComparison(filesB, makeReview(1, genB, headShaB));

    const pendingA = new Map<string, DeferredFileRequest>();
    const pendingB = new Map<string, DeferredFileRequest>();
    const requestedA: string[] = [];
    const requestedB: string[] = [];

    window.history.replaceState(null, '', '/review/owner/repo/compare/main...comp-a');

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-switch',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(url.includes('comp-b') ? compB : compA);
        }
        if (url.includes('/viewed')) {
          const isB = url.includes(headShaB);
          return jsonResponse({
            revision: 0,
            viewed: { generation: isB ? genB : genA, github_user_id: 7, files: {} },
            review: isB ? (compB.review ?? undefined) : (compA.review ?? undefined),
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { snapshot: { head_sha: string }; file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          if (payload.snapshot.head_sha === headShaA) {
            requestedA.push(path);
            return new Promise<Response>((resolve, reject) => {
              pendingA.set(path, {
                path,
                signal: init?.signal ?? undefined,
                settled: false,
                resolve,
                reject,
              });
            });
          }
          requestedB.push(path);
          return new Promise<Response>((resolve, reject) => {
            pendingB.set(path, {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            });
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await screen.findByLabelText('Diff for compA/file-004.ts');

    const observerA = await ControlledIntersectionObserver.waitForLatest(1);
    await act(async () => {
      observerA.emitPaths(
        filesA.map((file) => ({ path: file.new_path!, isIntersecting: true })),
      );
    });
    await waitFor(() => expect(requestedA).toHaveLength(4));
    expect(requestedA).toContain('src/shared.ts');

    // Switch to comparison B while 4 reads (including src/shared.ts) are in flight and 2 are queued in A
    await act(async () => {
      window.history.pushState(null, '', '/review/owner/repo/compare/main...comp-b');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });

    await screen.findByLabelText('Diff for compB/file-003.ts');
    for (const req of pendingA.values()) {
      expect(req.signal?.aborted).toBe(true);
    }
    expect(requestedA).toHaveLength(4);

    // Emit visibility for all 5 files in B: 4 slots fill (src/shared.ts + compB/file-000..002), compB/file-003 queued
    const observerB = await ControlledIntersectionObserver.waitForLatest(2);
    await act(async () => {
      observerB.emitPaths(
        filesB.map((file) => ({ path: file.new_path!, isIntersecting: true })),
      );
    });
    await waitFor(() => expect(requestedB).toHaveLength(4));
    expect(requestedB).toEqual([
      'src/shared.ts',
      'compB/file-000.ts',
      'compB/file-001.ts',
      'compB/file-002.ts',
    ]);

    // Resolve stale A response for src/shared.ts (with oversized diff marker) BEFORE B's src/shared.ts resolves.
    // Must not render stale A payload, must not clear B's loading state, and batchId fence must keep B's slot occupied.
    const oversized = 'x'.repeat(300_000);
    await act(async () => {
      pendingA.get('src/shared.ts')!.resolve(
        jsonResponse({
          file: sharedFile,
          old_content: oversized,
          new_content: `${oversized}staleA`,
          patch: null,
          placeholder: null,
        } satisfies FileContent),
      );
      await Promise.resolve();
    });

    const sharedCardB = screen.getByLabelText('Diff for src/shared.ts');
    expect(within(sharedCardB).queryByText(/Diff preview unavailable/i)).not.toBeInTheDocument();
    expect(within(sharedCardB).getByRole('status')).toHaveTextContent('Loading file diff...');
    expect(requestedA).toHaveLength(4);
    expect(requestedB).toHaveLength(4);

    // Resolving B's src/shared.ts clears loading without stale error and frees the slot for compB/file-003.ts
    await act(async () => {
      pendingB.get('src/shared.ts')!.resolve(jsonResponse(makeFileContent(sharedFile, 'compB')));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(within(sharedCardB).queryByText('Loading file diff...')).not.toBeInTheDocument();
    });
    expect(within(sharedCardB).queryByText(/Diff preview unavailable/i)).not.toBeInTheDocument();
    await waitFor(() => expect(requestedB).toHaveLength(5));
    expect(requestedB[4]).toBe('compB/file-003.ts');

    for (const path of ['compB/file-000.ts', 'compB/file-001.ts', 'compB/file-002.ts', 'compB/file-003.ts']) {
      await act(async () => {
        pendingB.get(path)!.resolve(jsonResponse(makeFileContent(filesB.find((f) => f.new_path === path)!, 'compB')));
        await Promise.resolve();
      });
    }
  });

  it('aborts sibling in-flight reads on file 429, blocks new dispatch during cooldown, and resumes unfailed visible cards afterward', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-12T10:00:00Z'));

    const files = makeFiles(6);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending = new Map<string, DeferredFileRequest>();
    const requestedPaths: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-429-file',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          return new Promise<Response>((resolve, reject) => {
            const req: DeferredFileRequest = {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            };
            init?.signal?.addEventListener(
              'abort',
              () => {
                if (!req.settled) {
                  req.settled = true;
                  reject(new DOMException('Aborted', 'AbortError'));
                }
              },
              { once: true },
            );
            pending.set(path, req);
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(
      () =>
        ControlledIntersectionObserver.instances.length >= 1 &&
        screen.queryByLabelText('Diff for src/file-005.ts') !== null,
    );

    const observer = ControlledIntersectionObserver.latest();
    await act(async () => {
      observer.emitPaths([
        { path: 'src/file-000.ts', isIntersecting: true },
        { path: 'src/file-001.ts', isIntersecting: true },
        { path: 'src/file-002.ts', isIntersecting: true },
        { path: 'src/file-003.ts', isIntersecting: true },
        { path: 'src/file-004.ts', isIntersecting: true },
      ]);
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(4);

    // File 000 hits 429 while 001..003 are in flight and 004 is queued
    await act(async () => {
      pending.get('src/file-000.ts')!.settled = true;
      pending.get('src/file-000.ts')!.resolve(
        new Response(
          JSON.stringify({
            error: 'github_rate_limited',
            message: 'File fetch rate limited',
            retry_after_seconds: 5,
          }),
          {
            status: 429,
            headers: {
              'content-type': 'application/json',
              'Retry-After': '5',
            },
          },
        ),
      );
      await Promise.resolve();
      await Promise.resolve();
    });

    // Sibling reads 001..003 are aborted and cooldown blocks 004 + new visibility events
    const file0Card = screen.getByLabelText('Diff for src/file-000.ts');
    expect(pending.get('src/file-001.ts')!.signal?.aborted).toBe(true);
    expect(pending.get('src/file-002.ts')!.signal?.aborted).toBe(true);
    expect(pending.get('src/file-003.ts')!.signal?.aborted).toBe(true);
    expect(within(file0Card).getByText('File fetch rate limited')).toBeInTheDocument();
    expect(screen.getByText(/wait 5s before explicitly retrying/i)).toBeInTheDocument();
    const file4Card = screen.getByLabelText('Diff for src/file-004.ts');
    const file4Status = within(file4Card).getByRole('status');
    expect(file4Status).toHaveTextContent('Paused during rate-limit cooldown.');
    expect(file4Status).toHaveAttribute('aria-live', 'off');
    expect(requestedPaths).toHaveLength(4);

    await act(async () => {
      observer.emitPaths([{ path: 'src/file-005.ts', isIntersecting: true }]);
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(4);

    // Advance past the 5s cooldown -> queued visible cards without errors (004, 005)
    // resume automatically, while aborted/429'd cards (000..003) keep explicit Retry errors.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_100);
    });

    const resumed = requestedPaths.slice(4);
    expect(resumed).toHaveLength(2);
    expect(new Set(resumed)).toEqual(new Set(['src/file-004.ts', 'src/file-005.ts']));
    expect(within(file0Card).getByText('File fetch rate limited')).toBeInTheDocument();
    expect(
      within(screen.getByLabelText('Diff for src/file-001.ts')).getByText(
        'GitHub rate limit reached; wait before explicitly retrying',
      ),
    ).toBeInTheDocument();

    // Resolve resumed requests cleanly
    await act(async () => {
      pending.get('src/file-004.ts')!.resolve(jsonResponse(makeFileContent(files[4])));
      pending.get('src/file-005.ts')!.resolve(jsonResponse(makeFileContent(files[5])));
      await Promise.resolve();
    });

    // Click Retry on failed file-000 after cooldown -> succeeds
    await act(async () => {
      fireEvent.click(within(file0Card).getByRole('button', { name: 'Retry' }));
      await Promise.resolve();
    });
    expect(requestedPaths.filter((p) => p === 'src/file-000.ts')).toHaveLength(2);
    await act(async () => {
      pending.get('src/file-000.ts')!.resolve(jsonResponse(makeFileContent(files[0])));
      await Promise.resolve();
    });
    expect(within(file0Card).queryByText('File fetch rate limited')).not.toBeInTheDocument();
  });

  it('keeps a Retry queued behind busy slots across a file 429 and sends it when the cooldown ends', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-12T10:00:00Z'));

    const files = makeFiles(6);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending = new Map<string, DeferredFileRequest>();
    const requestedPaths: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-429-queued-retry',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          return new Promise<Response>((resolve, reject) => {
            const req: DeferredFileRequest = {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            };
            init?.signal?.addEventListener(
              'abort',
              () => {
                if (!req.settled) {
                  req.settled = true;
                  reject(new DOMException('Aborted', 'AbortError'));
                }
              },
              { once: true },
            );
            pending.set(path, req);
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(
      () =>
        ControlledIntersectionObserver.instances.length >= 1 &&
        screen.queryByLabelText('Diff for src/file-005.ts') !== null,
    );

    const observer = ControlledIntersectionObserver.latest();
    await act(async () => {
      observer.emitPaths([
        { path: 'src/file-000.ts', isIntersecting: true },
        { path: 'src/file-001.ts', isIntersecting: true },
        { path: 'src/file-002.ts', isIntersecting: true },
        { path: 'src/file-003.ts', isIntersecting: true },
        { path: 'src/file-004.ts', isIntersecting: true },
      ]);
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(4);

    // File 000 fails with a 500; its slot goes to queued 004, so all four slots stay busy.
    await act(async () => {
      pending.get('src/file-000.ts')!.settled = true;
      pending
        .get('src/file-000.ts')!
        .resolve(jsonResponse({ error: 'internal', message: 'File read failed' }, 500));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(requestedPaths).toEqual([
      'src/file-000.ts',
      'src/file-001.ts',
      'src/file-002.ts',
      'src/file-003.ts',
      'src/file-004.ts',
    ]);

    // Retry waits in the priority queue behind the busy slots.
    const file0Card = screen.getByLabelText('Diff for src/file-000.ts');
    await act(async () => {
      fireEvent.click(within(file0Card).getByRole('button', { name: 'Retry' }));
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(5);

    // An in-flight read hits a 429 before the Retry gets a slot.
    await act(async () => {
      pending.get('src/file-001.ts')!.settled = true;
      pending.get('src/file-001.ts')!.resolve(
        new Response(
          JSON.stringify({
            error: 'github_rate_limited',
            message: 'File fetch rate limited',
            retry_after_seconds: 5,
          }),
          {
            status: 429,
            headers: { 'content-type': 'application/json', 'Retry-After': '5' },
          },
        ),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(5);

    // The queued Retry survives the cooldown and is sent when it ends.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_100);
    });
    expect(requestedPaths.slice(5)).toEqual(['src/file-000.ts']);
    await act(async () => {
      pending.get('src/file-000.ts')!.resolve(jsonResponse(makeFileContent(files[0])));
      await Promise.resolve();
    });
    expect(within(file0Card).queryByText('File read failed')).not.toBeInTheDocument();
  });

  it('detaches old snapshot synchronously on bumpReadEpoch so visibility and priority events before commit do not fetch old files', async () => {
    const files = makeFiles(3);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const requestedPaths: string[] = [];
    let compareCall = 0;
    let viewedCall = 0;
    let resolveReloadCompare!: (resp: Response) => void;

    // Only file-002 starts visible; file-000 stays unloaded so we can fire a priority jump right after bumpReadEpoch.
    ControlledIntersectionObserver.initialVisiblePaths = new Set(['src/file-002.ts']);

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-detach',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          compareCall += 1;
          if (compareCall === 1) {
            return jsonResponse(comparison);
          }
          return new Promise<Response>((resolve) => {
            resolveReloadCompare = resolve;
          });
        }
        if (url.includes('/viewed')) {
          viewedCall += 1;
          if (viewedCall === 1) {
            return jsonResponse({ error: 'backend_error', message: 'Temporary viewed error' }, 500);
          }
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          requestedPaths.push(payload.file.new_path ?? payload.file.old_path ?? '');
          return jsonResponse(makeFileContent(payload.file));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await screen.findByLabelText('Diff for src/file-002.ts');
    // Even after initial getViewed fails with 500, catch recovery settles viewedSettledRef so visible file-002 fetches.
    await waitFor(() => {
      expect(requestedPaths).toEqual(['src/file-002.ts']);
    });

    const reloadBtn = await screen.findByRole('button', { name: 'Reload comparison' });
    const fileTree = screen.getByLabelText('Changed files');
    const file0TreeButton = within(fileTree).getByRole('button', { name: /src\/file-000\.ts/i });
    const observer = await ControlledIntersectionObserver.waitForLatest();

    // Trigger Reload comparison (calls bumpReadEpoch -> detachSnapshot), then immediately emit both
    // visibility and a priority FileTree click synchronously before passive effects flush.
    await act(async () => {
      fireEvent.click(reloadBtn);
      observer.emitPaths([{ path: 'src/file-000.ts', isIntersecting: true }]);
      fireEvent.click(file0TreeButton);
    });
    expect(requestedPaths).toEqual(['src/file-002.ts']);

    // Resolve the reloaded comparison -> new comparison fetches visible file-002 (and file-000 once intersecting)
    await act(async () => {
      resolveReloadCompare(jsonResponse(comparison));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(requestedPaths.filter((p) => p === 'src/file-002.ts')).toHaveLength(2);
    });
    const nextObserver = await ControlledIntersectionObserver.waitForLatest();
    await act(async () => {
      nextObserver.emitPaths([{ path: 'src/file-000.ts', isIntersecting: true }]);
    });
    await waitFor(() => {
      expect(requestedPaths).toContain('src/file-000.ts');
    });
  });

  it('times out stalled getFile requests after FILE_FETCH_TIMEOUT_MS, frees slots, and allows Retry', async () => {
    vi.useFakeTimers();
    const files = makeFiles(6);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const requestedPaths: string[] = [];
    const pending = new Map<string, DeferredFileRequest>();
    let stallFirstFour = true;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-timeout',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          if (stallFirstFour && Number(path.slice(-6, -3)) < 4) {
            return new Promise<Response>((resolve, reject) => {
              const req: DeferredFileRequest = {
                path,
                signal: init?.signal ?? undefined,
                settled: false,
                resolve,
                reject,
              };
              init?.signal?.addEventListener(
                'abort',
                () => {
                  if (!req.settled) {
                    req.settled = true;
                    reject(new DOMException('Aborted', 'AbortError'));
                  }
                },
                { once: true },
              );
              pending.set(path, req);
            });
          }
          return new Promise<Response>((resolve, reject) => {
            pending.set(path, {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            });
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(
      () =>
        ControlledIntersectionObserver.instances.length >= 1 &&
        screen.queryByLabelText('Diff for src/file-005.ts') !== null,
    );

    const observer = ControlledIntersectionObserver.latest();
    await act(async () => {
      observer.emitPaths(
        files.map((file) => ({ path: file.new_path!, isIntersecting: true })),
      );
      await Promise.resolve();
    });
    expect(requestedPaths).toHaveLength(4);

    // Advance past per-request timeout -> 000..003 abort with retryable timeout error and free slots for 004..005
    await act(async () => {
      await vi.advanceTimersByTimeAsync(FILE_FETCH_TIMEOUT_MS + 50);
    });

    for (let idx = 0; idx < 4; idx += 1) {
      const card = screen.getByLabelText(`Diff for src/file-${String(idx).padStart(3, '0')}.ts`);
      expect(
        within(card).getByText('Timed out loading file diff. Click Retry to try again.'),
      ).toBeInTheDocument();
      expect(within(card).getByRole('button', { name: 'Retry' })).toBeInTheDocument();
    }
    expect(requestedPaths).toEqual([
      'src/file-000.ts',
      'src/file-001.ts',
      'src/file-002.ts',
      'src/file-003.ts',
      'src/file-004.ts',
      'src/file-005.ts',
    ]);

    // Resolve 004..005, then Retry file-000 -> succeeds
    await act(async () => {
      pending.get('src/file-004.ts')!.resolve(jsonResponse(makeFileContent(files[4])));
      pending.get('src/file-005.ts')!.resolve(jsonResponse(makeFileContent(files[5])));
      await Promise.resolve();
    });

    stallFirstFour = false;
    const file0Card = screen.getByLabelText('Diff for src/file-000.ts');
    await act(async () => {
      fireEvent.click(within(file0Card).getByRole('button', { name: 'Retry' }));
      await Promise.resolve();
    });
    expect(requestedPaths.filter((p) => p === 'src/file-000.ts')).toHaveLength(2);
    await act(async () => {
      pending.get('src/file-000.ts')!.resolve(jsonResponse(makeFileContent(files[0])));
      await Promise.resolve();
    });
    expect(
      within(file0Card).queryByText('Timed out loading file diff. Click Retry to try again.'),
    ).not.toBeInTheDocument();
  });

  it('defers visibility file fetches until initial getViewed settles', async () => {
    // file-004 never scrolls into view, so it stays unloaded once viewed state settles.
    const files = makeFiles(5);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const requestedPaths: string[] = [];
    let resolveInitialViewed!: (resp: Response) => void;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-viewed-gate',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return new Promise<Response>((resolve) => {
            resolveInitialViewed = resolve;
          });
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          requestedPaths.push(payload.file.new_path ?? payload.file.old_path ?? '');
          return jsonResponse(makeFileContent(payload.file));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await screen.findByLabelText('Diff for src/file-003.ts');

    const observer = await ControlledIntersectionObserver.waitForLatest();
    await act(async () => {
      observer.emitPaths(
        files.slice(0, 4).map((file) => ({ path: file.new_path!, isIntersecting: true })),
      );
    });
    await flushMicrotasks();
    // No /api/file fetches while initial getViewed is still pending
    expect(requestedPaths).toEqual([]);

    // A stalled viewed read must not strand the cards: each offers an explicit load.
    const file2Card = screen.getByLabelText('Diff for src/file-002.ts');
    expect(
      within(file2Card).getByText('Waiting for viewed state before loading.'),
    ).toBeInTheDocument();
    expect(within(file2Card).queryByText('Loading file diff...')).not.toBeInTheDocument();
    await act(async () => {
      fireEvent.click(within(file2Card).getByRole('button', { name: 'Load diff' }));
    });
    await waitFor(() => expect(requestedPaths).toEqual(['src/file-002.ts']));
    await waitFor(() =>
      expect(within(file2Card).queryByRole('button', { name: 'Load diff' })).not.toBeInTheDocument(),
    );

    // Resolve getViewed with file-000 collapsed -> only 001..003 fetch
    await act(async () => {
      resolveInitialViewed(
        jsonResponse({
          revision: 1,
          viewed: {
            generation,
            github_user_id: 7,
            files: {
              'src/file-000.ts': {
                base_sha: baseSha,
                merge_base_sha: mergeBaseSha,
                path: 'src/file-000.ts',
                old_id: files[0].old_id,
                new_id: files[0].new_id,
                viewed: true,
                collapsed: true,
              },
            },
          },
          review,
        } satisfies ViewedVersion),
      );
      await Promise.resolve();
    });

    await waitFor(() => expect(requestedPaths).toHaveLength(3));
    expect(requestedPaths).toEqual(['src/file-002.ts', 'src/file-001.ts', 'src/file-003.ts']);
    // Once viewed state settles, an unloaded off-screen card drops the manual load.
    const file4Card = screen.getByLabelText('Diff for src/file-004.ts');
    expect(within(file4Card).queryByRole('button', { name: 'Load diff' })).not.toBeInTheDocument();
    expect(
      within(file4Card).queryByText('Waiting for viewed state before loading.'),
    ).not.toBeInTheDocument();
  });

  it('priority-enqueues FileTree jump target ahead of queued visibility reads, skips collapsed tree jumps, and shows loading status on queued expanded cards', async () => {
    const files = makeFiles(9);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pending = new Map<string, DeferredFileRequest>();
    const requestedPaths: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-jump',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: {
              generation,
              github_user_id: 7,
              files: {
                'src/file-008.ts': {
                  base_sha: baseSha,
                  merge_base_sha: mergeBaseSha,
                  path: 'src/file-008.ts',
                  old_id: files[8].old_id,
                  new_id: files[8].new_id,
                  viewed: true,
                  collapsed: true,
                },
              },
            },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          return new Promise<Response>((resolve, reject) => {
            pending.set(path, {
              path,
              signal: init?.signal ?? undefined,
              settled: false,
              resolve,
              reject,
            });
          });
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    const user = userEvent.setup();
    render(<App />);
    await screen.findByLabelText('Diff for src/file-008.ts');

    const observer = await ControlledIntersectionObserver.waitForLatest();
    // Fill 4 slots (000..003) and queue 004..006
    await act(async () => {
      observer.emitPaths(
        Array.from({ length: 7 }, (_, idx) => ({
          path: `src/file-${String(idx).padStart(3, '0')}.ts`,
          isIntersecting: true,
        })),
      );
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(4));

    // Queued expanded card 004 shows loading status instead of blank body
    const queuedCard4 = screen.getByLabelText('Diff for src/file-004.ts');
    expect(within(queuedCard4).getByRole('status')).toHaveTextContent('Loading file diff...');

    const fileTree = screen.getByLabelText('Changed files');
    // Jumping to collapsed file-008 must not enqueue a fetch
    await user.click(within(fileTree).getByRole('button', { name: /src\/file-008\.ts/i }));

    // Jump to distant uncollapsed src/file-007.ts in FileTree -> priority-enqueued ahead of 004..006
    await user.click(within(fileTree).getByRole('button', { name: /src\/file-007\.ts/i }));

    await act(async () => {
      pending.get('src/file-000.ts')!.resolve(jsonResponse(makeFileContent(files[0])));
      await Promise.resolve();
    });
    await waitFor(() => expect(requestedPaths).toHaveLength(5));
    expect(requestedPaths[4]).toBe('src/file-007.ts');

    for (const idx of [1, 2, 3, 7, 4, 5, 6]) {
      const path = `src/file-${String(idx).padStart(3, '0')}.ts`;
      await waitFor(() => expect(pending.has(path)).toBe(true));
      await act(async () => {
        pending.get(path)!.resolve(jsonResponse(makeFileContent(files[idx])));
        await Promise.resolve();
      });
    }
    expect(requestedPaths).toHaveLength(8);
    expect(requestedPaths).not.toContain('src/file-008.ts');
  });

  it('treats a 429 whose JSON body read is aborted by FILE_FETCH_TIMEOUT_MS as rate-limited and starts cooldown', async () => {
    vi.useFakeTimers();
    const files = makeFiles(2);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const pendingSignals = new Map<string, AbortSignal | undefined>();

    ControlledIntersectionObserver.initialVisiblePaths = new Set([
      'src/file-000.ts',
      'src/file-001.ts',
    ]);

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-429-timeout',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          pendingSignals.set(path, init?.signal ?? undefined);
          if (path === 'src/file-000.ts') {
            return {
              ok: false,
              status: 429,
              type: 'basic',
              headers: new Headers({
                'content-type': 'application/json',
                'Retry-After': '5',
              }),
              json: () =>
                new Promise<unknown>((_resolve, reject) => {
                  init?.signal?.addEventListener(
                    'abort',
                    () => reject(new DOMException('Aborted', 'AbortError')),
                    { once: true },
                  );
                }),
            } as unknown as Response;
          }
          return new Promise<Response>((_resolve, reject) => {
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
    await settleFakeTimersUntil(() => pendingSignals.size === 2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(FILE_FETCH_TIMEOUT_MS + 50);
    });

    const file0Card = screen.getByLabelText('Diff for src/file-000.ts');
    expect(
      within(file0Card).getByText('GitHub rate limit reached; wait before explicitly retrying'),
    ).toBeInTheDocument();
    expect(
      within(file0Card).queryByText('Timed out loading file diff. Click Retry to try again.'),
    ).not.toBeInTheDocument();
    expect(screen.getByText(/wait 5s before explicitly retrying/i)).toBeInTheDocument();
    expect(pendingSignals.get('src/file-001.ts')?.aborted).toBe(true);
  });

  it('recovers visibility fetching after cooldown when a tree-click 429 occurs while initial getViewed is pending and getViewed then fails with 500', async () => {
    vi.useFakeTimers();
    const files = makeFiles(4);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    const requestedPaths: string[] = [];
    let resolveInitialViewed!: (resp: Response) => void;

    ControlledIntersectionObserver.initialVisiblePaths = new Set([
      'src/file-000.ts',
      'src/file-001.ts',
    ]);

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-tree-429-viewed-500',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return new Promise<Response>((resolve) => {
            resolveInitialViewed = resolve;
          });
        }
        if (url.endsWith('/review/api/file')) {
          const payload = JSON.parse(String(init?.body)) as { file: FileEntry };
          const path = payload.file.new_path ?? payload.file.old_path ?? '';
          requestedPaths.push(path);
          if (path === 'src/file-002.ts') {
            return new Response(
              JSON.stringify({
                error: 'github_rate_limited',
                message: 'Tree jump rate limited',
                retry_after_seconds: 5,
              }),
              {
                status: 429,
                headers: {
                  'content-type': 'application/json',
                  'Retry-After': '5',
                },
              },
            );
          }
          return jsonResponse(makeFileContent(payload.file));
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(
      () =>
        ControlledIntersectionObserver.instances.length >= 1 &&
        typeof resolveInitialViewed === 'function' &&
        screen.queryByLabelText('Changed files') !== null,
    );
    expect(requestedPaths).toEqual([]);

    // User jumps to file-002 in FileTree while getViewed is pending -> 429 starts cooldown
    const fileTree = screen.getByLabelText('Changed files');
    await act(async () => {
      fireEvent.click(within(fileTree).getByRole('button', { name: /src\/file-002\.ts/i }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(requestedPaths).toEqual(['src/file-002.ts']);
    expect(screen.getByText(/wait 5s before explicitly retrying/i)).toBeInTheDocument();

    // Initial getViewed now fails with 500 while cooldown is active
    await act(async () => {
      resolveInitialViewed(
        jsonResponse({ error: 'backend_error', message: 'Viewed fetch failed' }, 500),
      );
      await Promise.resolve();
      await Promise.resolve();
    });

    // Advance past cooldown -> visible unfailed cards (000, 001) must now fetch and not stay stuck loading
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_100);
      await Promise.resolve();
    });

    await settleFakeTimersUntil(() => requestedPaths.length === 3);
    expect(new Set(requestedPaths.slice(1))).toEqual(
      new Set(['src/file-000.ts', 'src/file-001.ts']),
    );
  });

  it('commits fulfilled getFile content when the timeout timer fires while response body finishes', async () => {
    vi.useFakeTimers();
    const files = makeFiles(1);
    const review = makeReview(1);
    const comparison = makeComparison(files, review);
    let resolveJson!: (value: FileContent) => void;
    let fileSignal: AbortSignal | undefined;

    ControlledIntersectionObserver.initialVisiblePaths = new Set(['src/file-000.ts']);

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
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
            csrf_token: 'csrf-timeout-race',
            expires_at: '2026-12-18T00:00:00Z',
          });
        }
        if (url.includes('/review/api/compare')) {
          return jsonResponse(comparison);
        }
        if (url.includes('/viewed')) {
          return jsonResponse({
            revision: 0,
            viewed: { generation, github_user_id: 7, files: {} },
            review,
          } satisfies ViewedVersion);
        }
        if (url.endsWith('/review/api/file')) {
          fileSignal = init?.signal ?? undefined;
          return {
            ok: true,
            status: 200,
            type: 'basic',
            headers: new Headers({ 'content-type': 'application/json' }),
            json: () =>
              new Promise<FileContent>((resolve) => {
                resolveJson = resolve;
              }),
          } as unknown as Response;
        }
        return jsonResponse({ error: 'unexpected', message: url }, 500);
      }),
    );

    render(<App />);
    await settleFakeTimersUntil(() => typeof resolveJson === 'function');

    // Timeout timer fires just before the already-received JSON body resolves
    await act(async () => {
      await vi.advanceTimersByTimeAsync(FILE_FETCH_TIMEOUT_MS + 10);
      // The deadline really fired before the body resolved.
      expect(fileSignal?.aborted).toBe(true);
      resolveJson(makeFileContent(files[0], 'race-ok'));
      await Promise.resolve();
      await Promise.resolve();
    });

    const file0Card = screen.getByLabelText('Diff for src/file-000.ts');
    expect(within(file0Card).queryByText('Loading file diff...')).not.toBeInTheDocument();
    expect(
      within(file0Card).queryByText('Timed out loading file diff. Click Retry to try again.'),
    ).not.toBeInTheDocument();
    expect(file0Card.querySelector('diffs-container')).not.toBeNull();
  });
});

describe('FileFetchScheduler unit guarantees', () => {
  it('detachSnapshot stops enqueuePriority, updateVisibility, and stale in-flight completions from dispatching or leaking slots', async () => {
    const files = makeFiles(6);
    const snapshot1: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };
    const snapshot2: Snapshot = {
      ...snapshot1,
      head_sha: 'e'.repeat(40),
    };

    const started: Array<{ snapshot: Snapshot; path: string; signal: AbortSignal }> = [];
    const deferred: Array<{ resolve: () => void }> = [];

    const scheduler = new FileFetchScheduler(
      {
        canDispatch: () => true,
        isEligible: () => true,
        startFetch: (snapshot, file, signal) => {
          started.push({
            snapshot,
            path: file.new_path ?? file.old_path ?? '',
            signal,
          });
          return new Promise<void>((resolve) => {
            deferred.push({ resolve });
          });
        },
      },
      2,
    );

    scheduler.setComparisonContext({ snapshot: snapshot1, files });
    scheduler.updateVisibility(
      files.map((file) => ({ key: fileKey(file), visible: true })),
    );
    expect(started.map((item) => item.path)).toEqual(['src/file-000.ts', 'src/file-001.ts']);

    scheduler.detachSnapshot();
    expect(started[0].signal.aborted).toBe(true);
    expect(started[1].signal.aborted).toBe(true);

    // Neither priority nor visibility events against the detached snapshot may dispatch
    scheduler.enqueuePriority(snapshot1, files[5]);
    scheduler.updateVisibility([{ key: fileKey(files[4]), visible: true }]);
    expect(started).toHaveLength(2);

    // Settling the aborted in-flight promises must neither drain nor corrupt slots
    deferred[0].resolve();
    deferred[1].resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(started).toHaveLength(2);

    // Re-attaching a new snapshot leaves both slots available and dispatches visible files on snapshot2 without stale snapshot1 queue entries
    scheduler.setComparisonContext({ snapshot: snapshot2, files });
    expect(started.slice(2).map((item) => ({ sha: item.snapshot.head_sha, path: item.path }))).toEqual([
      { sha: snapshot2.head_sha, path: 'src/file-000.ts' },
      { sha: snapshot2.head_sha, path: 'src/file-001.ts' },
    ]);
  });

  it('abortForCooldown keeps queued priority retries and dispatches them before visibility work once dispatch resumes', async () => {
    const files = makeFiles(4);
    const snapshot: Snapshot = {
      repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
      source: 'github',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree: null,
    };
    let dispatchAllowed = true;
    const started: Array<{ path: string; signal: AbortSignal }> = [];
    const deferred: Array<() => void> = [];
    const scheduler = new FileFetchScheduler(
      {
        canDispatch: () => dispatchAllowed,
        isEligible: () => true,
        startFetch: (_snapshot, file, signal) => {
          started.push({ path: file.new_path ?? file.old_path ?? '', signal });
          return new Promise<void>((resolve) => {
            deferred.push(resolve);
          });
        },
      },
      1,
    );

    scheduler.setComparisonContext({ snapshot, files });
    scheduler.updateVisibility([
      { key: fileKey(files[0]), visible: true },
      { key: fileKey(files[1]), visible: true },
    ]);
    // A Retry queued behind the single busy slot.
    scheduler.enqueuePriority(snapshot, files[3]);
    expect(started.map((item) => item.path)).toEqual(['src/file-000.ts']);

    // The in-flight read hits a 429: abort it and block dispatch for the cooldown.
    dispatchAllowed = false;
    scheduler.abortForCooldown();
    expect(started[0].signal.aborted).toBe(true);
    deferred[0]();
    await Promise.resolve();
    await Promise.resolve();
    expect(started).toHaveLength(1);

    // Cooldown releases: the queued Retry goes first, then visible work resumes.
    dispatchAllowed = true;
    scheduler.syncEligibleVisible();
    expect(started.map((item) => item.path)).toEqual(['src/file-000.ts', 'src/file-003.ts']);
    expect(started[1].signal.aborted).toBe(false);
    deferred[1]();
    await Promise.resolve();
    await Promise.resolve();
    expect(started.map((item) => item.path)).toEqual([
      'src/file-000.ts',
      'src/file-003.ts',
      'src/file-000.ts',
    ]);
  });
});
