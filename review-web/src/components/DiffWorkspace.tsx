// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from 'react';
import type {
  DiffLineAnnotation,
  SelectedLineRange,
} from '@pierre/diffs';
import { FileDiff, WorkerPoolContextProvider } from '@pierre/diffs/react';
import type {
  BrowserActor,
  FileContent,
  FileEntry,
  LineSelection,
  ReviewComment,
  ReviewDoc,
  Side,
  Snapshot,
  ViewedState,
} from '../types.ts';
import {
  buildFileDiffMetadata,
  isQuoteInVisibleHunks,
} from '../lib/diffModel.ts';
import { DiffScroller } from '../lib/diffScroller.ts';
import { FILE_PREFETCH_ROOT_MARGIN } from '../lib/fileScheduler.ts';
import {
  classifyComment,
  fileKey,
  filePath,
  matchViewedForFile,
} from '../lib/reviewState.ts';
import {
  CommentThread,
  type EditBaseline,
  type EditReconcileMode,
  type FormErrorState,
} from './CommentThread.tsx';

export interface ActiveLineComposer {
  fileKey: string;
  side: Side;
  start: number;
  end: number;
}

type LineAnnotationItem =
  | { kind: 'comment'; comment: ReviewComment }
  | { kind: 'composer'; composer: ActiveLineComposer };

interface DiffWorkspaceProps {
  snapshot: Snapshot | null;
  files: FileEntry[];
  fileContents: Record<string, FileContent>;
  fileLoading: Record<string, boolean>;
  fileErrors: Record<string, FormErrorState>;
  onRetryFile: (file: FileEntry) => void;
  /** True until the initial viewed-state read settles; visibility loads wait for it. */
  initialViewedPending?: boolean;
  onFileVisibilityChange?: (changes: ReadonlyArray<{ key: string; visible: boolean }>) => void;
  onFileVisibilityReset?: () => void;
  review: ReviewDoc | null;
  actor: BrowserActor | null;
  publicBase: string;
  viewedState: ViewedState | null;
  pendingViewed?: Record<string, { viewed: boolean; collapsed: boolean }>;
  viewedBusyKeys: Record<string, boolean>;
  diffStyle: 'split' | 'unified';
  wrapLines?: boolean;
  activeFileKey: string | null;
  onToggleViewed: (file: FileEntry, viewed: boolean, collapsed: boolean) => Promise<void>;
  onToggleCollapse: (file: FileEntry, viewed: boolean, collapsed: boolean) => Promise<void>;
  selectedSubmitIds: Set<string>;
  onToggleSubmitSelect: (commentId: string, selected: boolean) => void;
  drafts: Record<string, string>;
  onChangeDraft: (key: string, value: string) => void;
  openFileComposers: Record<string, boolean>;
  onOpenFileComposer: (key: string) => void;
  onCloseFileComposer: (key: string) => void;
  activeLineComposer: ActiveLineComposer | null;
  onOpenLineComposer: (composer: ActiveLineComposer) => void;
  onCloseLineComposer: () => void;
  createBusyKeys: Record<string, boolean>;
  createErrors: Record<string, FormErrorState>;
  onCreateComment: (
    file: FileEntry,
    lines: LineSelection | null,
    draftKey: string,
  ) => Promise<void>;
  openEdits: Record<string, boolean>;
  editBaselines?: Record<string, EditBaseline>;
  editBusyIds: Record<string, boolean>;
  editErrors: Record<string, FormErrorState>;
  onOpenEdit: (comment: ReviewComment) => void;
  onSaveEdit: (comment: ReviewComment) => Promise<void>;
  onReconcileEdit?: (comment: ReviewComment, mode: EditReconcileMode) => void;
  onCancelEdit: (commentId: string) => void;
  deleteBusyIds: Record<string, boolean>;
  deleteErrors: Record<string, FormErrorState>;
  onDeleteComment: (comment: ReviewComment, expectedContentVersion?: number) => Promise<void>;
  openReplies: Record<string, boolean>;
  replyBusyIds: Record<string, boolean>;
  replyErrors: Record<string, FormErrorState>;
  onOpenReply: (commentId: string) => void;
  onSubmitReply: (comment: ReviewComment) => Promise<void>;
  onCancelReply: (commentId: string) => void;
  completeBusyIds: Record<string, boolean>;
  completeErrors: Record<string, FormErrorState>;
  onToggleComplete: (comment: ReviewComment) => Promise<void>;
  onNavigateAnchorUrl: (href: string) => void;
  rateLimitActive?: boolean;
}

export function DiffWorkspace(props: DiffWorkspaceProps) {
  const hasWorkers = typeof Worker !== 'undefined';
  const poolOptions = useMemo(
    () => ({
      workerFactory: () =>
        new Worker(new URL('../pierreWorker.ts', import.meta.url), {
          type: 'module',
        }),
    }),
    [],
  );

  if (!hasWorkers) {
    return <DiffWorkspaceInner {...props} />;
  }

  return (
    <WorkerPoolContextProvider
      poolOptions={poolOptions}
      highlighterOptions={{
        theme: { dark: 'github-dark', light: 'github-light' },
      }}
    >
      <DiffWorkspaceInner {...props} />
    </WorkerPoolContextProvider>
  );
}

function DiffWorkspaceInner({
  snapshot,
  files,
  fileContents,
  fileLoading,
  fileErrors,
  onRetryFile,
  initialViewedPending = false,
  onFileVisibilityChange,
  onFileVisibilityReset,
  review,
  actor,
  publicBase,
  viewedState,
  pendingViewed = {},
  viewedBusyKeys,
  diffStyle,
  wrapLines = false,
  activeFileKey,
  onToggleViewed,
  onToggleCollapse,
  selectedSubmitIds,
  onToggleSubmitSelect,
  drafts,
  onChangeDraft,
  openFileComposers,
  onOpenFileComposer,
  onCloseFileComposer,
  activeLineComposer,
  onOpenLineComposer,
  onCloseLineComposer,
  createBusyKeys,
  createErrors,
  onCreateComment,
  openEdits,
  editBaselines = {},
  editBusyIds,
  editErrors,
  onOpenEdit,
  onSaveEdit,
  onReconcileEdit,
  onCancelEdit,
  deleteBusyIds,
  deleteErrors,
  onDeleteComment,
  openReplies,
  replyBusyIds,
  replyErrors,
  onOpenReply,
  onSubmitReply,
  onCancelReply,
  completeBusyIds,
  completeErrors,
  onToggleComplete,
  onNavigateAnchorUrl,
  rateLimitActive = false,
}: DiffWorkspaceProps) {
  const cardRefs = useRef<Map<string, HTMLElement>>(new Map());
  const elementToKeyRef = useRef<WeakMap<Element, string>>(new WeakMap());
  const observerRef = useRef<IntersectionObserver | null>(null);
  const fallbackReadyRef = useRef(false);
  const onFileVisibilityChangeRef = useRef(onFileVisibilityChange);
  const onFileVisibilityResetRef = useRef(onFileVisibilityReset);

  useLayoutEffect(() => {
    onFileVisibilityChangeRef.current = onFileVisibilityChange;
    onFileVisibilityResetRef.current = onFileVisibilityReset;
  }, [onFileVisibilityChange, onFileVisibilityReset]);

  const [localCollapsed, setLocalCollapsed] = useState<Record<string, boolean>>({});

  useEffect(() => {
    // Emit initial no-IntersectionObserver visibility here rather than in registerCardNode:
    // child ref callbacks run before App's useLayoutEffect initializes fileSchedulerRef.
    if (typeof IntersectionObserver === 'undefined') {
      fallbackReadyRef.current = true;
      const initialChanges = Array.from(cardRefs.current.keys()).map((key) => ({
        key,
        visible: true,
      }));
      if (initialChanges.length > 0) {
        onFileVisibilityChangeRef.current?.(initialChanges);
      }
      return () => {
        fallbackReadyRef.current = false;
        onFileVisibilityResetRef.current?.();
      };
    }

    const observer = new IntersectionObserver(
      (entries) => {
        const changes: Array<{ key: string; visible: boolean }> = [];
        for (const entry of entries) {
          const key = elementToKeyRef.current.get(entry.target);
          // An entry can arrive for a node that was already replaced or removed; only
          // the card's current node may report visibility.
          if (key && cardRefs.current.get(key) === entry.target) {
            changes.push({ key, visible: entry.isIntersecting });
          }
        }
        if (changes.length > 0) {
          onFileVisibilityChangeRef.current?.(changes);
        }
      },
      { rootMargin: FILE_PREFETCH_ROOT_MARGIN },
    );
    observerRef.current = observer;
    for (const node of cardRefs.current.values()) {
      observer.observe(node);
    }

    return () => {
      observer.disconnect();
      if (observerRef.current === observer) {
        observerRef.current = null;
      }
      onFileVisibilityResetRef.current?.();
    };
  }, []);

  const registerCardNode = useCallback((key: string, node: HTMLElement | null) => {
    const prevNode = cardRefs.current.get(key) ?? null;
    if (prevNode === node) {
      return;
    }
    if (prevNode) {
      observerRef.current?.unobserve(prevNode);
      cardRefs.current.delete(key);
      if (!node) {
        onFileVisibilityChangeRef.current?.([{ key, visible: false }]);
      }
    }
    if (node) {
      cardRefs.current.set(key, node);
      elementToKeyRef.current.set(node, key);
      if (observerRef.current) {
        observerRef.current.observe(node);
      } else if (typeof IntersectionObserver === 'undefined' && fallbackReadyRef.current) {
        onFileVisibilityChangeRef.current?.([{ key, visible: true }]);
      }
    }
  }, []);

  useEffect(() => {
    if (!activeFileKey) {
      return;
    }
    const element = cardRefs.current.get(activeFileKey);
    if (element && typeof element.scrollIntoView === 'function') {
      element.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  }, [activeFileKey]);

  const { commentsByFile, orphanComments } = useMemo(() => {
    const byFile = new Map<string, ReviewComment[]>();
    const orphans: ReviewComment[] = [];
    const comments = review?.comments ?? [];

    for (const comment of comments) {
      const classified = classifyComment(comment, snapshot, files);
      if (classified.matchingFile) {
        const key = fileKey(classified.matchingFile);
        const list = byFile.get(key) ?? [];
        list.push(comment);
        byFile.set(key, list);
      } else {
        orphans.push(comment);
      }
    }
    return { commentsByFile: byFile, orphanComments: orphans };
  }, [review?.comments, snapshot, files]);

  return (
    <div className="rv-workspace">
      {files.length === 0 && orphanComments.length === 0 && (
        <div className="rv-empty-state">
          <p>No changed files in this comparison.</p>
        </div>
      )}

      {files.map((file) => {
        const key = fileKey(file);
        const path = filePath(file);
        const viewedMatch = matchViewedForFile(viewedState, snapshot, file);
        const pending = pendingViewed[key];
        const effectiveViewed = pending ? pending.viewed : viewedMatch.viewed;
        const effectiveCollapsed = pending
          ? pending.collapsed
          : actor
            ? viewedMatch.collapsed
            : (localCollapsed[key] ?? viewedMatch.collapsed);
        const fileComments = commentsByFile.get(key) ?? [];

        return (
          <FileDiffCard
            key={key}
            registerCardNode={registerCardNode}
            file={file}
            fileKeyValue={key}
            path={path}
            snapshot={snapshot}
            content={fileContents[key]}
            loading={Boolean(fileLoading[key])}
            error={fileErrors[key] ?? null}
            onRetryFile={() => onRetryFile(file)}
            initialViewedPending={initialViewedPending}
            viewed={effectiveViewed}
            collapsed={effectiveCollapsed}
            viewedBusy={Boolean(viewedBusyKeys[key])}
            onToggleViewed={(nextViewed) =>
              void onToggleViewed(file, nextViewed, nextViewed)
            }
            onToggleCollapse={() => {
              const nextCollapsed = !effectiveCollapsed;
              if (snapshot && actor) {
                void onToggleCollapse(file, effectiveViewed, nextCollapsed);
              } else {
                setLocalCollapsed((prev) => ({ ...prev, [key]: nextCollapsed }));
              }
            }}
            diffStyle={diffStyle}
            wrapLines={wrapLines}
            review={review}
            actor={actor}
            publicBase={publicBase}
            comments={fileComments}
            allFiles={files}
            selectedSubmitIds={selectedSubmitIds}
            onToggleSubmitSelect={onToggleSubmitSelect}
            drafts={drafts}
            onChangeDraft={onChangeDraft}
            fileComposerOpen={Boolean(openFileComposers[key])}
            onOpenFileComposer={() => {
              if (effectiveCollapsed) {
                if (snapshot && actor) {
                  void onToggleCollapse(file, effectiveViewed, false);
                } else {
                  setLocalCollapsed((prev) => ({ ...prev, [key]: false }));
                }
              }
              onOpenFileComposer(key);
            }}
            onCloseFileComposer={() => onCloseFileComposer(key)}
            activeLineComposer={
              activeLineComposer?.fileKey === key ? activeLineComposer : null
            }
            onOpenLineComposer={onOpenLineComposer}
            onCloseLineComposer={onCloseLineComposer}
            createBusyKeys={createBusyKeys}
            createErrors={createErrors}
            onCreateComment={onCreateComment}
            openEdits={openEdits}
            editBaselines={editBaselines}
            editBusyIds={editBusyIds}
            editErrors={editErrors}
            onOpenEdit={onOpenEdit}
            onSaveEdit={onSaveEdit}
            onReconcileEdit={onReconcileEdit}
            onCancelEdit={onCancelEdit}
            deleteBusyIds={deleteBusyIds}
            deleteErrors={deleteErrors}
            onDeleteComment={onDeleteComment}
            openReplies={openReplies}
            replyBusyIds={replyBusyIds}
            replyErrors={replyErrors}
            onOpenReply={onOpenReply}
            onSubmitReply={onSubmitReply}
            onCancelReply={onCancelReply}
            completeBusyIds={completeBusyIds}
            completeErrors={completeErrors}
            onToggleComplete={onToggleComplete}
            onNavigateAnchorUrl={onNavigateAnchorUrl}
            rateLimitActive={rateLimitActive}
          />
        );
      })}

      {orphanComments.length > 0 && (
        <section className="rv-retained-section" aria-label="Retained and other-context comments">
          <h2 className="rv-section-title">
            Retained &amp; Unmatched Comments ({orphanComments.length})
          </h2>
          <p className="rv-section-subtitle">
            These saved comments remain readable even when their file is absent from this snapshot
            or its code is unavailable.
          </p>
          <div className="rv-comment-stack">
            {orphanComments.map((comment) => (
              <CommentThread
                key={comment.id}
                comment={comment}
                review={review}
                actor={actor}
                publicBase={publicBase}
                classification={classifyComment(comment, snapshot, files)}
                selectedForSubmit={selectedSubmitIds.has(comment.id)}
                onToggleSubmitSelect={onToggleSubmitSelect}
                editOpen={Boolean(openEdits[comment.id])}
                editDraft={drafts[`edit:${comment.id}`] ?? comment.body}
                editBaseline={editBaselines[comment.id] ?? null}
                editError={editErrors[comment.id] ?? null}
                editBusy={Boolean(editBusyIds[comment.id])}
                onOpenEdit={onOpenEdit}
                onChangeEditDraft={(id, val) => onChangeDraft(`edit:${id}`, val)}
                onSaveEdit={onSaveEdit}
                onReconcileEdit={onReconcileEdit}
                onCancelEdit={onCancelEdit}
                onDelete={onDeleteComment}
                deleteError={deleteErrors[comment.id] ?? null}
                deleteBusy={Boolean(deleteBusyIds[comment.id])}
                replyOpen={Boolean(openReplies[comment.id])}
                replyDraft={drafts[`reply:${comment.id}`] ?? ''}
                replyError={replyErrors[comment.id] ?? null}
                replyBusy={Boolean(replyBusyIds[comment.id])}
                onOpenReply={onOpenReply}
                onChangeReplyDraft={(id, val) => onChangeDraft(`reply:${id}`, val)}
                onSubmitReply={onSubmitReply}
                onCancelReply={onCancelReply}
                onToggleComplete={onToggleComplete}
                completeBusy={Boolean(completeBusyIds[comment.id])}
                completeError={completeErrors[comment.id] ?? null}
                onNavigateAnchorUrl={onNavigateAnchorUrl}
                rateLimitActive={rateLimitActive}
              />
            ))}
          </div>
        </section>
      )}
    </div>
  );
}

interface FileDiffCardProps {
  registerCardNode: (key: string, node: HTMLElement | null) => void;
  file: FileEntry;
  fileKeyValue: string;
  path: string;
  snapshot: Snapshot | null;
  content: FileContent | undefined;
  loading: boolean;
  error: FormErrorState | null;
  onRetryFile: () => void;
  initialViewedPending?: boolean;
  viewed: boolean;
  collapsed: boolean;
  viewedBusy: boolean;
  onToggleViewed: (viewed: boolean) => void;
  onToggleCollapse: () => void;
  diffStyle: 'split' | 'unified';
  wrapLines?: boolean;
  review: ReviewDoc | null;
  actor: BrowserActor | null;
  publicBase: string;
  comments: ReviewComment[];
  allFiles: FileEntry[];
  selectedSubmitIds: Set<string>;
  onToggleSubmitSelect: (commentId: string, selected: boolean) => void;
  drafts: Record<string, string>;
  onChangeDraft: (key: string, value: string) => void;
  fileComposerOpen: boolean;
  onOpenFileComposer: () => void;
  onCloseFileComposer: () => void;
  activeLineComposer: ActiveLineComposer | null;
  onOpenLineComposer: (composer: ActiveLineComposer) => void;
  onCloseLineComposer: () => void;
  createBusyKeys: Record<string, boolean>;
  createErrors: Record<string, FormErrorState>;
  onCreateComment: (
    file: FileEntry,
    lines: LineSelection | null,
    draftKey: string,
  ) => Promise<void>;
  openEdits: Record<string, boolean>;
  editBaselines: Record<string, EditBaseline>;
  editBusyIds: Record<string, boolean>;
  editErrors: Record<string, FormErrorState>;
  onOpenEdit: (comment: ReviewComment) => void;
  onSaveEdit: (comment: ReviewComment) => Promise<void>;
  onReconcileEdit?: (comment: ReviewComment, mode: EditReconcileMode) => void;
  onCancelEdit: (commentId: string) => void;
  deleteBusyIds: Record<string, boolean>;
  deleteErrors: Record<string, FormErrorState>;
  onDeleteComment: (comment: ReviewComment, expectedContentVersion?: number) => Promise<void>;
  openReplies: Record<string, boolean>;
  replyBusyIds: Record<string, boolean>;
  replyErrors: Record<string, FormErrorState>;
  onOpenReply: (commentId: string) => void;
  onSubmitReply: (comment: ReviewComment) => Promise<void>;
  onCancelReply: (commentId: string) => void;
  completeBusyIds: Record<string, boolean>;
  completeErrors: Record<string, FormErrorState>;
  onToggleComplete: (comment: ReviewComment) => Promise<void>;
  onNavigateAnchorUrl: (href: string) => void;
  rateLimitActive?: boolean;
}

function FileDiffCard({
  registerCardNode,
  file,
  fileKeyValue,
  path,
  snapshot,
  content,
  loading,
  error,
  onRetryFile,
  initialViewedPending = false,
  viewed,
  collapsed,
  viewedBusy,
  onToggleViewed,
  onToggleCollapse,
  diffStyle,
  wrapLines = false,
  review,
  actor,
  publicBase,
  comments,
  allFiles,
  selectedSubmitIds,
  onToggleSubmitSelect,
  drafts,
  onChangeDraft,
  fileComposerOpen,
  onOpenFileComposer,
  onCloseFileComposer,
  activeLineComposer,
  onOpenLineComposer,
  onCloseLineComposer,
  createBusyKeys,
  createErrors,
  onCreateComment,
  openEdits,
  editBaselines,
  editBusyIds,
  editErrors,
  onOpenEdit,
  onSaveEdit,
  onReconcileEdit,
  onCancelEdit,
  deleteBusyIds,
  deleteErrors,
  onDeleteComment,
  openReplies,
  replyBusyIds,
  replyErrors,
  onOpenReply,
  onSubmitReply,
  onCancelReply,
  completeBusyIds,
  completeErrors,
  onToggleComplete,
  onNavigateAnchorUrl,
  rateLimitActive = false,
}: FileDiffCardProps) {
  const [lineSelectionError, setLineSelectionError] = useState<string | null>(null);
  const [scroller] = useState(() => new DiffScroller());
  const cardNodeRef = useRef<HTMLElement | null>(null);
  const headerNodeRef = useRef<HTMLElement | null>(null);
  const cardRef = useCallback(
    (node: HTMLElement | null) => {
      cardNodeRef.current = node;
      registerCardNode(fileKeyValue, node);
    },
    [registerCardNode, fileKeyValue],
  );

  // The pinned header offers actions whose result is at the top of the card, out of the reader's
  // sight: collapsing removes the lines above them, and the file comment editor opens there.
  // The request is state set in the same event as the action, so the first effect to see it knows
  // whether the action took effect. It is settled then either way, so a later change, such as a
  // collapse on another device, never scrolls.
  const [revealRequest, setRevealRequest] = useState<{ after: 'collapse' | 'comment' } | null>(
    null,
  );
  const revealCardIfPinned = (after: 'collapse' | 'comment') => {
    const card = cardNodeRef.current;
    const header = headerNodeRef.current;
    if (
      card &&
      header &&
      header.getBoundingClientRect().top - card.getBoundingClientRect().top > card.clientTop + 1
    ) {
      setRevealRequest({ after });
    }
  };
  const settledRevealRequestRef = useRef(revealRequest);
  useLayoutEffect(() => {
    if (!revealRequest || settledRevealRequestRef.current === revealRequest) {
      return;
    }
    settledRevealRequestRef.current = revealRequest;
    if (revealRequest.after === 'collapse' ? collapsed : fileComposerOpen) {
      cardNodeRef.current?.scrollIntoView({ behavior: 'instant', block: 'start' });
    }
  }, [revealRequest, collapsed, fileComposerOpen]);

  const { fileDiff, diffError } = useMemo(
    () => buildFileDiffMetadata(file, content),
    [file, content],
  );

  const { inlineComments, nonInlineComments } = useMemo(() => {
    const inline: ReviewComment[] = [];
    const nonInline: ReviewComment[] = [];
    for (const comment of comments) {
      const classified = classifyComment(comment, snapshot, allFiles);
      if (
        classified.sameContext &&
        !classified.outdated &&
        comment.anchor.quote != null &&
        fileDiff !== null &&
        isQuoteInVisibleHunks(fileDiff, comment.anchor.quote)
      ) {
        inline.push(comment);
      } else {
        nonInline.push(comment);
      }
    }
    return { inlineComments: inline, nonInlineComments: nonInline };
  }, [comments, snapshot, allFiles, fileDiff]);

  const lineAnnotations = useMemo<DiffLineAnnotation<LineAnnotationItem>[]>(() => {
    const items: DiffLineAnnotation<LineAnnotationItem>[] = inlineComments.map((comment) => {
      const quote = comment.anchor.quote!;
      return {
        side: quote.side === 'old' ? 'deletions' : 'additions',
        lineNumber: quote.end,
        metadata: { kind: 'comment', comment },
      };
    });
    if (activeLineComposer) {
      items.push({
        side: activeLineComposer.side === 'old' ? 'deletions' : 'additions',
        lineNumber: activeLineComposer.end,
        metadata: { kind: 'composer', composer: activeLineComposer },
      });
    }
    return items;
  }, [inlineComments, activeLineComposer]);

  const handleRangeSelect = useCallback(
    (range: SelectedLineRange | null) => {
      if (!range || !review || !actor) {
        return;
      }
      if (range.side && range.endSide && range.side !== range.endSide) {
        setLineSelectionError(
          'Cross-side line selection is not supported. Select lines within a single side (Old or New).',
        );
        onCloseLineComposer();
        return;
      }
      setLineSelectionError(null);
      const rawSide = range.endSide ?? range.side ?? (file.new_id ? 'additions' : 'deletions');
      let side: Side = rawSide === 'deletions' ? 'old' : 'new';
      if (side === 'new' && !file.new_id && file.old_id) {
        side = 'old';
      } else if (side === 'old' && !file.old_id && file.new_id) {
        side = 'new';
      }
      const start = Math.max(1, Math.min(range.start, range.end));
      const end = Math.max(start, Math.max(range.start, range.end));
      onOpenLineComposer({
        fileKey: fileKeyValue,
        side,
        start,
        end,
      });
    },
    [review, actor, file.new_id, file.old_id, fileKeyValue, onOpenLineComposer, onCloseLineComposer],
  );

  const selectedLinesProp = useMemo<SelectedLineRange | null>(() => {
    if (!activeLineComposer) {
      return null;
    }
    const side = activeLineComposer.side === 'old' ? 'deletions' : 'additions';
    return {
      start: activeLineComposer.start,
      end: activeLineComposer.end,
      side,
      endSide: side,
    };
  }, [activeLineComposer]);

  const fileDraftKey = `new-file:${fileKeyValue}`;

  const renderComment = (comment: ReviewComment, showQuote: boolean) => (
    <CommentThread
      key={comment.id}
      comment={comment}
      review={review}
      actor={actor}
      publicBase={publicBase}
      classification={classifyComment(comment, snapshot, allFiles)}
      selectedForSubmit={selectedSubmitIds.has(comment.id)}
      onToggleSubmitSelect={onToggleSubmitSelect}
      editOpen={Boolean(openEdits[comment.id])}
      editDraft={drafts[`edit:${comment.id}`] ?? comment.body}
      editBaseline={editBaselines[comment.id] ?? null}
      editError={editErrors[comment.id] ?? null}
      editBusy={Boolean(editBusyIds[comment.id])}
      onOpenEdit={onOpenEdit}
      onChangeEditDraft={(id, val) => onChangeDraft(`edit:${id}`, val)}
      onSaveEdit={onSaveEdit}
      onReconcileEdit={onReconcileEdit}
      onCancelEdit={onCancelEdit}
      onDelete={onDeleteComment}
      deleteError={deleteErrors[comment.id] ?? null}
      deleteBusy={Boolean(deleteBusyIds[comment.id])}
      replyOpen={Boolean(openReplies[comment.id])}
      replyDraft={drafts[`reply:${comment.id}`] ?? ''}
      replyError={replyErrors[comment.id] ?? null}
      replyBusy={Boolean(replyBusyIds[comment.id])}
      onOpenReply={onOpenReply}
      onChangeReplyDraft={(id, val) => onChangeDraft(`reply:${id}`, val)}
      onSubmitReply={onSubmitReply}
      onCancelReply={onCancelReply}
      onToggleComplete={onToggleComplete}
      completeBusy={Boolean(completeBusyIds[comment.id])}
      completeError={completeErrors[comment.id] ?? null}
      onNavigateAnchorUrl={onNavigateAnchorUrl}
      showQuote={showQuote}
      rateLimitActive={rateLimitActive}
    />
  );

  return (
    <section
      ref={cardRef}
      className={collapsed ? 'rv-file-card rv-diff-card is-collapsed' : 'rv-file-card rv-diff-card'}
      aria-label={`Diff for ${path}`}
      data-file-path={path}
    >
      <header ref={headerNodeRef} className="rv-file-header">
        <div className="rv-file-header-left">
          <button
            type="button"
            className="rv-collapse-btn"
            aria-expanded={!collapsed}
            aria-label={collapsed ? `Expand ${path}` : `Collapse ${path}`}
            onClick={() => {
              setLineSelectionError(null);
              if (!collapsed) {
                revealCardIfPinned('collapse');
              }
              onToggleCollapse();
            }}
          >
            {collapsed ? '▸' : '▾'}
          </button>

          <span className="rv-file-status-tag">{file.status}</span>
          <span className="rv-file-path">
            {file.old_path && file.new_path && file.old_path !== file.new_path
              ? `${file.old_path} → ${file.new_path}`
              : path}
          </span>

          {file.additions !== null && file.deletions !== null && (
            <span className="rv-file-stats">
              <span className="rv-stat-add">+{file.additions}</span>{' '}
              <span className="rv-stat-del">-{file.deletions}</span>
            </span>
          )}

          {comments.length > 0 && (
            <span className="rv-count-pill">
              {comments.length} comment{comments.length === 1 ? '' : 's'}
            </span>
          )}
        </div>

        <div className="rv-file-header-right">
          {review && actor && (
            <button
              type="button"
              className="rv-btn rv-btn-secondary rv-btn-sm"
              onClick={() => {
                setLineSelectionError(null);
                revealCardIfPinned('comment');
                onOpenFileComposer();
              }}
            >
              Comment on file
            </button>
          )}

          {snapshot && actor && (
            <label className="rv-checkbox-row rv-viewed-toggle">
              <input
                type="checkbox"
                checked={viewed}
                disabled={viewedBusy || rateLimitActive}
                onChange={(event) => {
                  if (event.target.checked) {
                    revealCardIfPinned('collapse');
                  }
                  onToggleViewed(event.target.checked);
                }}
              />
              <span>Viewed</span>
            </label>
          )}
        </div>
      </header>

      {!collapsed && (
        <div className="rv-file-body">
          {fileComposerOpen && (
            <div className="rv-file-composer-wrap">
              <NewCommentForm
                title={`File comment on ${path}`}
                draftKey={fileDraftKey}
                value={drafts[fileDraftKey] ?? ''}
                error={createErrors[fileDraftKey] ?? null}
                busy={Boolean(createBusyKeys[fileDraftKey])}
                rateLimitActive={rateLimitActive}
                onChange={(val) => onChangeDraft(fileDraftKey, val)}
                onSubmit={() => onCreateComment(file, null, fileDraftKey)}
                onCancel={onCloseFileComposer}
              />
            </div>
          )}

          {nonInlineComments.length > 0 && (
            <div className="rv-file-annotations">
              {nonInlineComments.map((comment) => renderComment(comment, true))}
            </div>
          )}

          {snapshot && !content && !error && (
            <div className="rv-file-loading" role="status" aria-live="off">
              {/* Visibility loads wait for the viewed-state read; if it stalls, the
                  reader can still load this file explicitly. */}
              {loading
                ? 'Loading file diff...'
                : rateLimitActive
                  ? 'Paused during rate-limit cooldown.'
                  : initialViewedPending
                    ? 'Waiting for viewed state before loading.'
                    : 'Loading file diff...'}
              {initialViewedPending && !loading && !rateLimitActive && (
                <button
                  type="button"
                  className="rv-btn rv-btn-secondary rv-btn-sm"
                  onClick={onRetryFile}
                >
                  Load diff
                </button>
              )}
            </div>
          )}

          {error && (
            <div className="rv-file-error" role="alert">
              <span>{error.message}</span>
              <button
                type="button"
                className="rv-btn rv-btn-secondary rv-btn-sm"
                disabled={rateLimitActive}
                onClick={onRetryFile}
              >
                Retry
              </button>
            </div>
          )}

          {content?.placeholder && (
            <div className="rv-placeholder-box">
              <strong>{placeholderTitle(content.placeholder)}</strong>
              <p>
                Line annotations are unavailable for placeholder files; use{' '}
                <em>Comment on file</em> above.
              </p>
            </div>
          )}

          {diffError && (
            <div className="rv-placeholder-box" role="alert">
              <strong>Diff preview unavailable</strong>
              <p>{diffError}</p>
            </div>
          )}

          {lineSelectionError && !activeLineComposer && (
            <div className="rv-file-error" role="alert">
              <span>{lineSelectionError}</span>
              <button
                type="button"
                className="rv-btn rv-btn-ghost rv-btn-sm"
                onClick={() => setLineSelectionError(null)}
              >
                Dismiss
              </button>
            </div>
          )}

          {fileDiff && (
            <div className="rv-pierre-host">
              <FileDiff<LineAnnotationItem>
                fileDiff={fileDiff}
                lineAnnotations={lineAnnotations}
                selectedLines={selectedLinesProp}
                options={{
                  diffStyle,
                  overflow: wrapLines ? 'wrap' : 'scroll',
                  onPostRender: scroller.onPostRender,
                  hunkSeparators: 'line-info',
                  disableFileHeader: true,
                  theme: { dark: 'github-dark', light: 'github-light' },
                  enableLineSelection: Boolean(review && actor),
                  enableGutterUtility: Boolean(review && actor),
                  onGutterUtilityClick: handleRangeSelect,
                  onLineSelectionEnd: handleRangeSelect,
                }}
                renderAnnotation={(annotation) => {
                  const item = annotation.metadata;
                  if (item.kind === 'comment') {
                    return (
                      <div className="rv-inline-annotation">
                        {renderComment(item.comment, false)}
                      </div>
                    );
                  }
                  const lineDraftKey = `new:${item.composer.fileKey}:${item.composer.side}:${item.composer.start}-${item.composer.end}`;
                  return (
                    <div className="rv-inline-annotation">
                      <NewCommentForm
                        title={`Comment on ${item.composer.side === 'old' ? 'Old' : 'New'} L${item.composer.start}${
                          item.composer.end !== item.composer.start
                            ? `–L${item.composer.end}`
                            : ''
                        }`}
                        draftKey={lineDraftKey}
                        value={drafts[lineDraftKey] ?? ''}
                        error={createErrors[lineDraftKey] ?? null}
                        busy={Boolean(createBusyKeys[lineDraftKey])}
                        rateLimitActive={rateLimitActive}
                        onChange={(val) => onChangeDraft(lineDraftKey, val)}
                        onSubmit={() =>
                          onCreateComment(
                            file,
                            {
                              side: item.composer.side,
                              start: item.composer.start,
                              end: item.composer.end,
                            },
                            lineDraftKey,
                          )
                        }
                        onCancel={onCloseLineComposer}
                      />
                    </div>
                  );
                }}
              />
            </div>
          )}

          {fileDiff && (
            <div
              ref={scroller.setBar}
              className="rv-diff-scrollbar"
              role="group"
              aria-label={`Scroll ${path} horizontally`}
              tabIndex={0}
              hidden
            >
              <div className="rv-diff-scrollbar-range" />
            </div>
          )}
        </div>
      )}
    </section>
  );
}

interface NewCommentFormProps {
  title: string;
  draftKey: string;
  value: string;
  error: FormErrorState | null;
  busy: boolean;
  rateLimitActive?: boolean;
  onChange: (value: string) => void;
  onSubmit: () => Promise<void>;
  onCancel: () => void;
}

function NewCommentForm({
  title,
  draftKey,
  value,
  error,
  busy,
  rateLimitActive = false,
  onChange,
  onSubmit,
  onCancel,
}: NewCommentFormProps) {
  const handleFormSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy || rateLimitActive) return;
    await onSubmit();
  };

  return (
    <form className="rv-composer-card" onSubmit={handleFormSubmit}>
      <div className="rv-composer-title">{title}</div>
      <label className="rv-sr-only" htmlFor={`composer-${draftKey}`}>
        {title}
      </label>
      <textarea
        id={`composer-${draftKey}`}
        className="rv-textarea"
        rows={3}
        placeholder="Write feedback..."
        value={value}
        onChange={(event) => onChange(event.target.value)}
        required
      />
      {error && (
        <p className="rv-inline-error" role="alert">
          {error.message}
        </p>
      )}
      <div className="rv-inline-actions">
        <button
          type="submit"
          className="rv-btn rv-btn-primary rv-btn-sm"
          disabled={busy || rateLimitActive}
        >
          {busy ? 'Saving...' : 'Save comment'}
        </button>
        <button
          type="button"
          className="rv-btn rv-btn-ghost rv-btn-sm"
          onClick={onCancel}
          disabled={busy}
        >
          Cancel
        </button>
      </div>
    </form>
  );
}

function placeholderTitle(reason: string): string {
  switch (reason) {
    case 'binary':
      return 'Binary file not shown';
    case 'large':
      return 'Large file (> 1 MiB) omitted';
    case 'large_patch':
      return 'Diff patch exceeds size cap';
    case 'symlink_or_submodule':
      return 'Symlink or submodule entry';
    default:
      return `File content omitted (${reason})`;
  }
}
