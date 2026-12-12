// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from 'vitest';
import {
  buildCompareUrl,
  extractRelativeHref,
  normalizeReturnTo,
  parseCompareRoute,
} from '../lib/routes.ts';
import {
  classifyComment,
  comparisonContextKey,
  getAuthorReadiness,
  isCommentSubmitted,
  isSameReviewTarget,
  makeCompareScopeKey,
  makeReviewScopeKey,
  matchViewedForFile,
  reviewTargetKey,
} from '../lib/reviewState.ts';
import { ReviewApiClient } from '../lib/api.ts';
import type {
  FileEntry,
  ReviewComment,
  ReviewDoc,
  Snapshot,
  ViewedState,
} from '../types.ts';

const baseSnapshot: Snapshot = {
  repo: { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' },
  source: 'github',
  base_sha: 'a'.repeat(40),
  head_sha: 'b'.repeat(40),
  merge_base_sha: 'c'.repeat(40),
  worktree: null,
};

const sampleFile: FileEntry = {
  status: 'M',
  old_path: 'src/app.ts',
  new_path: 'src/app.ts',
  old_id: '1'.repeat(40),
  new_id: '2'.repeat(40),
  old_mode: '100644',
  new_mode: '100644',
  additions: 3,
  deletions: 1,
  binary: false,
  large: false,
};

describe('routes under configured subpath', () => {
  it('parses slash branches and pinned query metadata under /review/', () => {
    const parsed = parseCompareRoute(
      '/review/owner/repo/compare/release%2Fv1...feature%2Fname',
      `?repo_id=42&merge_base_sha=${'c'.repeat(40)}&base_label=release%2Fv1&head_label=feature%2Fname`,
      'https://example.com/review/',
    );
    expect(parsed).toEqual({
      kind: 'compare',
      params: {
        owner: 'owner',
        repo: 'repo',
        base: 'release/v1',
        head: 'feature/name',
        repo_id: 42,
        merge_base_sha: 'c'.repeat(40),
        source: undefined,
        base_label: 'release/v1',
        head_label: 'feature/name',
        snapshot: undefined,
      },
    });
  });

  it('parses literal slash refs and single-ref compares under nested prefix', () => {
    const single = parseCompareRoute(
      '/nested/review/owner/repo/compare/feature/name',
      '',
      'https://example.com/nested/review/',
    );
    expect(single).toEqual({
      kind: 'compare',
      params: {
        owner: 'owner',
        repo: 'repo',
        base: undefined,
        head: 'feature/name',
        repo_id: undefined,
        merge_base_sha: undefined,
        source: undefined,
        base_label: undefined,
        head_label: undefined,
        snapshot: undefined,
      },
    });
  });

  it('normalizes trailing slash for base return_to and builds subpath compare URLs', () => {
    expect(normalizeReturnTo('/review', '', 'https://example.com/review/')).toBe('/review/');
    expect(
      normalizeReturnTo(
        '/review/owner/repo/compare/main...feature/name',
        '?repo_id=42',
        'https://example.com/review/',
      ),
    ).toBe('/review/owner/repo/compare/main...feature/name?repo_id=42');

    expect(
      buildCompareUrl('https://example.com/review/', {
        owner: 'owner',
        repo: 'repo',
        base: 'main',
        head: 'feature/name',
      }),
    ).toBe('/review/owner/repo/compare/main...feature%2Fname');

    expect(
      buildCompareUrl('https://example.com/review/', {
        owner: 'owner',
        repo: 'repo',
        head: 'WORKTREE',
        source: 'local',
      }),
    ).toBe('/review/owner/repo/compare/WORKTREE?source=local');
  });

  it('parses ?snapshot= query payloads, rejects malformed routes/snapshots, and extracts relative hrefs', () => {
    const encodedSnapshot = encodeURIComponent(JSON.stringify(baseSnapshot));
    const parsedSnapshot = parseCompareRoute(
      '/review/owner/repo/compare/main...feature/name',
      `?snapshot=${encodedSnapshot}`,
      'https://example.com/review/',
    );
    expect(parsedSnapshot).toEqual({
      kind: 'compare',
      params: {
        owner: 'owner',
        repo: 'repo',
        base: 'main',
        head: 'feature/name',
        repo_id: undefined,
        merge_base_sha: undefined,
        source: undefined,
        base_label: undefined,
        head_label: undefined,
        snapshot: baseSnapshot,
      },
    });

    expect(
      parseCompareRoute(
        '/review/owner/repo/compare/main...feature/name',
        '?snapshot=%7Bnot-json',
        'https://example.com/review/',
      ),
    ).toEqual({
      kind: 'invalid',
      message: 'Invalid snapshot query payload in compare URL.',
    });

    expect(
      parseCompareRoute(
        '/review/owner/repo/pulls/12',
        '',
        'https://example.com/review/',
      ),
    ).toEqual({
      kind: 'invalid',
      message: 'Unknown review route: /owner/repo/pulls/12',
    });

    expect(
      parseCompareRoute(
        '/review/owner/repo/compare/a...b...c',
        '',
        'https://example.com/review/',
      ),
    ).toEqual({
      kind: 'invalid',
      message: 'Compare specification may contain at most one "..." separator.',
    });

    expect(
      extractRelativeHref(
        'https://example.com/review/owner/repo/compare/main...head?repo_id=42',
        'https://example.com/review/',
      ),
    ).toBe('/review/owner/repo/compare/main...head?repo_id=42');
    expect(
      extractRelativeHref(
        'https://github.com/owner/repo/pull/7',
        'https://example.com/review/',
      ),
    ).toBe('https://github.com/owner/repo/pull/7');
  });
});

describe('viewed state and comment context classification', () => {
  it('resets viewed/collapse state when either old_id or new_id changes', () => {
    const viewedState: ViewedState = {
      generation: 'g'.repeat(32),
      github_user_id: 7,
      files: {
        k1: {
          base_sha: baseSnapshot.base_sha,
          merge_base_sha: baseSnapshot.merge_base_sha,
          path: 'src/app.ts',
          old_id: sampleFile.old_id,
          new_id: sampleFile.new_id,
          viewed: true,
          collapsed: true,
        },
      },
    };

    expect(matchViewedForFile(viewedState, baseSnapshot, sampleFile)).toEqual({
      viewed: true,
      collapsed: true,
      matched: true,
    });

    const changedNew = { ...sampleFile, new_id: `worktree:${'9'.repeat(40)}` };
    expect(matchViewedForFile(viewedState, baseSnapshot, changedNew)).toEqual({
      viewed: false,
      collapsed: false,
      matched: false,
    });

    const changedBase = { ...baseSnapshot, base_sha: 'd'.repeat(40) };
    expect(matchViewedForFile(viewedState, changedBase, sampleFile)).toEqual({
      viewed: false,
      collapsed: false,
      matched: false,
    });
  });

  it('marks other comparison contexts separately and checks side-specific outdated blobs', () => {
    const lineNewComment: ReviewComment = {
      id: 'c'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 1,
      version: 1,
      body: 'Check line',
      anchor: {
        snapshot: baseSnapshot,
        file: sampleFile,
        quote: {
          side: 'new',
          start: 1,
          end: 2,
          text: 'code\n',
          blob_id: sampleFile.new_id!,
        },
        url: 'https://example.com/review/owner/repo/compare/a...b',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    // Changing only old_id does NOT outdate a new-side line comment
    const oldChangedFile = { ...sampleFile, old_id: 'f'.repeat(40) };
    expect(classifyComment(lineNewComment, baseSnapshot, [oldChangedFile])).toMatchObject({
      sameContext: true,
      outdated: false,
    });

    // Changing new_id DOES outdate a new-side line comment
    const newChangedFile = { ...sampleFile, new_id: 'e'.repeat(40) };
    expect(classifyComment(lineNewComment, baseSnapshot, [newChangedFile])).toMatchObject({
      sameContext: true,
      outdated: true,
    });

    // Different base_sha marks sameContext false
    const otherBaseSnapshot = { ...baseSnapshot, base_sha: '9'.repeat(40) };
    expect(classifyComment(lineNewComment, otherBaseSnapshot, [sampleFile])).toMatchObject({
      sameContext: false,
      outdated: false,
    });

    // Whole-file comment compares both sides
    const fileComment: ReviewComment = {
      ...lineNewComment,
      anchor: { ...lineNewComment.anchor, quote: null },
    };
    expect(classifyComment(fileComment, baseSnapshot, [oldChangedFile])).toMatchObject({
      sameContext: true,
      outdated: true,
    });
  });

  it('tracks explicit readiness and submitted status accurately', () => {
    const c1: ReviewComment = {
      id: '1'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      content_version: 2,
      version: 3,
      body: 'Fix this',
      anchor: {
        snapshot: baseSnapshot,
        file: sampleFile,
        quote: null,
        url: 'https://example.com/review/...',
      },
      replies: [],
      completed: false,
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };
    const c2: ReviewComment = {
      ...c1,
      id: '2'.repeat(32),
      author: { kind: 'github', github_user_id: 8, login: 'bob' },
      content_version: 1,
    };
    const review: ReviewDoc = {
      repository: baseSnapshot.repo,
      target: { kind: 'commit', repo_id: 42, head_sha: baseSnapshot.head_sha },
      generation: 'a'.repeat(32),
      url: 'https://example.com/review/owner/repo/compare/a...b',
      comments: [c1, c2],
      reviewers: {
        '7': {
          author: { kind: 'github', github_user_id: 7, login: 'alice' },
          selected: [{ id: c1.id, content_version: 2 }],
        },
        '8': {
          author: { kind: 'github', github_user_id: 8, login: 'bob' },
          selected: [],
        },
      },
      created_at: '2026-12-11T00:00:00Z',
      updated_at: '2026-12-11T00:00:00Z',
    };

    expect(isCommentSubmitted(c1, review)).toBe(true);
    expect(isCommentSubmitted(c2, review)).toBe(false);

    const aliceSummary = getAuthorReadiness(
      review,
      { github_user_id: 7, login: 'alice' },
      new Set([c1.id]),
    );
    expect(aliceSummary.isReadyOnServer).toBe(true);
    expect(aliceSummary.matchesLocalSelection).toBe(true);

    const bobSummary = getAuthorReadiness(
      review,
      { github_user_id: 8, login: 'bob' },
      new Set(),
    );
    expect(bobSummary.isReadyOnServer).toBe(true);
    expect(bobSummary.serverSelected).toEqual([]);
    expect(bobSummary.matchesLocalSelection).toBe(true);
  });
});

describe('actor, target, and local_commit provenance isolation', () => {
  it('distinguishes commit, local_commit, and worktree targets in scope keys', () => {
    const pushedCommit = { kind: 'commit' as const, repo_id: 42, head_sha: baseSnapshot.head_sha };
    const localCommit = {
      kind: 'local_commit' as const,
      repo_id: 42,
      head_sha: baseSnapshot.head_sha,
    };
    const worktree = {
      kind: 'worktree' as const,
      repo_id: 42,
      head_sha: baseSnapshot.head_sha,
      mapping: 'local:map',
      fingerprint: 'f'.repeat(40),
    };

    expect(reviewTargetKey(pushedCommit)).not.toBe(reviewTargetKey(localCommit));
    expect(reviewTargetKey(localCommit)).not.toBe(reviewTargetKey(worktree));
    expect(isSameReviewTarget(pushedCommit, localCommit)).toBe(false);
    expect(isSameReviewTarget(localCommit, { ...localCommit })).toBe(true);

    const gen = 'g'.repeat(32);
    expect(makeReviewScopeKey(7, pushedCommit, gen)).not.toBe(
      makeReviewScopeKey(8, pushedCommit, gen),
    );
    expect(makeReviewScopeKey(7, pushedCommit, gen)).not.toBe(
      makeReviewScopeKey(7, localCommit, gen),
    );

    const localSnap: Snapshot = { ...baseSnapshot, source: 'local' };
    expect(comparisonContextKey(baseSnapshot)).not.toBe(comparisonContextKey(localSnap));
    expect(makeCompareScopeKey(7, localCommit, gen, localSnap)).not.toBe(
      makeCompareScopeKey(7, pushedCommit, gen, baseSnapshot),
    );
  });

  it('builds source=local review, viewed, mutation, and SSE URLs for local_commit targets only', () => {
    const client = new ReviewApiClient({
      public_base: 'http://localhost/review/',
      api_base: 'http://localhost/review/api/',
      auth_required: true,
    });
    const gen = 'g'.repeat(32);
    const localTarget = {
      kind: 'local_commit' as const,
      repo_id: 42,
      head_sha: baseSnapshot.head_sha,
    };
    const pushedTarget = {
      kind: 'commit' as const,
      repo_id: 42,
      head_sha: baseSnapshot.head_sha,
    };
    const worktreeTarget = {
      kind: 'worktree' as const,
      repo_id: 42,
      head_sha: baseSnapshot.head_sha,
      mapping: 'repo:work',
      fingerprint: 'e'.repeat(40),
    };

    const localEvents = new URL(client.eventsUrl(localTarget, gen));
    expect(localEvents.pathname).toBe(`/review/api/reviews/42/${baseSnapshot.head_sha}/events`);
    expect(localEvents.searchParams.get('source')).toBe('local');
    expect(localEvents.searchParams.get('generation')).toBe(gen);

    const pushedEvents = new URL(client.eventsUrl(pushedTarget, gen));
    expect(pushedEvents.searchParams.get('source')).toBeNull();
    expect(pushedEvents.searchParams.get('generation')).toBe(gen);

    const worktreeEvents = new URL(client.eventsUrl(worktreeTarget, gen));
    expect(worktreeEvents.searchParams.get('source')).toBeNull();
    expect(worktreeEvents.searchParams.get('mapping')).toBe('repo:work');
    expect(worktreeEvents.searchParams.get('fingerprint')).toBe('e'.repeat(40));
  });
});
