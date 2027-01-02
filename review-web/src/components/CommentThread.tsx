// SPDX-License-Identifier: MIT OR Apache-2.0

import { useState, type FormEvent } from 'react';
import type {
  BrowserActor,
  ReviewComment,
  ReviewDoc,
  StaleComment,
} from '../types.ts';
import {
  formatAuthor,
  isCommentSubmitted,
  isOwnComment,
  shortSha,
  type CommentClassification,
} from '../lib/reviewState.ts';
import { shortCidLabel } from '../lib/planUtils.ts';
import { extractRelativeHref } from '../lib/routes.ts';
import { CommentMarkdown, type CidLinkProps } from './PlanMarkdown.tsx';

export interface FormErrorState {
  code: string;
  message: string;
}

export interface EditBaseline {
  contentVersion: number;
  body: string;
}

export type EditReconcileMode = 'keep-draft' | 'use-latest';

type CommentThreadProps = {
  comment: ReviewComment;
  review: ReviewDoc | null;
  actor: BrowserActor | null;
  publicBase: string;
  classification: CommentClassification;
  selectedForSubmit: boolean;
  onToggleSubmitSelect: (commentId: string, selected: boolean) => void;
  editOpen: boolean;
  editDraft: string;
  editBaseline?: EditBaseline | null;
  editError: FormErrorState | null;
  editBusy: boolean;
  onOpenEdit: (comment: ReviewComment) => void;
  onChangeEditDraft: (commentId: string, value: string) => void;
  onSaveEdit: (comment: ReviewComment) => Promise<void>;
  onReconcileEdit?: (comment: ReviewComment, mode: EditReconcileMode) => void;
  onCancelEdit: (commentId: string) => void;
  onDelete: (comment: ReviewComment, expectedContentVersion?: number) => Promise<void>;
  deleteError: FormErrorState | null;
  deleteBusy: boolean;
  replyOpen: boolean;
  replyDraft: string;
  replyError: FormErrorState | null;
  replyBusy: boolean;
  onOpenReply: (commentId: string) => void;
  onChangeReplyDraft: (commentId: string, value: string) => void;
  onSubmitReply: (comment: ReviewComment) => Promise<void>;
  onCancelReply: (commentId: string) => void;
  onToggleComplete: (comment: ReviewComment) => Promise<void>;
  completeBusy: boolean;
  completeError: FormErrorState | null;
  onNavigateAnchorUrl?: (href: string) => void;
  showQuote?: boolean;
  staleComment?: StaleComment | null;
  planItemTitle?: string | null;
  rateLimitActive?: boolean;
} & CidLinkProps;

export function CommentThread({
  comment,
  review,
  actor,
  publicBase,
  classification,
  selectedForSubmit,
  onToggleSubmitSelect,
  editOpen,
  editDraft,
  editBaseline = null,
  editError,
  editBusy,
  onOpenEdit,
  onChangeEditDraft,
  onSaveEdit,
  onReconcileEdit,
  onCancelEdit,
  onDelete,
  deleteError,
  deleteBusy,
  replyOpen,
  replyDraft,
  replyError,
  replyBusy,
  onOpenReply,
  onChangeReplyDraft,
  onSubmitReply,
  onCancelReply,
  onToggleComplete,
  completeBusy,
  completeError,
  onNavigateAnchorUrl,
  showQuote = true,
  staleComment = null,
  planItemTitle = null,
  rateLimitActive = false,
  onSelectCidUrl,
  htmlAttachmentUrls,
  knownCidUrls,
}: CommentThreadProps) {
  const [confirmDeleteVersion, setConfirmDeleteVersion] = useState<number | null>(null);
  const confirmDelete = confirmDeleteVersion !== null;
  const deleteBaselineStale =
    confirmDeleteVersion !== null && comment.content_version !== confirmDeleteVersion;
  const editBaselineStale =
    editBaseline !== null && comment.content_version !== editBaseline.contentVersion;
  const own = isOwnComment(comment, actor);
  const submitted = isCommentSubmitted(comment, review);
  const planAnchor = comment.anchor.plan ?? null;
  const isPlanComment = planAnchor !== null;
  const isStalePlan = staleComment !== null;
  const quote = comment.anchor.quote ?? null;
  const planQuote = planAnchor?.quote ?? null;
  const anchorHref = extractRelativeHref(comment.anchor.url, publicBase);

  const cidProps: CidLinkProps = onSelectCidUrl
    ? { onSelectCidUrl, knownCidUrls, htmlAttachmentUrls }
    : { htmlAttachmentUrls };

  const handleEditSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (editBusy || rateLimitActive) return;
    await onSaveEdit(comment);
  };

  const handleReplySubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (replyBusy || rateLimitActive) return;
    await onSubmitReply(comment);
  };

  return (
    <article
      className={[
        'rv-comment-card',
        comment.completed ? 'is-completed' : '',
        !classification.sameContext ? 'is-other-context' : '',
      ]
        .filter(Boolean)
        .join(' ')}
      aria-label={`Comment by ${formatAuthor(comment.author)}`}
      data-comment-id={comment.id}
    >
      <header className="rv-comment-header">
        <div className="rv-comment-author-group">
          <span
            className={
              comment.author.kind === 'machine'
                ? 'rv-author-badge rv-author-machine'
                : 'rv-author-badge'
            }
          >
            {formatAuthor(comment.author)}
          </span>

          {submitted ? (
            <span className="rv-badge rv-badge-ready">Ready for agent</span>
          ) : (
            <span className="rv-badge rv-badge-draft">Saved (not submitted)</span>
          )}

          {comment.completed && <span className="rv-badge rv-badge-done">Completed</span>}

          {!isPlanComment && !classification.sameContext && comment.anchor.snapshot && (
            <span className="rv-badge rv-badge-context">
              Other context (base {shortSha(comment.anchor.snapshot.base_sha)})
            </span>
          )}

          {!isPlanComment && classification.outdated && (
            <span className="rv-badge rv-badge-warn">Outdated</span>
          )}

          {staleComment && (
            <span
              className="rv-badge rv-badge-warn"
              title={
                staleComment.current_revision === null
                  ? 'Referenced item or attachment is no longer in the plan'
                  : `Item updated to rev ${staleComment.current_revision}`
              }
            >
              Item changed since comment
            </span>
          )}
        </div>

        <div className="rv-comment-header-actions">
          {own && (
            <label className="rv-checkbox-row rv-submit-check">
              <input
                type="checkbox"
                checked={selectedForSubmit}
                onChange={(event) => onToggleSubmitSelect(comment.id, event.target.checked)}
              />
              <span>Include in Submit</span>
            </label>
          )}

          {!isPlanComment && !classification.sameContext && (
            <a
              className="rv-link-btn"
              href={anchorHref}
              onClick={(event) => {
                if (onNavigateAnchorUrl) {
                  event.preventDefault();
                  onNavigateAnchorUrl(anchorHref);
                }
              }}
            >
              Open comparison
            </a>
          )}
        </div>
      </header>

      <div className="rv-comment-anchor-meta">
        {planAnchor ? (
          <>
            <span title={planAnchor.item_url}>
              {planItemTitle && planItemTitle !== shortCidLabel(planAnchor.item_url)
                ? `${planItemTitle} (${shortCidLabel(planAnchor.item_url)})`
                : shortCidLabel(planAnchor.item_url)}
            </span>
            {planAnchor.lines ? (
              <span>
                L{planAnchor.lines.start}
                {planAnchor.lines.end !== planAnchor.lines.start
                  ? `–L${planAnchor.lines.end}`
                  : ''}
              </span>
            ) : planAnchor.item_url.startsWith('cid:media:') ? (
              <span>Whole attachment</span>
            ) : (
              <span>Whole item</span>
            )}
            {planAnchor.revision !== undefined && (
              <span>made on rev {planAnchor.revision}</span>
            )}
            {staleComment && (
              <span>
                {staleComment.current_revision === null
                  ? 'removed from plan'
                  : `current rev ${staleComment.current_revision}`}
              </span>
            )}
          </>
        ) : (
          <>
            <span>{comment.anchor.file?.new_path ?? comment.anchor.file?.old_path ?? '(file)'}</span>
            {quote ? (
              <span>
                {quote.side === 'old' ? 'Old' : 'New'} L{quote.start}
                {quote.end !== quote.start ? `–L${quote.end}` : ''}
              </span>
            ) : (
              <span>File comment</span>
            )}
          </>
        )}
      </div>

      {!isPlanComment && showQuote && quote && (
        <pre className="rv-quote-block" aria-label="Quoted lines">
          <code>{quote.text}</code>
        </pre>
      )}

      {isPlanComment && (showQuote || isStalePlan) && planQuote && (
        <pre
          className="rv-quote-block"
          aria-label={isStalePlan ? 'Stored quoted lines' : 'Quoted lines'}
        >
          <code>{planQuote.text}</code>
        </pre>
      )}

      {editOpen ? (
        <form className="rv-inline-form" onSubmit={handleEditSubmit}>
          <label className="rv-sr-only" htmlFor={`edit-body-${comment.id}`}>
            Edit comment
          </label>
          <textarea
            id={`edit-body-${comment.id}`}
            className="rv-textarea"
            rows={3}
            value={editDraft}
            onChange={(event) => onChangeEditDraft(comment.id, event.target.value)}
            required
          />
          {editBaselineStale && editBaseline && (
            <div className="rv-conflict-banner rv-edit-conflict" role="status">
              <div className="rv-edit-conflict-details">
                <p className="rv-edit-conflict-summary">
                  <strong>
                    Concurrent edit detected (editing v{editBaseline.contentVersion}, latest is v
                    {comment.content_version}).
                  </strong>{' '}
                  Your draft text is preserved. Saving as-is checks v{editBaseline.contentVersion}{' '}
                  and will not overwrite the latest saved comment until you reconcile.
                </p>
                <div className="rv-edit-conflict-latest">
                  <span className="rv-edit-conflict-label">Latest saved comment:</span>
                  <div className="rv-edit-conflict-body">{comment.body}</div>
                </div>
              </div>
              {onReconcileEdit && (
                <div className="rv-conflict-actions">
                  <button
                    type="button"
                    className="rv-btn rv-btn-secondary rv-btn-sm"
                    disabled={editBusy}
                    onClick={() => onReconcileEdit(comment, 'keep-draft')}
                  >
                    Keep my draft (rebase to v{comment.content_version})
                  </button>
                  <button
                    type="button"
                    className="rv-btn rv-btn-ghost rv-btn-sm"
                    disabled={editBusy}
                    onClick={() => onReconcileEdit(comment, 'use-latest')}
                  >
                    Use latest saved text
                  </button>
                </div>
              )}
            </div>
          )}
          {editError && (
            <p className="rv-inline-error" role="alert">
              {editError.message}
            </p>
          )}
          <div className="rv-inline-actions">
            <button
              type="submit"
              className="rv-btn rv-btn-primary rv-btn-sm"
              disabled={editBusy || rateLimitActive}
            >
              {editBusy ? 'Saving...' : 'Save edit'}
            </button>
            <button
              type="button"
              className="rv-btn rv-btn-ghost rv-btn-sm"
              onClick={() => onCancelEdit(comment.id)}
              disabled={editBusy}
            >
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <CommentMarkdown
          content={comment.body}
          className="rv-comment-body"
          {...cidProps}
        />
      )}

      {deleteError && (
        <p className="rv-inline-error" role="alert">
          {deleteError.message}
        </p>
      )}
      {completeError && (
        <p className="rv-inline-error" role="alert">
          {completeError.message}
        </p>
      )}

      <div className="rv-comment-actions">
        <button
          type="button"
          className="rv-btn rv-btn-ghost rv-btn-sm"
          onClick={() => onOpenReply(comment.id)}
        >
          Reply
        </button>

        <button
          type="button"
          className="rv-btn rv-btn-ghost rv-btn-sm"
          disabled={completeBusy || rateLimitActive}
          onClick={() => void onToggleComplete(comment)}
        >
          {completeBusy
            ? 'Updating...'
            : comment.completed
              ? 'Reopen'
              : 'Mark completed'}
        </button>

        {own && !editOpen && (
          <button
            type="button"
            className="rv-btn rv-btn-ghost rv-btn-sm"
            onClick={() => onOpenEdit(comment)}
          >
            Edit
          </button>
        )}

        {own && !confirmDelete && (
          <button
            type="button"
            className="rv-btn rv-btn-danger-ghost rv-btn-sm"
            onClick={() => setConfirmDeleteVersion(comment.content_version)}
          >
            Delete
          </button>
        )}

        {own && confirmDelete && (
          <span className="rv-confirm-group">
            {deleteBaselineStale && (
              <span className="rv-delete-stale-warn" role="status">
                Updated to v{comment.content_version} (confirm checks v{confirmDeleteVersion})
              </span>
            )}
            <button
              type="button"
              className="rv-btn rv-btn-danger rv-btn-sm"
              disabled={deleteBusy || rateLimitActive}
              onClick={async () => {
                const targetVersion = confirmDeleteVersion ?? comment.content_version;
                await onDelete(comment, targetVersion);
                setConfirmDeleteVersion(null);
              }}
            >
              {deleteBusy ? 'Deleting...' : 'Confirm delete'}
            </button>
            <button
              type="button"
              className="rv-btn rv-btn-ghost rv-btn-sm"
              disabled={deleteBusy}
              onClick={() => setConfirmDeleteVersion(null)}
            >
              Cancel
            </button>
          </span>
        )}
      </div>

      {comment.replies.length > 0 && (
        <ul className="rv-reply-list" aria-label="Replies">
          {comment.replies.map((reply) => (
            <li key={reply.id} className="rv-reply-item">
              <div className="rv-reply-header">
                <span
                  className={
                    reply.author.kind === 'machine'
                      ? 'rv-author-badge rv-author-machine'
                      : 'rv-author-badge'
                  }
                >
                  {formatAuthor(reply.author)}
                </span>
                <time className="rv-timestamp" dateTime={reply.created_at}>
                  {formatTime(reply.created_at)}
                </time>
              </div>
              <CommentMarkdown
                content={reply.body}
                className="rv-reply-body"
                {...cidProps}
              />
            </li>
          ))}
        </ul>
      )}

      {replyOpen && (
        <form className="rv-inline-form rv-reply-form" onSubmit={handleReplySubmit}>
          <label className="rv-sr-only" htmlFor={`reply-body-${comment.id}`}>
            Write a reply
          </label>
          <textarea
            id={`reply-body-${comment.id}`}
            className="rv-textarea"
            rows={2}
            placeholder="Write a reply..."
            value={replyDraft}
            onChange={(event) => onChangeReplyDraft(comment.id, event.target.value)}
            required
          />
          {replyError && (
            <p className="rv-inline-error" role="alert">
              {replyError.message}
            </p>
          )}
          <div className="rv-inline-actions">
            <button
              type="submit"
              className="rv-btn rv-btn-primary rv-btn-sm"
              disabled={replyBusy || rateLimitActive}
            >
              {replyBusy ? 'Replying...' : 'Add reply'}
            </button>
            <button
              type="button"
              className="rv-btn rv-btn-ghost rv-btn-sm"
              onClick={() => onCancelReply(comment.id)}
              disabled={replyBusy}
            >
              Cancel
            </button>
          </div>
        </form>
      )}
    </article>
  );
}

function formatTime(iso: string): string {
  try {
    return new Date(iso).toLocaleString();
  } catch {
    return iso;
  }
}
