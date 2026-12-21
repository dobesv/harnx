// SPDX-License-Identifier: MIT OR Apache-2.0

import type {
  BrowserActor,
  FileEntry,
  ReviewAuthor,
  ReviewComment,
  ReviewDoc,
  ReviewTarget,
  SelectedComment,
  Snapshot,
  ViewedFile,
  ViewedState,
} from '../types.ts';

export function reviewTargetKey(target: ReviewTarget): string {
  if (target.kind === 'plan') {
    return JSON.stringify(['plan', target.plan_url]);
  }
  if (target.kind === 'commit' || target.kind === 'local_commit') {
    return JSON.stringify([target.kind, target.repo_id, target.head_sha]);
  }
  return JSON.stringify([
    'worktree',
    target.repo_id,
    target.head_sha,
    target.mapping,
    target.fingerprint,
  ]);
}

export function isSameReviewTarget(
  left: ReviewTarget | null | undefined,
  right: ReviewTarget | null | undefined,
): boolean {
  if (!left || !right) {
    return false;
  }
  return reviewTargetKey(left) === reviewTargetKey(right);
}

export function comparisonContextKey(snapshot: Snapshot): string {
  return JSON.stringify([
    snapshot.repo.id,
    snapshot.source,
    snapshot.base_sha,
    snapshot.head_sha,
    snapshot.merge_base_sha,
    snapshot.worktree?.mapping ?? null,
    snapshot.worktree?.fingerprint ?? null,
  ]);
}

export function makeReviewScopeKey(
  actorId: number | null | undefined,
  target: ReviewTarget | null | undefined,
  generation: string | null | undefined,
): string | null {
  if (actorId === null || actorId === undefined || !target || !generation) {
    return null;
  }
  return JSON.stringify([actorId, reviewTargetKey(target), generation]);
}

export function makeCompareScopeKey(
  actorId: number | null | undefined,
  target: ReviewTarget | null | undefined,
  generation: string | null | undefined,
  snapshot: Snapshot | null | undefined,
): string | null {
  const reviewScope = makeReviewScopeKey(actorId, target, generation);
  if (!reviewScope || !snapshot) {
    return null;
  }
  return JSON.stringify([reviewScope, comparisonContextKey(snapshot)]);
}

export function filePath(file: FileEntry): string {
  return file.new_path ?? file.old_path ?? '';
}

export function fileKey(file: FileEntry): string {
  return [
    file.old_path ?? '',
    file.new_path ?? '',
    file.old_id ?? '',
    file.new_id ?? '',
  ].join('::');
}

export function formatAuthor(author: ReviewAuthor): string {
  return author.kind === 'github' ? `@${author.login}` : `bot:${author.principal}`;
}

export function isOwnComment(comment: ReviewComment, actor: BrowserActor | null): boolean {
  return (
    actor !== null &&
    comment.author.kind === 'github' &&
    comment.author.github_user_id === actor.github_user_id
  );
}

export interface ViewedMatch {
  viewed: boolean;
  collapsed: boolean;
  matched: boolean;
}

/**
 * Viewed state only applies when base_sha, merge_base_sha, path, AND both old_id/new_id
 * match the current file. Any content change resets viewed & collapsed to false.
 */
export function matchViewedForFile(
  viewedState: ViewedState | null,
  snapshot: Snapshot | null,
  file: FileEntry,
): ViewedMatch {
  if (!viewedState || !snapshot) {
    return { viewed: false, collapsed: false, matched: false };
  }
  const path = filePath(file);
  for (const entry of Object.values(viewedState.files)) {
    if (
      entry.base_sha === snapshot.base_sha &&
      entry.merge_base_sha === snapshot.merge_base_sha &&
      entry.path === path
    ) {
      if (entry.old_id === file.old_id && entry.new_id === file.new_id) {
        return {
          viewed: entry.viewed,
          collapsed: entry.collapsed,
          matched: true,
        };
      }
      return { viewed: false, collapsed: false, matched: false };
    }
  }
  return { viewed: false, collapsed: false, matched: false };
}

export interface CommentClassification {
  sameContext: boolean;
  outdated: boolean;
  matchingFile: FileEntry | null;
}

export function classifyComment(
  comment: ReviewComment,
  snapshot: Snapshot | null,
  files: FileEntry[],
): CommentClassification {
  const anchorFile = comment.anchor.file;
  if (!snapshot || !comment.anchor.snapshot || !anchorFile) {
    return { sameContext: false, outdated: false, matchingFile: null };
  }

  const sameContext =
    comment.anchor.snapshot.base_sha === snapshot.base_sha &&
    comment.anchor.snapshot.merge_base_sha === snapshot.merge_base_sha;

  const anchorPath = filePath(anchorFile);
  const matchingFile =
    files.find(
      (candidate) =>
        candidate.old_path === anchorFile.old_path &&
        candidate.new_path === anchorFile.new_path,
    ) ??
    files.find((candidate) => filePath(candidate) === anchorPath) ??
    null;

  if (!matchingFile) {
    return { sameContext, outdated: true, matchingFile: null };
  }

  const quote = comment.anchor.quote;
  if (!quote) {
    // Whole-file outdated marker checks BOTH blob ids
    const outdated =
      matchingFile.old_id !== anchorFile.old_id ||
      matchingFile.new_id !== anchorFile.new_id;
    return { sameContext, outdated, matchingFile };
  }

  // Line comment outdated marker compares selected side's blob id
  const outdated =
    quote.side === 'old'
      ? matchingFile.old_id !== quote.blob_id
      : matchingFile.new_id !== quote.blob_id;
  return { sameContext, outdated, matchingFile };
}

export interface AuthorReadinessSummary {
  isReadyOnServer: boolean;
  serverSelected: SelectedComment[];
  submittedIdSet: Set<string>;
  matchesLocalSelection: boolean;
}

export function normalizeSelection(
  comments: ReviewComment[],
  actor: BrowserActor | null,
  selectedIds: Set<string>,
): SelectedComment[] {
  if (!actor) {
    return [];
  }
  const result: SelectedComment[] = [];
  for (const comment of comments) {
    if (isOwnComment(comment, actor) && selectedIds.has(comment.id)) {
      result.push({ id: comment.id, content_version: comment.content_version });
    }
  }
  result.sort((a, b) => a.id.localeCompare(b.id));
  return result;
}

export function selectionsEqual(
  left: SelectedComment[],
  right: SelectedComment[],
): boolean {
  if (left.length !== right.length) {
    return false;
  }
  const sortedLeft = [...left].sort((a, b) => a.id.localeCompare(b.id));
  const sortedRight = [...right].sort((a, b) => a.id.localeCompare(b.id));
  return sortedLeft.every(
    (item, index) =>
      item.id === sortedRight[index].id &&
      item.content_version === sortedRight[index].content_version,
  );
}

export function getAuthorReadiness(
  review: ReviewDoc | null,
  actor: BrowserActor | null,
  localSelectedIds: Set<string>,
): AuthorReadinessSummary {
  if (!review || !actor) {
    return {
      isReadyOnServer: false,
      serverSelected: [],
      submittedIdSet: new Set(),
      matchesLocalSelection: false,
    };
  }
  const serverEntry = review.reviewers[String(actor.github_user_id)];
  if (!serverEntry) {
    return {
      isReadyOnServer: false,
      serverSelected: [],
      submittedIdSet: new Set(),
      matchesLocalSelection: false,
    };
  }
  const localSelection = normalizeSelection(review.comments, actor, localSelectedIds);
  const submittedIdSet = new Set<string>();
  for (const item of serverEntry.selected) {
    const matching = review.comments.find(
      (comment) =>
        comment.id === item.id &&
        comment.content_version === item.content_version &&
        isOwnComment(comment, actor),
    );
    if (matching) {
      submittedIdSet.add(matching.id);
    }
  }
  return {
    isReadyOnServer: true,
    serverSelected: serverEntry.selected,
    submittedIdSet,
    matchesLocalSelection: selectionsEqual(serverEntry.selected, localSelection),
  };
}

export function isCommentSubmitted(
  comment: ReviewComment,
  review: ReviewDoc | null,
): boolean {
  if (!review || comment.author.kind !== 'github') {
    return false;
  }
  const ready = review.reviewers[String(comment.author.github_user_id)];
  if (!ready) {
    return false;
  }
  return ready.selected.some(
    (item) =>
      item.id === comment.id && item.content_version === comment.content_version,
  );
}

export function buildViewedFilePayload(
  snapshot: Snapshot,
  file: FileEntry,
  viewed: boolean,
  collapsed: boolean,
): ViewedFile {
  return {
    base_sha: snapshot.base_sha,
    merge_base_sha: snapshot.merge_base_sha,
    path: filePath(file),
    old_id: file.old_id,
    new_id: file.new_id,
    viewed,
    collapsed,
  };
}

export function shortSha(sha: string | null | undefined): string {
  if (!sha) {
    return '';
  }
  return sha.slice(0, 7);
}

export function formatStaleSubmitConflictNotice(
  conflict: {
    generation: string;
    refreshedRevision: number;
    message: string;
  },
  nextGen: string,
  nextRevision: number,
): { code: string; message: string } {
  const changeDetail =
    conflict.generation !== nextGen
      ? `Review generation changed (revision ${conflict.refreshedRevision} → ${nextRevision})`
      : `Review updated again (revision ${conflict.refreshedRevision} → ${nextRevision})`;
  return {
    code: 'submit_conflict_stale',
    message: `${conflict.message} ${changeDetail}; review the current state and submit again.`,
  };
}
