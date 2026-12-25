// SPDX-License-Identifier: MIT OR Apache-2.0

import type {
  BrowserActor,
  Comparison,
  ReviewDoc,
  ReviewTarget,
} from '../types.ts';
import {
  formatAuthor,
  getAuthorReadiness,
  isOwnComment,
  normalizeSelection,
} from '../lib/reviewState.ts';
import type { FormErrorState } from './CommentThread.tsx';
import { PrAction } from './PrAction.tsx';
import { resolvePrAction } from '../lib/prAction.ts';

export interface SubmitConflictState {
  generation: string;
  staleRevision: number;
  refreshedRevision: number;
  message: string;
}

export interface SubmitConflictConfirm {
  generation: string;
  revision: number;
}

interface SubmitBarProps {
  review: ReviewDoc | null;
  reviewRevision: number | null;
  target: ReviewTarget | null;
  comparison?: Comparison | null;
  actor: BrowserActor | null;
  selectedIds: Set<string>;
  onSelectAllMine: () => void;
  onClearSelection: () => void;
  onSubmit: (confirmConflict?: SubmitConflictConfirm) => Promise<void>;
  submitBusy: boolean;
  submitError: FormErrorState | null;
  submitConflict: SubmitConflictState | null;
  onDismissConflict: () => void;
  rateLimitActive?: boolean;
}

export function SubmitBar({
  review,
  reviewRevision,
  target,
  comparison = null,
  actor,
  selectedIds,
  onSelectAllMine,
  onClearSelection,
  onSubmit,
  submitBusy,
  submitError,
  submitConflict,
  onDismissConflict,
  rateLimitActive = false,
}: SubmitBarProps) {
  if (!review || !actor) {
    return null;
  }

  const ownComments = review.comments.filter((comment) => isOwnComment(comment, actor));
  const selected = normalizeSelection(review.comments, actor, selectedIds);
  const readiness = getAuthorReadiness(review, actor, selectedIds);
  const allReviewers = Object.values(review.reviewers);
  const activeSubmitConflict =
    submitConflict &&
    review.generation === submitConflict.generation &&
    reviewRevision === submitConflict.refreshedRevision
      ? submitConflict
      : null;

  const buttonLabel =
    target?.kind === 'plan'
      ? selected.length > 0
        ? `Submit ${selected.length} to agent`
        : 'Submit to agent'
      : selected.length > 0
        ? `Submit feedback (${selected.length})`
        : 'Submit approval (0 comments)';

  const isLocalOnlyTarget = target?.kind === 'worktree' || target?.kind === 'local_commit';
  const effectiveTargetKind = target?.kind ?? comparison?.target.kind;
  const canShowPrAction =
    comparison !== null &&
    effectiveTargetKind !== 'plan' &&
    effectiveTargetKind !== 'worktree' &&
    readiness.isReadyOnServer &&
    readiness.serverSelected.length === 0;
  const resolvedPrAction = canShowPrAction ? resolvePrAction(comparison) : null;
  const hasSubmitPrAction =
    resolvedPrAction !== null && resolvedPrAction.kind !== 'unavailable';
  const submitButtonIsAlreadyReady =
    readiness.isReadyOnServer && readiness.matchesLocalSelection;
  const sectionTitle =
    target?.kind === 'plan'
      ? 'Plan Review Readiness'
      : isLocalOnlyTarget
        ? 'Browser Review Readiness'
        : 'Agent Polling Readiness';
  const helpText =
    target?.kind === 'plan'
      ? 'Submit saves your ready selection (or empty approval) and attempts background delivery to the linked agent session; Ready shows saved readiness, not confirmed receipt.'
      : target?.kind === 'worktree'
        ? 'Browser-only local WORKTREE review. Isolated from pushed-commit reviews and hidden from agent feedback tools.'
        : target?.kind === 'local_commit'
          ? 'Browser-only local commit review. Isolated from pushed-commit reviews and hidden from agent feedback tools.'
          : 'Submit marks your selected saved comments (or empty approval) ready for agent polling. Repeat agent reads do not consume feedback.';

  return (
    <section className="rv-submit-bar" aria-label="Review submission and readiness">
      <div className="rv-submit-main">
        <div className="rv-submit-status">
          <div className="rv-submit-title-row">
            <h2 className="rv-submit-title">{sectionTitle}</h2>
            {readiness.isReadyOnServer ? (
              <span className="rv-badge rv-badge-ready">
                {readiness.serverSelected.length > 0
                  ? `Ready (${readiness.serverSelected.length} selected)`
                  : 'Ready (approved, 0 comments)'}
              </span>
            ) : (
              <span className="rv-badge rv-badge-draft">Not ready</span>
            )}
          </div>
          <p className="rv-submit-help">{helpText}</p>
        </div>

        <div className="rv-submit-controls">
          {ownComments.length > 0 && (
            <div className="rv-submit-select-actions">
              <button
                type="button"
                className="rv-btn rv-btn-ghost rv-btn-sm"
                onClick={onSelectAllMine}
              >
                Select all mine ({ownComments.length})
              </button>
              <button
                type="button"
                className="rv-btn rv-btn-ghost rv-btn-sm"
                onClick={onClearSelection}
              >
                Clear (empty approval)
              </button>
            </div>
          )}

          {!activeSubmitConflict && (
            <button
              type="button"
              className={
                hasSubmitPrAction && submitButtonIsAlreadyReady
                  ? 'rv-btn rv-btn-secondary'
                  : 'rv-btn rv-btn-primary'
              }
              disabled={submitBusy || reviewRevision === null || rateLimitActive}
              onClick={() => void onSubmit()}
            >
              {submitBusy
                ? 'Submitting...'
                : submitButtonIsAlreadyReady
                  ? `Already ready (${selected.length})`
                  : buttonLabel}
            </button>
          )}

          {comparison && hasSubmitPrAction && (
            <PrAction comparison={comparison} placement="submit" />
          )}
        </div>
      </div>

      {allReviewers.length > 0 && (
        <div className="rv-reviewers-row" aria-label="Ready reviewers">
          <span className="rv-reviewers-label">Ready reviewers:</span>
          {allReviewers.map((entry) => (
            <span
              key={
                entry.author.kind === 'github'
                  ? `gh-${entry.author.github_user_id}`
                  : entry.author.principal
              }
              className="rv-reviewer-chip"
            >
              {formatAuthor(entry.author)}:{' '}
              {entry.selected.length > 0
                ? `${entry.selected.length} comment${entry.selected.length === 1 ? '' : 's'}`
                : 'approved (0 comments)'}
            </span>
          ))}
        </div>
      )}

      {activeSubmitConflict && (
        <div className="rv-conflict-banner" role="alert">
          <div className="rv-conflict-text">
            <strong>Submit conflict detected (revision {activeSubmitConflict.staleRevision} → {activeSubmitConflict.refreshedRevision}).</strong>{' '}
            <span>{activeSubmitConflict.message} Your local selection was preserved — review the refreshed state and reconfirm to submit.</span>
          </div>
          <div className="rv-conflict-actions">
            <button
              type="button"
              className="rv-btn rv-btn-primary rv-btn-sm"
              disabled={submitBusy || reviewRevision === null || rateLimitActive}
              onClick={() =>
                void onSubmit({
                  generation: activeSubmitConflict.generation,
                  revision: activeSubmitConflict.refreshedRevision,
                })
              }
            >
              {submitBusy ? 'Confirming...' : `Confirm ${buttonLabel}`}
            </button>
            <button
              type="button"
              className="rv-btn rv-btn-ghost rv-btn-sm"
              disabled={submitBusy}
              onClick={onDismissConflict}
            >
              Cancel
            </button>
          </div>
        </div>
      )}

      {submitError && (
        <p className="rv-inline-error" role="alert">
          {submitError.message}
        </p>
      )}
    </section>
  );
}
