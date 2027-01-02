// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type Dispatch,
  type FormEvent,
  type MouseEvent as ReactMouseEvent,
  type MutableRefObject,
  type SetStateAction,
} from 'react';
import type {
  AttachmentView,
  BrowserActor,
  PlanCreatePayload,
  PlanItemKind,
  PlanLines,
  PlanReviewView,
  PlanUnsettledPhase,
  ReviewComment,
  ReviewTarget,
  ReviewVersion,
  StaleComment,
  UnsettledAttempt,
} from '../types.ts';
import { ReviewApiClient, isApiError, type RequestScope } from '../lib/api.ts';
import { formatByteSize, shortCidLabel, splitPlanLines } from '../lib/planUtils.ts';
import { formatCooldownDuration } from '../lib/rateLimit.ts';
import {
  formatStaleSubmitConflictNotice,
  isOwnComment,
  isSameReviewTarget,
  makeReviewScopeKey,
  normalizeSelection,
} from '../lib/reviewState.ts';
import {
  CommentThread,
  type EditBaseline,
  type EditReconcileMode,
  type FormErrorState,
} from './CommentThread.tsx';
import { PlanMarkdown } from './PlanMarkdown.tsx';
import { PlanSidebar } from './PlanSidebar.tsx';
import {
  SubmitBar,
  type SubmitConflictConfirm,
  type SubmitConflictState,
} from './SubmitBar.tsx';

export interface ActivePlanLineComposer {
  itemUrl: string;
  anchor: number;
  start: number;
  end: number;
  revision?: number;
}

export interface PlanWorkspaceProps {
  planUrl: string;
  /** The `?token=` from the plan link; every plan API call sends it back. */
  planToken: string | null;
  publicBase: string;
  client: ReviewApiClient;
  actor: BrowserActor;
  csrfToken: string;
  refreshNonce: number;
  sidebarOpen: boolean;
  hasUnsavedDrafts?: boolean;
  onCloseMobileSidebar: (options?: { restoreFocus?: boolean }) => void;
  onNavigateHome: () => void;
  onPlanTitleChange?: (title: string | null) => void;
  onPlanLoadingChange?: (loading: boolean) => void;
  onPlanHasViewChange?: (hasView: boolean) => void;
  handleApiFailure: (error: unknown, mode?: 'read' | 'file' | 'mutation') => FormErrorState;
  isRateLimitCooldownActive: () => boolean;
  rateLimitActive: boolean;
  rateLimitMode: 'read' | 'file' | 'mutation' | 'session' | null;
  rateLimitRetryAfterSeconds: number | null;
  rateLimitMessage: string | null;
  rateLimitCode: string | null;
  rateLimitSeqRef: MutableRefObject<number>;
  clearRateLimitCooldownSince: (seq: number) => void;
  settleCooldownAfterReload: (seq: number) => void;
  contextEpochRef: MutableRefObject<number>;
  writeEpochRef: MutableRefObject<number>;
  epochControllerRef: MutableRefObject<AbortController>;
  writeControllerRef: MutableRefObject<AbortController>;
  bumpReadEpoch: () => { epoch: number; signal: AbortSignal };
  isCurrentEpoch: (epoch: number, signal?: AbortSignal) => boolean;
  isCurrentWriteEpoch: (epoch: number, signal: AbortSignal) => boolean;
  scopedDrafts: Record<string, Record<string, string>>;
  scopedDraftsRef: MutableRefObject<Record<string, Record<string, string>>>;
  updateScopedDrafts: (
    updater: (
      prev: Record<string, Record<string, string>>,
    ) => Record<string, Record<string, string>>,
  ) => void;
  scopedEditBaselines: Record<string, Record<string, EditBaseline>>;
  scopedEditBaselinesRef: MutableRefObject<Record<string, Record<string, EditBaseline>>>;
  updateScopedEditBaselines: (
    updater: (
      prev: Record<string, Record<string, EditBaseline>>,
    ) => Record<string, Record<string, EditBaseline>>,
  ) => void;
  scopedOpenEdits: Record<string, Record<string, boolean>>;
  setScopedOpenEdits: Dispatch<SetStateAction<Record<string, Record<string, boolean>>>>;
  scopedEditErrors: Record<string, Record<string, FormErrorState>>;
  setScopedEditErrors: Dispatch<SetStateAction<Record<string, Record<string, FormErrorState>>>>;
  scopedDeleteErrors: Record<string, Record<string, FormErrorState>>;
  setScopedDeleteErrors: Dispatch<SetStateAction<Record<string, Record<string, FormErrorState>>>>;
  scopedOpenReplies: Record<string, Record<string, boolean>>;
  setScopedOpenReplies: Dispatch<SetStateAction<Record<string, Record<string, boolean>>>>;
  scopedReplyErrors: Record<string, Record<string, FormErrorState>>;
  setScopedReplyErrors: Dispatch<SetStateAction<Record<string, Record<string, FormErrorState>>>>;
  scopedCompleteErrors: Record<string, Record<string, FormErrorState>>;
  setScopedCompleteErrors: Dispatch<SetStateAction<Record<string, Record<string, FormErrorState>>>>;
  draftIdempotencyKey: (scope: string, draftKey: string, body: string) => string;
  dropIdempotencyKey: (scope: string, draftKey: string, committedKey: string | null) => void;
  rememberUnsettledKey: (
    scope: string,
    draftKey: string,
    key: string,
    body: string,
    draftsGeneration: number,
    planPayloads?: PlanCreatePayload[],
    planPhase?: PlanUnsettledPhase,
  ) => void;
  unsettledKeys: Record<string, Record<string, UnsettledAttempt[]>>;
  unsettledKeysRef: MutableRefObject<Record<string, Record<string, UnsettledAttempt[]>>>;
  draftsGenerationRef: MutableRefObject<number>;
}

function writeMayHaveCommitted(error: unknown): boolean {
  return !isApiError(error) || error.status >= 500;
}

function samePlanLines(a?: PlanLines, b?: PlanLines): boolean {
  if (!a && !b) return true;
  if (!a || !b) return false;
  return a.start === b.start && a.end === b.end;
}

function samePlanCreatePayload(a: PlanCreatePayload, b: PlanCreatePayload): boolean {
  return (
    a.generation === b.generation &&
    a.body === b.body &&
    a.item_url === b.item_url &&
    a.revision === b.revision &&
    samePlanLines(a.lines, b.lines)
  );
}

function prependPlanPayload(
  existing: readonly PlanCreatePayload[] | undefined,
  next: PlanCreatePayload,
): PlanCreatePayload[] {
  const rest = (existing ?? []).filter((entry) => !samePlanCreatePayload(entry, next));
  return [next, ...rest];
}

function findUnsettledPlanAttempt(
  unsettledMap: Record<string, Record<string, UnsettledAttempt[]>>,
  scope: string | null,
  draftKey: string,
  body: string,
  generation: string | null,
  itemUrl: string,
  lines?: PlanLines,
): UnsettledAttempt | null {
  if (!scope || !generation || !body.trim()) return null;
  const attempts = unsettledMap[scope]?.[draftKey] ?? [];
  return (
    attempts.find(
      (attempt) =>
        attempt.body === body &&
        (attempt.planPayloads?.length ?? 0) > 0 &&
        attempt.planPayloads!.every(
          (payload) =>
            payload.generation === generation &&
            payload.item_url === itemUrl &&
            samePlanLines(payload.lines, lines),
        ),
    ) ?? null
  );
}

function lineDraftKey(itemUrl: string, start: number, end: number): string {
  return `new-lines:${itemUrl}:${start}-${end}`;
}

function itemDraftKey(itemUrl: string): string {
  return `new-item:${itemUrl}`;
}

function attachmentDraftKey(attachmentUrl: string): string {
  return `new-att:${attachmentUrl}`;
}

function parseLineDraftKey(key: string): ActivePlanLineComposer | null {
  if (!key.startsWith('new-lines:')) return null;
  const rest = key.slice('new-lines:'.length);
  const lastColon = rest.lastIndexOf(':');
  if (lastColon <= 0) return null;
  const itemUrl = rest.slice(0, lastColon);
  const rangePart = rest.slice(lastColon + 1);
  const match = rangePart.match(/^(\d+)-(\d+)$/);
  if (!match) return null;
  const start = Number(match[1]);
  const end = Number(match[2]);
  if (start < 1 || end < start) return null;
  return { itemUrl, anchor: start, start, end };
}

export function PlanWorkspace({
  planUrl,
  planToken,
  publicBase,
  client,
  actor,
  csrfToken,
  refreshNonce,
  sidebarOpen,
  hasUnsavedDrafts = false,
  onCloseMobileSidebar,
  onNavigateHome,
  onPlanTitleChange,
  onPlanLoadingChange,
  onPlanHasViewChange,
  handleApiFailure,
  isRateLimitCooldownActive,
  rateLimitActive,
  rateLimitMode,
  rateLimitRetryAfterSeconds,
  rateLimitMessage,
  rateLimitCode,
  rateLimitSeqRef,
  clearRateLimitCooldownSince,
  settleCooldownAfterReload,
  contextEpochRef,
  writeEpochRef,
  epochControllerRef,
  writeControllerRef,
  bumpReadEpoch,
  isCurrentEpoch,
  isCurrentWriteEpoch,
  scopedDrafts,
  scopedDraftsRef,
  updateScopedDrafts,
  scopedEditBaselines,
  scopedEditBaselinesRef,
  updateScopedEditBaselines,
  scopedOpenEdits,
  setScopedOpenEdits,
  scopedEditErrors,
  setScopedEditErrors,
  scopedDeleteErrors,
  setScopedDeleteErrors,
  scopedOpenReplies,
  setScopedOpenReplies,
  scopedReplyErrors,
  setScopedReplyErrors,
  scopedCompleteErrors,
  setScopedCompleteErrors,
  draftIdempotencyKey,
  dropIdempotencyKey,
  rememberUnsettledKey,
  unsettledKeys,
  unsettledKeysRef,
  draftsGenerationRef,
}: PlanWorkspaceProps) {
  const [planView, setPlanView] = useState<PlanReviewView | null>(null);
  const [planLoading, setPlanLoading] = useState(false);
  const [planError, setPlanError] = useState<FormErrorState | null>(null);
  const [selectedUrl, setSelectedUrl] = useState<string | null>(planUrl);
  const [viewModes, setViewModes] = useState<Record<string, 'source' | 'rendered'>>({});
  const [selectedSubmitIds, setSelectedSubmitIds] = useState<Set<string>>(() => new Set());
  const [submitBusy, setSubmitBusy] = useState(false);
  const [submitError, setSubmitError] = useState<FormErrorState | null>(null);
  const [submitConflict, setSubmitConflict] = useState<SubmitConflictState | null>(null);
  const submitConflictRef = useRef<SubmitConflictState | null>(null);

  const setActiveSubmitConflict = useCallback((next: SubmitConflictState | null) => {
    submitConflictRef.current = next;
    setSubmitConflict(next);
  }, []);

  const [openItemComposers, setOpenItemComposers] = useState<Record<string, boolean>>({});
  const [openAttachmentComposers, setOpenAttachmentComposers] = useState<Record<string, boolean>>({});
  const [lineComposers, setLineComposers] = useState<Record<string, ActivePlanLineComposer | null>>(
    {},
  );
  const [createBusyKeys, setCreateBusyKeys] = useState<Record<string, boolean>>({});
  const [scopedCreateErrors, setScopedCreateErrors] = useState<
    Record<string, Record<string, FormErrorState>>
  >({});
  const [editBusyIds, setEditBusyIds] = useState<Record<string, boolean>>({});
  const [deleteBusyIds, setDeleteBusyIds] = useState<Record<string, boolean>>({});
  const [replyBusyIds, setReplyBusyIds] = useState<Record<string, boolean>>({});
  const [completeBusyIds, setCompleteBusyIds] = useState<Record<string, boolean>>({});

  const [dragSelection, setDragSelection] = useState<{
    itemUrl: string;
    anchor: number;
    current: number;
    revision: number;
  } | null>(null);

  const initializedGenRef = useRef<string | null>(null);
  const explicitSelectionTouchedRef = useRef<Set<string>>(new Set());
  const reviewRevisionRef = useRef<number | null>(null);
  const reviewGenRef = useRef<string | null>(null);
  const reviewCommentsRef = useRef<ReviewComment[]>([]);
  const writeBusyTokenRef = useRef<Record<string, object>>({});
  const readBusyTokenRef = useRef<Record<string, object>>({});
  const pendingReloadRef = useRef(false);
  const mountedRef = useRef(true);
  const planLoadSeqRef = useRef(0);
  const cardNodesRef = useRef<Map<string, HTMLElement>>(new Map());

  const target: ReviewTarget = useMemo(
    () => ({ kind: 'plan', plan_url: planUrl, token: planToken }),
    [planUrl, planToken],
  );
  const visiblePlanView = rateLimitMode === 'read' ? null : planView;
  const reviewVersion = visiblePlanView?.review ?? null;
  const generation = reviewVersion?.review.generation ?? null;
  const planScopeKey = useMemo(
    () => makeReviewScopeKey(actor.github_user_id, target, generation),
    [actor.github_user_id, target, generation],
  );

  const registerCardNode = useCallback((url: string, node: HTMLElement | null) => {
    if (node) {
      cardNodesRef.current.set(url, node);
    } else {
      cardNodesRef.current.delete(url);
    }
  }, []);

  const syncSelectionForReview = useCallback(
    (nextReview: ReviewVersion, actorId: number) => {
      const nextGen = nextReview.review.generation;
      if (initializedGenRef.current !== nextGen) {
        initializedGenRef.current = nextGen;
        explicitSelectionTouchedRef.current = new Set();
        const existingReady = nextReview.review.reviewers[String(actorId)];
        if (existingReady) {
          setSelectedSubmitIds(new Set(existingReady.selected.map((item) => item.id)));
        } else {
          const ownIds = nextReview.review.comments
            .filter((c) => c.author.kind === 'github' && c.author.github_user_id === actorId)
            .map((c) => c.id);
          setSelectedSubmitIds(new Set(ownIds));
        }
        return;
      }

      setSelectedSubmitIds((prev) => {
        const ownIds = new Set(
          nextReview.review.comments
            .filter((c) => c.author.kind === 'github' && c.author.github_user_id === actorId)
            .map((c) => c.id),
        );
        const filtered = new Set<string>();
        for (const id of prev) {
          if (ownIds.has(id)) {
            filtered.add(id);
          }
        }
        return filtered;
      });
    },
    [],
  );

  const resetReadEpochBusyState = useCallback(() => {
    readBusyTokenRef.current = {};
    setEditBusyIds({});
    setDeleteBusyIds({});
    setCompleteBusyIds({});
    setSubmitBusy(false);
  }, []);

  const applyReviewOnly = useCallback(
    (nextReview: ReviewVersion, options?: { syncSelection?: boolean }) => {
      if (
        reviewGenRef.current === nextReview.review.generation &&
        reviewRevisionRef.current !== null &&
        nextReview.revision < reviewRevisionRef.current
      ) {
        return false;
      }
      reviewGenRef.current = nextReview.review.generation;
      reviewRevisionRef.current = nextReview.revision;
      reviewCommentsRef.current = nextReview.review.comments;
      setPlanView((prev) => (prev ? { ...prev, review: nextReview } : prev));
      const prevConflict = submitConflictRef.current;
      if (
        prevConflict &&
        (prevConflict.generation !== nextReview.review.generation ||
          prevConflict.refreshedRevision !== nextReview.revision)
      ) {
        setActiveSubmitConflict(null);
        setSubmitError(
          formatStaleSubmitConflictNotice(
            prevConflict,
            nextReview.review.generation,
            nextReview.revision,
          ),
        );
      }
      if (options?.syncSelection !== false) {
        syncSelectionForReview(nextReview, actor.github_user_id);
      }
      return true;
    },
    [actor.github_user_id, setActiveSubmitConflict, syncSelectionForReview],
  );

  const applyFullPlanView = useCallback(
    (nextView: PlanReviewView, options?: { preserveError?: boolean }) => {
      const nextReview = nextView.review;
      if (
        reviewGenRef.current === nextReview.review.generation &&
        reviewRevisionRef.current !== null &&
        nextReview.revision < reviewRevisionRef.current
      ) {
        return false;
      }
      reviewGenRef.current = nextReview.review.generation;
      reviewRevisionRef.current = nextReview.revision;
      reviewCommentsRef.current = nextReview.review.comments;
      setPlanView(nextView);
      const prevConflict = submitConflictRef.current;
      if (
        prevConflict &&
        (prevConflict.generation !== nextReview.review.generation ||
          prevConflict.refreshedRevision !== nextReview.revision)
      ) {
        setActiveSubmitConflict(null);
        setSubmitError(
          formatStaleSubmitConflictNotice(
            prevConflict,
            nextReview.review.generation,
            nextReview.revision,
          ),
        );
      }
      if (!options?.preserveError) {
        setPlanError(null);
      }
      syncSelectionForReview(nextReview, actor.github_user_id);
      const indexItem = nextView.items.find((item) => item.kind === 'index');
      onPlanTitleChange?.(indexItem?.title ?? null);
      return true;
    },
    [actor.github_user_id, onPlanTitleChange, setActiveSubmitConflict, syncSelectionForReview],
  );

  const executePlanLoad = useCallback(
    async ({ bumpEpoch }: { bumpEpoch: boolean }) => {
      pendingReloadRef.current = false;
      if (bumpEpoch) {
        resetReadEpochBusyState();
      }
      const loadSeq = ++planLoadSeqRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const { epoch: capturedEpoch, signal: epochSignal } = bumpEpoch
        ? bumpReadEpoch()
        : {
            epoch: contextEpochRef.current,
            signal: epochControllerRef.current.signal,
          };
      setPlanLoading(true);
      onPlanLoadingChange?.(true);
      setPlanError(null);

      try {
        const view = await client.getPlanReview(planUrl, planToken, epochSignal);
        if (!isCurrentEpoch(capturedEpoch, epochSignal) || planLoadSeqRef.current !== loadSeq) {
          return;
        }
        if (!isSameReviewTarget(view.review.review.target, target)) return;

        if (!applyFullPlanView(view)) {
          return;
        }
        settleCooldownAfterReload(capturedCooldownSeq);
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal) || planLoadSeqRef.current !== loadSeq) {
          return;
        }
        const formatted = handleApiFailure(error, 'read');
        if (!isCurrentEpoch(capturedEpoch, epochSignal) || planLoadSeqRef.current !== loadSeq) {
          return;
        }
        setPlanError(formatted);
      } finally {
        if (planLoadSeqRef.current === loadSeq) {
          setPlanLoading(false);
          onPlanLoadingChange?.(false);
        }
      }
    },
    [
      client,
      planUrl,
      planToken,
      target,
      resetReadEpochBusyState,
      rateLimitSeqRef,
      bumpReadEpoch,
      contextEpochRef,
      epochControllerRef,
      isCurrentEpoch,
      applyFullPlanView,
      onPlanLoadingChange,
      settleCooldownAfterReload,
      handleApiFailure,
    ],
  );

  const loadPlan = useCallback(async () => {
    if (isRateLimitCooldownActive()) {
      // Queue the read so the plan loads when the cooldown ends; otherwise a plan opened (or
      // remounted for a new token) during a cooldown stays on its loading state.
      pendingReloadRef.current = true;
      return;
    }
    await executePlanLoad({ bumpEpoch: true });
  }, [isRateLimitCooldownActive, executePlanLoad]);

  useEffect(() => {
    onPlanHasViewChange?.(visiblePlanView !== null);
  }, [visiblePlanView, onPlanHasViewChange]);

  useEffect(() => {
    let active = true;
    void (async () => {
      await Promise.resolve();
      if (active) {
        await loadPlan();
      }
    })();
    return () => {
      active = false;
    };
  }, [refreshNonce, loadPlan, isRateLimitCooldownActive]);

  // Keep unmount-only (`[]`): plan-to-plan navigation remounts by key without bumping context
  // epoch, and parent callback identity changes must not invalidate in-flight loads.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      planLoadSeqRef.current += 1;
    };
  }, []);

  useEffect(() => {
    return () => {
      onPlanTitleChange?.(null);
      onPlanLoadingChange?.(false);
      onPlanHasViewChange?.(false);
    };
  }, [onPlanTitleChange, onPlanLoadingChange, onPlanHasViewChange]);

  const reloadPlanAfterMutation = useCallback(async () => {
    if (isRateLimitCooldownActive()) {
      pendingReloadRef.current = true;
      return;
    }
    await executePlanLoad({ bumpEpoch: false });
  }, [isRateLimitCooldownActive, executePlanLoad]);

  useEffect(() => {
    if (!pendingReloadRef.current || rateLimitActive || isRateLimitCooldownActive()) {
      return;
    }
    let active = true;
    void (async () => {
      await Promise.resolve();
      if (!active || !pendingReloadRef.current || rateLimitActive || isRateLimitCooldownActive()) {
        return;
      }
      pendingReloadRef.current = false;
      if (rateLimitMode === 'read' || planView === null) {
        await loadPlan();
      } else {
        await reloadPlanAfterMutation();
      }
    })();
    return () => {
      active = false;
    };
  }, [
    rateLimitActive,
    rateLimitMode,
    planView,
    isRateLimitCooldownActive,
    loadPlan,
    reloadPlanAfterMutation,
  ]);

  const migrateLineDraft = useCallback(
    (itemUrl: string, oldStart: number, oldEnd: number, newStart: number, newEnd: number) => {
      if (!planScopeKey) return;
      const oldKey = lineDraftKey(itemUrl, oldStart, oldEnd);
      const newKey = lineDraftKey(itemUrl, newStart, newEnd);
      if (oldKey === newKey) return;
      const existingDraft = scopedDraftsRef.current[planScopeKey]?.[oldKey];
      if (existingDraft === undefined) return;
      updateScopedDrafts((prev) => {
        const bucket = { ...prev[planScopeKey] };
        delete bucket[oldKey];
        bucket[newKey] = existingDraft;
        return { ...prev, [planScopeKey]: bucket };
      });
    },
    [planScopeKey, scopedDraftsRef, updateScopedDrafts],
  );

  const drafts = useMemo(
    () => (planScopeKey ? (scopedDrafts[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedDrafts],
  );
  const createErrors = useMemo(
    () => (planScopeKey ? (scopedCreateErrors[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedCreateErrors],
  );
  const openEdits = useMemo(
    () => (planScopeKey ? (scopedOpenEdits[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedOpenEdits],
  );
  const editBaselines = useMemo(
    () => (planScopeKey ? (scopedEditBaselines[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedEditBaselines],
  );
  const editErrors = useMemo(
    () => (planScopeKey ? (scopedEditErrors[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedEditErrors],
  );
  const deleteErrors = useMemo(
    () => (planScopeKey ? (scopedDeleteErrors[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedDeleteErrors],
  );
  const openReplies = useMemo(
    () => (planScopeKey ? (scopedOpenReplies[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedOpenReplies],
  );
  const replyErrors = useMemo(
    () => (planScopeKey ? (scopedReplyErrors[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedReplyErrors],
  );
  const completeErrors = useMemo(
    () => (planScopeKey ? (scopedCompleteErrors[planScopeKey] ?? {}) : {}),
    [planScopeKey, scopedCompleteErrors],
  );

  // Restore any active line composers from surviving drafts (e.g. after 401/CSRF recovery)
  const effectiveLineComposers = useMemo(() => {
    const merged: Record<string, ActivePlanLineComposer | null> = { ...lineComposers };
    for (const [key, val] of Object.entries(drafts)) {
      if (val.length === 0) continue;
      const parsed = parseLineDraftKey(key);
      if (parsed && !merged[parsed.itemUrl]) {
        merged[parsed.itemUrl] = parsed;
      }
    }
    return merged;
  }, [lineComposers, drafts]);

  const handleChangeDraft = useCallback(
    (key: string, value: string) => {
      if (!planScopeKey) return;
      updateScopedDrafts((prev) => ({
        ...prev,
        [planScopeKey]: {
          ...prev[planScopeKey],
          [key]: value,
        },
      }));
    },
    [planScopeKey, updateScopedDrafts],
  );

  const clearDraftKey = useCallback(
    (scope: string, key: string) => {
      updateScopedDrafts((prev) => {
        const bucket = prev[scope];
        if (!bucket || !(key in bucket)) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[key];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [updateScopedDrafts],
  );

  const clearCreateError = useCallback((scope: string, key: string) => {
    setScopedCreateErrors((prev) => {
      const bucket = prev[scope];
      if (!bucket?.[key]) return prev;
      const nextBucket = { ...bucket };
      delete nextBucket[key];
      return { ...prev, [scope]: nextBucket };
    });
  }, []);

  const isLineComposerBusy = useCallback(
    (itemUrl: string) => {
      const existing = effectiveLineComposers[itemUrl];
      return Boolean(
        existing && createBusyKeys[lineDraftKey(itemUrl, existing.start, existing.end)],
      );
    },
    [effectiveLineComposers, createBusyKeys],
  );

  const moveLineComposer = useCallback(
    (itemUrl: string, anchor: number, start: number, end: number, revision: number) => {
      const existing = effectiveLineComposers[itemUrl];
      if (existing) {
        migrateLineDraft(itemUrl, existing.start, existing.end, start, end);
        if (planScopeKey) {
          clearCreateError(planScopeKey, lineDraftKey(itemUrl, existing.start, existing.end));
        }
      }
      if (planScopeKey) {
        clearCreateError(planScopeKey, lineDraftKey(itemUrl, start, end));
      }
      setLineComposers((prev) => ({
        ...prev,
        [itemUrl]: { itemUrl, anchor, start, end, revision },
      }));
    },
    [effectiveLineComposers, migrateLineDraft, planScopeKey, clearCreateError],
  );

  // Drag line selection completion on mouseup
  useEffect(() => {
    if (!dragSelection) return;
    const onMouseUp = () => {
      const { itemUrl, anchor, current, revision } = dragSelection;
      setDragSelection(null);
      if (current === anchor || isLineComposerBusy(itemUrl)) {
        return;
      }
      moveLineComposer(
        itemUrl,
        anchor,
        Math.min(anchor, current),
        Math.max(anchor, current),
        revision,
      );
    };
    window.addEventListener('mouseup', onMouseUp);
    return () => window.removeEventListener('mouseup', onMouseUp);
  }, [dragSelection, isLineComposerBusy, moveLineComposer]);

  const handleSelectSidebarTarget = useCallback(
    (url: string, options?: { focusCard?: boolean }) => {
      setSelectedUrl(url);
      const node = cardNodesRef.current.get(url);
      if (node) {
        node.scrollIntoView?.({ behavior: 'smooth', block: 'start' });
        if (options?.focusCard) {
          node.focus?.({ preventScroll: true });
        }
      }
    },
    [],
  );

  const handleLineMouseDown = useCallback(
    (
      itemUrl: string,
      lineNumber: number,
      itemRevision: number,
      event: ReactMouseEvent<HTMLButtonElement>,
    ) => {
      if (event.button !== 0 || event.shiftKey || isLineComposerBusy(itemUrl)) return;
      setDragSelection({
        itemUrl,
        anchor: lineNumber,
        current: lineNumber,
        revision: itemRevision,
      });
    },
    [isLineComposerBusy],
  );

  const handleLineMouseEnter = useCallback(
    (itemUrl: string, lineNumber: number) => {
      setDragSelection((prev) =>
        prev && prev.itemUrl === itemUrl ? { ...prev, current: lineNumber } : prev,
      );
    },
    [],
  );

  const handleLineClick = useCallback(
    (
      itemUrl: string,
      lineNumber: number,
      itemRevision: number,
      event: ReactMouseEvent<HTMLButtonElement>,
    ) => {
      if (isLineComposerBusy(itemUrl)) {
        return;
      }
      const existing = effectiveLineComposers[itemUrl];
      if (event.shiftKey && existing) {
        const anchor = existing.anchor;
        moveLineComposer(
          itemUrl,
          anchor,
          Math.min(anchor, lineNumber),
          Math.max(anchor, lineNumber),
          itemRevision,
        );
      } else {
        moveLineComposer(itemUrl, lineNumber, lineNumber, lineNumber, itemRevision);
      }
    },
    [isLineComposerBusy, effectiveLineComposers, moveLineComposer],
  );

  const handleCloseLineComposer = useCallback(
    (composer: ActivePlanLineComposer) => {
      setLineComposers((prev) => ({ ...prev, [composer.itemUrl]: null }));
      if (planScopeKey) {
        const key = lineDraftKey(composer.itemUrl, composer.start, composer.end);
        clearDraftKey(planScopeKey, key);
        clearCreateError(planScopeKey, key);
      }
    },
    [planScopeKey, clearDraftKey, clearCreateError],
  );

  const handleCreatePlanComment = useCallback(
    async (params: {
      itemUrl: string;
      revision?: number;
      expectedCurrentRevision?: number;
      lines?: PlanLines;
      draftKey: string;
      forceReplayOriginal?: boolean;
      closeOnSuccess: () => void;
    }) => {
      if (!generation || !planScopeKey || isRateLimitCooldownActive()) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedWriteEpoch = writeEpochRef.current;
      const writeSignal = writeControllerRef.current.signal;
      const capturedScope = planScopeKey;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const body = scopedDraftsRef.current[capturedScope]?.[params.draftKey] ?? '';
      if (!body.trim()) return;
      const unsettledAttempt = findUnsettledPlanAttempt(
        unsettledKeysRef.current,
        capturedScope,
        params.draftKey,
        body,
        generation,
        params.itemUrl,
        params.lines,
      );
      const activeCandidate = unsettledAttempt?.planPayloads?.[0];
      const shouldReplayOriginal =
        Boolean(activeCandidate) &&
        (Boolean(params.forceReplayOriginal) ||
          (unsettledAttempt?.planPhase ?? 'retry_original') !== 'rebase');
      if (
        !shouldReplayOriginal &&
        params.expectedCurrentRevision !== undefined &&
        params.revision !== params.expectedCurrentRevision
      ) {
        return;
      }
      const requestPayload: PlanCreatePayload =
        shouldReplayOriginal && activeCandidate
          ? activeCandidate
          : {
              generation,
              body,
              item_url: params.itemUrl,
              revision: params.revision,
              lines: params.lines,
            };
      const idempotencyKey =
        unsettledAttempt?.key ?? draftIdempotencyKey(capturedScope, params.draftKey, body);
      const capturedDraftsGeneration = draftsGenerationRef.current;
      const writeIsCurrent = () => isCurrentWriteEpoch(capturedWriteEpoch, writeSignal);
      const reviewIsCurrent = () =>
        isCurrentEpoch(capturedEpoch, epochSignal) ||
        (reviewGenRef.current !== null && reviewGenRef.current === generation);
      const recordUncertainPayload = () => {
        const preservedPayloads = prependPlanPayload(
          unsettledAttempt?.planPayloads,
          requestPayload,
        );
        const preservedPhase: PlanUnsettledPhase =
          unsettledAttempt?.planPhase === 'reconcile_original'
            ? 'reconcile_original'
            : 'retry_original';
        rememberUnsettledKey(
          capturedScope,
          params.draftKey,
          idempotencyKey,
          body,
          capturedDraftsGeneration,
          preservedPayloads,
          preservedPhase,
        );
      };

      const busyToken = {};
      writeBusyTokenRef.current[`create:${params.draftKey}`] = busyToken;
      setCreateBusyKeys((prev) => ({ ...prev, [params.draftKey]: true }));
      clearCreateError(capturedScope, params.draftKey);

      try {
        const nextReview = await client.createPlanComment(
          planUrl,
          planToken,
          requestPayload,
          { csrfToken, signal: writeSignal },
          idempotencyKey,
        );
        if (!writeIsCurrent()) {
          recordUncertainPayload();
          return;
        }
        if (!isSameReviewTarget(nextReview.review.target, target)) return;
        dropIdempotencyKey(capturedScope, params.draftKey, idempotencyKey);

        const createdId =
          typeof nextReview.comment_id === 'string' &&
          nextReview.review.comments.some((c) => c.id === nextReview.comment_id)
            ? nextReview.comment_id
            : null;

        if (reviewIsCurrent()) {
          const applied = applyReviewOnly(nextReview);
          const sameGeneration = nextReview.review.generation === reviewGenRef.current;
          const createdVisibleOwn =
            createdId !== null &&
            reviewCommentsRef.current.some(
              (c) => c.id === createdId && isOwnComment(c, actor),
            );
          if (
            (applied || sameGeneration) &&
            createdId &&
            createdVisibleOwn &&
            !explicitSelectionTouchedRef.current.has(createdId)
          ) {
            setSelectedSubmitIds((prev) => {
              const next = new Set(prev);
              next.add(createdId);
              return next;
            });
          }
          setActiveSubmitConflict(null);
        }

        const latestDraft = scopedDraftsRef.current[capturedScope]?.[params.draftKey];
        const hasNewerDraft = latestDraft !== undefined && latestDraft !== body;
        if (!hasNewerDraft) {
          clearDraftKey(capturedScope, params.draftKey);
          params.closeOnSuccess();
        }
        clearRateLimitCooldownSince(capturedCooldownSeq);
        void reloadPlanAfterMutation();
      } catch (error) {
        if (writeMayHaveCommitted(error)) {
          recordUncertainPayload();
        }
        if (!writeIsCurrent()) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!writeIsCurrent()) return;
        if (isApiError(error) && error.code === 'idempotency_key_reused') {
          if (
            capturedDraftsGeneration === draftsGenerationRef.current &&
            (unsettledAttempt?.planPayloads?.length ?? 0) > 0 &&
            unsettledAttempt?.key === idempotencyKey
          ) {
            const candidates = unsettledAttempt.planPayloads!;
            if (unsettledAttempt.planPhase === 'rebase' && !params.forceReplayOriginal) {
              // An explicit rebase collided with a late-committed earlier payload. Keep all
              // uncertain payloads so the user can acknowledge the saved comment without duplicating.
              rememberUnsettledKey(
                capturedScope,
                params.draftKey,
                idempotencyKey,
                body,
                capturedDraftsGeneration,
                candidates,
                'reconcile_original',
              );
            } else {
              // Replaying candidates[0] itself collided: discard it and advance to the next
              // uncertain payload if any, or drop pinned payloads when none remain so the UI cannot loop.
              const remaining = candidates.slice(1);
              if (remaining.length > 0) {
                rememberUnsettledKey(
                  capturedScope,
                  params.draftKey,
                  idempotencyKey,
                  body,
                  capturedDraftsGeneration,
                  remaining,
                  'reconcile_original',
                );
              } else {
                rememberUnsettledKey(
                  capturedScope,
                  params.draftKey,
                  idempotencyKey,
                  body,
                  capturedDraftsGeneration,
                );
              }
            }
          }
          dropIdempotencyKey(capturedScope, params.draftKey, null);
          void reloadPlanAfterMutation();
        } else if (
          !writeMayHaveCommitted(error) &&
          isApiError(error) &&
          ![401, 403, 429].includes(error.status) &&
          capturedDraftsGeneration === draftsGenerationRef.current
        ) {
          const existingAttempt = (
            unsettledKeysRef.current[capturedScope]?.[params.draftKey] ?? []
          ).find((attempt) => attempt.key === idempotencyKey);
          if (existingAttempt) {
            if (existingAttempt.planPayloads?.length) {
              // Keep all uncertain payloads alongside the uncertain key while advancing to
              // 'rebase' so explicit rebase uses the current rev and can still reconcile on 422.
              rememberUnsettledKey(
                capturedScope,
                params.draftKey,
                idempotencyKey,
                body,
                capturedDraftsGeneration,
                existingAttempt.planPayloads,
                'rebase',
              );
            } else {
              rememberUnsettledKey(
                capturedScope,
                params.draftKey,
                idempotencyKey,
                body,
                capturedDraftsGeneration,
              );
            }
          } else {
            // A definitive non-auth/non-rate-limit 4xx on the first attempt proves it did not commit.
            dropIdempotencyKey(capturedScope, params.draftKey, idempotencyKey);
          }
        }
        setScopedCreateErrors((prev) => ({
          ...prev,
          [capturedScope]: {
            ...prev[capturedScope],
            [params.draftKey]: formatted,
          },
        }));
        if (isApiError(error) && error.status === 409) {
          // Keep the user's draft intact and reload the updated plan items/revisions.
          void reloadPlanAfterMutation();
        }
      } finally {
        if (writeBusyTokenRef.current[`create:${params.draftKey}`] === busyToken) {
          delete writeBusyTokenRef.current[`create:${params.draftKey}`];
          setCreateBusyKeys((prev) => ({ ...prev, [params.draftKey]: false }));
        }
      }
    },
    [
      generation,
      planScopeKey,
      isRateLimitCooldownActive,
      contextEpochRef,
      epochControllerRef,
      writeEpochRef,
      writeControllerRef,
      rateLimitSeqRef,
      scopedDraftsRef,
      unsettledKeysRef,
      draftIdempotencyKey,
      draftsGenerationRef,
      isCurrentWriteEpoch,
      clearCreateError,
      client,
      planUrl,
      planToken,
      csrfToken,
      rememberUnsettledKey,
      target,
      dropIdempotencyKey,
      isCurrentEpoch,
      applyReviewOnly,
      setActiveSubmitConflict,
      actor,
      clearDraftKey,
      clearRateLimitCooldownSince,
      reloadPlanAfterMutation,
      handleApiFailure,
    ],
  );

  const handleOpenEdit = useCallback(
    (comment: ReviewComment) => {
      if (!planScopeKey) return;
      const scope = planScopeKey;
      const key = `edit:${comment.id}`;
      updateScopedDrafts((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [key]: prev[scope]?.[key] ?? comment.body,
        },
      }));
      updateScopedEditBaselines((prev) => {
        if (prev[scope]?.[comment.id]) return prev;
        return {
          ...prev,
          [scope]: {
            ...prev[scope],
            [comment.id]: {
              contentVersion: comment.content_version,
              body: comment.body,
            },
          },
        };
      });
      setScopedOpenEdits((prev) => ({
        ...prev,
        [scope]: { ...prev[scope], [comment.id]: true },
      }));
      setScopedEditErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [planScopeKey, updateScopedDrafts, updateScopedEditBaselines, setScopedOpenEdits, setScopedEditErrors],
  );

  const handleSaveEdit = useCallback(
    async (comment: ReviewComment) => {
      if (!generation || !planScopeKey || isRateLimitCooldownActive()) return;
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const capturedScope = planScopeKey;
      const key = `edit:${comment.id}`;
      const body = scopedDraftsRef.current[capturedScope]?.[key] ?? comment.body;
      const expectedContentVersion =
        scopedEditBaselinesRef.current[capturedScope]?.[comment.id]?.contentVersion ??
        comment.content_version;
      const scope: RequestScope = { csrfToken, signal: epochSignal };
      const busyKey = `edit:${comment.id}`;
      const busyToken = {};
      readBusyTokenRef.current[busyKey] = busyToken;

      setEditBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setScopedEditErrors((prev) => {
        const bucket = prev[capturedScope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [capturedScope]: nextBucket };
      });
      try {
        const nextReview = await client.editComment(
          target,
          comment.id,
          { generation, content_version: expectedContentVersion, body },
          scope,
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, target)) return;

        applyReviewOnly(nextReview);
        const saved = nextReview.review.comments.find((c) => c.id === comment.id);
        const latestDraft = scopedDraftsRef.current[capturedScope]?.[key];
        const hasNewerDraft = latestDraft !== undefined && latestDraft !== body;
        if (hasNewerDraft) {
          const nextBaseline: EditBaseline = saved
            ? { contentVersion: saved.content_version, body: saved.body }
            : { contentVersion: expectedContentVersion + 1, body };
          updateScopedEditBaselines((prev) => ({
            ...prev,
            [capturedScope]: { ...prev[capturedScope], [comment.id]: nextBaseline },
          }));
        } else {
          setScopedOpenEdits((prev) => ({
            ...prev,
            [capturedScope]: { ...prev[capturedScope], [comment.id]: false },
          }));
          clearDraftKey(capturedScope, key);
          updateScopedEditBaselines((prev) => {
            const bucket = prev[capturedScope];
            if (!bucket || !(comment.id in bucket)) return prev;
            const nextBucket = { ...bucket };
            delete nextBucket[comment.id];
            return { ...prev, [capturedScope]: nextBucket };
          });
        }
        setActiveSubmitConflict(null);
        clearRateLimitCooldownSince(capturedCooldownSeq);
        void reloadPlanAfterMutation();
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setScopedEditErrors((prev) => ({
          ...prev,
          [capturedScope]: { ...prev[capturedScope], [comment.id]: formatted },
        }));
        if (isApiError(error) && error.status === 409) {
          void reloadPlanAfterMutation();
        }
      } finally {
        if (readBusyTokenRef.current[busyKey] === busyToken) {
          delete readBusyTokenRef.current[busyKey];
          setEditBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      generation,
      planScopeKey,
      isRateLimitCooldownActive,
      contextEpochRef,
      epochControllerRef,
      rateLimitSeqRef,
      scopedDraftsRef,
      scopedEditBaselinesRef,
      csrfToken,
      setScopedEditErrors,
      client,
      isCurrentEpoch,
      target,
      applyReviewOnly,
      setActiveSubmitConflict,
      updateScopedEditBaselines,
      setScopedOpenEdits,
      clearDraftKey,
      clearRateLimitCooldownSince,
      reloadPlanAfterMutation,
      handleApiFailure,
    ],
  );

  const handleReconcileEdit = useCallback(
    (comment: ReviewComment, mode: EditReconcileMode) => {
      if (!planScopeKey) return;
      const scope = planScopeKey;
      const key = `edit:${comment.id}`;
      updateScopedEditBaselines((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [comment.id]: { contentVersion: comment.content_version, body: comment.body },
        },
      }));
      if (mode === 'use-latest') {
        updateScopedDrafts((prev) => ({
          ...prev,
          [scope]: { ...prev[scope], [key]: comment.body },
        }));
      }
      setScopedEditErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [planScopeKey, updateScopedEditBaselines, updateScopedDrafts, setScopedEditErrors],
  );

  const handleCancelEdit = useCallback(
    (commentId: string) => {
      if (!planScopeKey) return;
      const scope = planScopeKey;
      setScopedOpenEdits((prev) => ({
        ...prev,
        [scope]: { ...prev[scope], [commentId]: false },
      }));
      setScopedEditErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[commentId]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
      clearDraftKey(scope, `edit:${commentId}`);
      updateScopedEditBaselines((prev) => {
        const bucket = prev[scope];
        if (!bucket || !(commentId in bucket)) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [planScopeKey, setScopedOpenEdits, setScopedEditErrors, clearDraftKey, updateScopedEditBaselines],
  );

  const handleDeleteComment = useCallback(
    async (comment: ReviewComment, expectedContentVersion?: number) => {
      if (!generation || !planScopeKey || isRateLimitCooldownActive()) return;
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const capturedScope = planScopeKey;
      const contentVersion = expectedContentVersion ?? comment.content_version;
      const busyKey = `delete:${comment.id}`;
      const busyToken = {};
      readBusyTokenRef.current[busyKey] = busyToken;

      setDeleteBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setScopedDeleteErrors((prev) => {
        const bucket = prev[capturedScope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [capturedScope]: nextBucket };
      });
      try {
        const nextReview = await client.deleteComment(
          target,
          comment.id,
          { generation, content_version: contentVersion },
          { csrfToken, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, target)) return;

        applyReviewOnly(nextReview);
        setActiveSubmitConflict(null);
        clearRateLimitCooldownSince(capturedCooldownSeq);
        void reloadPlanAfterMutation();
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setScopedDeleteErrors((prev) => ({
          ...prev,
          [capturedScope]: { ...prev[capturedScope], [comment.id]: formatted },
        }));
        if (isApiError(error) && error.status === 409) {
          void reloadPlanAfterMutation();
        }
      } finally {
        if (readBusyTokenRef.current[busyKey] === busyToken) {
          delete readBusyTokenRef.current[busyKey];
          setDeleteBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      generation,
      planScopeKey,
      isRateLimitCooldownActive,
      contextEpochRef,
      epochControllerRef,
      rateLimitSeqRef,
      setScopedDeleteErrors,
      client,
      csrfToken,
      isCurrentEpoch,
      target,
      applyReviewOnly,
      setActiveSubmitConflict,
      clearRateLimitCooldownSince,
      reloadPlanAfterMutation,
      handleApiFailure,
    ],
  );

  const handleOpenReply = useCallback(
    (commentId: string) => {
      if (!planScopeKey) return;
      const scope = planScopeKey;
      setScopedOpenReplies((prev) => ({
        ...prev,
        [scope]: { ...prev[scope], [commentId]: true },
      }));
      setScopedReplyErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[commentId]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [planScopeKey, setScopedOpenReplies, setScopedReplyErrors],
  );

  const handleSubmitReply = useCallback(
    async (comment: ReviewComment) => {
      if (!generation || !planScopeKey || isRateLimitCooldownActive()) return;
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedWriteEpoch = writeEpochRef.current;
      const writeSignal = writeControllerRef.current.signal;
      const capturedScope = planScopeKey;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const key = `reply:${comment.id}`;
      const body = scopedDraftsRef.current[capturedScope]?.[key] ?? '';
      if (!body.trim()) return;
      const idempotencyKey = draftIdempotencyKey(capturedScope, key, body);
      const capturedDraftsGeneration = draftsGenerationRef.current;
      const writeIsCurrent = () => isCurrentWriteEpoch(capturedWriteEpoch, writeSignal);
      const reviewIsCurrent = () =>
        isCurrentEpoch(capturedEpoch, epochSignal) ||
        (reviewGenRef.current !== null && reviewGenRef.current === generation);

      const busyToken = {};
      writeBusyTokenRef.current[key] = busyToken;
      setReplyBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setScopedReplyErrors((prev) => {
        const bucket = prev[capturedScope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [capturedScope]: nextBucket };
      });
      try {
        const nextReview = await client.replyComment(
          target,
          comment.id,
          { generation, version: comment.version, body },
          { csrfToken, signal: writeSignal },
          idempotencyKey,
        );
        if (!writeIsCurrent()) {
          rememberUnsettledKey(capturedScope, key, idempotencyKey, body, capturedDraftsGeneration);
          return;
        }
        if (!isSameReviewTarget(nextReview.review.target, target)) return;
        dropIdempotencyKey(capturedScope, key, idempotencyKey);

        if (reviewIsCurrent()) {
          applyReviewOnly(nextReview);
        }
        const latestDraft = scopedDraftsRef.current[capturedScope]?.[key];
        const hasNewerDraft = latestDraft !== undefined && latestDraft !== body;
        if (!hasNewerDraft) {
          setScopedOpenReplies((prev) => ({
            ...prev,
            [capturedScope]: { ...prev[capturedScope], [comment.id]: false },
          }));
          clearDraftKey(capturedScope, key);
        }
        clearRateLimitCooldownSince(capturedCooldownSeq);
        void reloadPlanAfterMutation();
      } catch (error) {
        if (writeMayHaveCommitted(error)) {
          rememberUnsettledKey(capturedScope, key, idempotencyKey, body, capturedDraftsGeneration);
        }
        if (!writeIsCurrent()) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!writeIsCurrent()) return;
        if (isApiError(error) && error.code === 'idempotency_key_reused') {
          dropIdempotencyKey(capturedScope, key, null);
          void reloadPlanAfterMutation();
        }
        setScopedReplyErrors((prev) => ({
          ...prev,
          [capturedScope]: { ...prev[capturedScope], [comment.id]: formatted },
        }));
        if (isApiError(error) && error.status === 409) {
          void reloadPlanAfterMutation();
        }
      } finally {
        if (writeBusyTokenRef.current[key] === busyToken) {
          delete writeBusyTokenRef.current[key];
          setReplyBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      generation,
      planScopeKey,
      isRateLimitCooldownActive,
      contextEpochRef,
      epochControllerRef,
      writeEpochRef,
      writeControllerRef,
      rateLimitSeqRef,
      scopedDraftsRef,
      draftIdempotencyKey,
      draftsGenerationRef,
      isCurrentWriteEpoch,
      setScopedReplyErrors,
      client,
      csrfToken,
      rememberUnsettledKey,
      target,
      dropIdempotencyKey,
      isCurrentEpoch,
      applyReviewOnly,
      setScopedOpenReplies,
      clearDraftKey,
      clearRateLimitCooldownSince,
      reloadPlanAfterMutation,
      handleApiFailure,
    ],
  );

  const handleCancelReply = useCallback(
    (commentId: string) => {
      if (!planScopeKey) return;
      const scope = planScopeKey;
      setScopedOpenReplies((prev) => ({
        ...prev,
        [scope]: { ...prev[scope], [commentId]: false },
      }));
      setScopedReplyErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[commentId]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
      clearDraftKey(scope, `reply:${commentId}`);
    },
    [planScopeKey, setScopedOpenReplies, setScopedReplyErrors, clearDraftKey],
  );

  const handleToggleComplete = useCallback(
    async (comment: ReviewComment) => {
      if (!generation || !planScopeKey || isRateLimitCooldownActive()) return;
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const capturedScope = planScopeKey;
      const busyKey = `complete:${comment.id}`;
      const busyToken = {};
      readBusyTokenRef.current[busyKey] = busyToken;

      setCompleteBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setScopedCompleteErrors((prev) => {
        const bucket = prev[capturedScope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [capturedScope]: nextBucket };
      });
      try {
        const nextReview = await client.setCompleted(
          target,
          comment.id,
          { generation, version: comment.version, completed: !comment.completed },
          { csrfToken, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, target)) return;

        applyReviewOnly(nextReview);
        clearRateLimitCooldownSince(capturedCooldownSeq);
        void reloadPlanAfterMutation();
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setScopedCompleteErrors((prev) => ({
          ...prev,
          [capturedScope]: { ...prev[capturedScope], [comment.id]: formatted },
        }));
        if (isApiError(error) && error.status === 409) {
          void reloadPlanAfterMutation();
        }
      } finally {
        if (readBusyTokenRef.current[busyKey] === busyToken) {
          delete readBusyTokenRef.current[busyKey];
          setCompleteBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      generation,
      planScopeKey,
      isRateLimitCooldownActive,
      contextEpochRef,
      epochControllerRef,
      rateLimitSeqRef,
      setScopedCompleteErrors,
      client,
      csrfToken,
      isCurrentEpoch,
      target,
      applyReviewOnly,
      clearRateLimitCooldownSince,
      reloadPlanAfterMutation,
      handleApiFailure,
    ],
  );

  const publishSupersededSubmitResult = useCallback(
    (expectedGeneration: string, expectedRevision: number, formatted: FormErrorState) => {
      const currentGen = reviewGenRef.current;
      const currentRev = reviewRevisionRef.current;
      if (
        currentGen === expectedGeneration &&
        currentRev !== null &&
        currentRev !== expectedRevision
      ) {
        setActiveSubmitConflict({
          generation: currentGen,
          staleRevision: expectedRevision,
          refreshedRevision: currentRev,
          message: formatted.message,
        });
        setSubmitError(null);
      } else {
        setActiveSubmitConflict(null);
        setSubmitError(formatted);
      }
    },
    [setActiveSubmitConflict],
  );

  const refreshAfterSubmitConflict = useCallback(
    async (
      expectedGeneration: string,
      expectedRevision: number,
      formatted: FormErrorState,
      capturedEpoch: number,
      epochSignal: AbortSignal,
    ) => {
      const conflictLoadSeq = ++planLoadSeqRef.current;
      try {
        const freshView = await client.getPlanReview(planUrl, planToken, epochSignal);
        if (!mountedRef.current || !isCurrentEpoch(capturedEpoch, epochSignal)) {
          return;
        }
        const isLatestLoad = planLoadSeqRef.current === conflictLoadSeq;
        if (isLatestLoad && isSameReviewTarget(freshView.review.review.target, target)) {
          setActiveSubmitConflict(null);
        }
        const applied =
          isLatestLoad && isSameReviewTarget(freshView.review.review.target, target)
            ? applyFullPlanView(freshView, { preserveError: true })
            : false;
        if (applied) {
          if (
            freshView.review.review.generation === expectedGeneration &&
            freshView.review.revision !== expectedRevision
          ) {
            setActiveSubmitConflict({
              generation: freshView.review.review.generation,
              staleRevision: expectedRevision,
              refreshedRevision: freshView.review.revision,
              message: formatted.message,
            });
            setSubmitError(null);
          } else {
            setActiveSubmitConflict(null);
            setSubmitError(formatted);
          }
        } else {
          publishSupersededSubmitResult(expectedGeneration, expectedRevision, formatted);
        }
      } catch (innerError) {
        if (!mountedRef.current || !isCurrentEpoch(capturedEpoch, epochSignal)) {
          return;
        }
        if (planLoadSeqRef.current === conflictLoadSeq) {
          const innerFormatted = handleApiFailure(innerError, 'read');
          if (
            !mountedRef.current ||
            !isCurrentEpoch(capturedEpoch, epochSignal) ||
            planLoadSeqRef.current !== conflictLoadSeq
          ) {
            return;
          }
          setActiveSubmitConflict(null);
          setSubmitError(innerFormatted);
        } else {
          // A concurrent reload superseded this conflict refresh; do not leak the stale
          // read failure or call handleApiFailure(innerError), and still surface the 409.
          publishSupersededSubmitResult(expectedGeneration, expectedRevision, formatted);
        }
      } finally {
        // Only clear planLoading when no newer load superseded this conflict refresh
        // (and if conflictLoadSeq superseded an earlier executePlanLoad, clear its flag).
        if (planLoadSeqRef.current === conflictLoadSeq) {
          setPlanLoading(false);
          onPlanLoadingChange?.(false);
        }
      }
    },
    [
      client,
      planUrl,
      planToken,
      target,
      isCurrentEpoch,
      applyFullPlanView,
      setActiveSubmitConflict,
      publishSupersededSubmitResult,
      handleApiFailure,
      onPlanLoadingChange,
    ],
  );

  const handleSubmitPlan = useCallback(
    async (confirmConflict?: SubmitConflictConfirm) => {
      if (!reviewVersion || isRateLimitCooldownActive()) return;
      if (
        confirmConflict &&
        (reviewVersion.review.generation !== confirmConflict.generation ||
          reviewVersion.revision !== confirmConflict.revision)
      ) {
        const prevConflict = submitConflictRef.current;
        setActiveSubmitConflict(null);
        setSubmitError(
          prevConflict
            ? formatStaleSubmitConflictNotice(
                prevConflict,
                reviewVersion.review.generation,
                reviewVersion.revision,
              )
            : {
                code: 'submit_conflict_stale',
                message: `Submit confirmation for revision ${confirmConflict.revision} is stale (current revision ${reviewVersion.revision}); review the current state and submit again.`,
              },
        );
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const expectedGeneration = confirmConflict?.generation ?? reviewVersion.review.generation;
      const expectedRevision = confirmConflict?.revision ?? reviewVersion.revision;
      const selected = normalizeSelection(
        reviewVersion.review.comments,
        actor,
        selectedSubmitIds,
      );
      const busyKey = 'submit';
      const busyToken = {};
      readBusyTokenRef.current[busyKey] = busyToken;

      setSubmitBusy(true);
      setSubmitError(null);
      try {
        const nextReview = await client.submitReview(
          target,
          {
            generation: expectedGeneration,
            expected_revision: expectedRevision,
            selected,
          },
          { csrfToken, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, target)) return;

        setActiveSubmitConflict(null);
        setSubmitError(null);
        applyReviewOnly(nextReview);
        clearRateLimitCooldownSince(capturedCooldownSeq);
        void reloadPlanAfterMutation();
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (isApiError(error) && error.status === 409) {
          await refreshAfterSubmitConflict(
            expectedGeneration,
            expectedRevision,
            formatted,
            capturedEpoch,
            epochSignal,
          );
        } else {
          setSubmitError(formatted);
        }
      } finally {
        if (readBusyTokenRef.current[busyKey] === busyToken) {
          delete readBusyTokenRef.current[busyKey];
          setSubmitBusy(false);
        }
      }
    },
    [
      reviewVersion,
      isRateLimitCooldownActive,
      contextEpochRef,
      epochControllerRef,
      rateLimitSeqRef,
      actor,
      selectedSubmitIds,
      client,
      csrfToken,
      isCurrentEpoch,
      target,
      applyReviewOnly,
      setActiveSubmitConflict,
      clearRateLimitCooldownSince,
      reloadPlanAfterMutation,
      handleApiFailure,
      refreshAfterSubmitConflict,
    ],
  );

  const { commentsByTargetUrl, commentCounts, orphanComments, titleByUrl, knownTargetUrls } =
    useMemo(() => {
    const byUrl = new Map<string, ReviewComment[]>();
    const counts = new Map<string, number>();
    const orphans: ReviewComment[] = [];
    const titles = new Map<string, string>();
    const knownUrls = new Set<string>();

    if (visiblePlanView) {
      for (const item of visiblePlanView.items) {
        knownUrls.add(item.url);
        titles.set(item.url, item.title);
      }
      for (const att of visiblePlanView.attachments) {
        knownUrls.add(att.url);
        titles.set(att.url, shortCidLabel(att.url));
      }
      for (const comment of visiblePlanView.review.review.comments) {
        const itemUrl = comment.anchor.plan?.item_url;
        if (itemUrl && knownUrls.has(itemUrl)) {
          const list = byUrl.get(itemUrl) ?? [];
          list.push(comment);
          byUrl.set(itemUrl, list);
          counts.set(itemUrl, (counts.get(itemUrl) ?? 0) + 1);
        } else {
          orphans.push(comment);
        }
      }
    }
    return {
      commentsByTargetUrl: byUrl,
      commentCounts: counts,
      orphanComments: orphans,
      titleByUrl: titles,
      knownTargetUrls: knownUrls,
    };
  }, [visiblePlanView]);

  const htmlAttachmentUrls = useMemo(() => {
    const urls = new Map<string, string>();
    if (!visiblePlanView) return urls;
    for (const attachment of visiblePlanView.attachments) {
      if (attachmentShown(attachment) && attachment.preview === 'html' && attachment.href) {
        urls.set(attachment.url, attachment.href);
      }
    }
    return urls;
  }, [visiblePlanView]);

  const emptyClassification = useMemo(
    () => ({ sameContext: true, outdated: false, matchingFile: null }),
    [],
  );

  const renderComment = (
    comment: ReviewComment,
    showQuote: boolean,
    staleComment: StaleComment | null,
    itemTitle: string | null,
  ) => (
    <CommentThread
      key={comment.id}
      comment={comment}
      review={reviewVersion?.review ?? null}
      actor={actor}
      publicBase={publicBase}
      classification={emptyClassification}
      selectedForSubmit={selectedSubmitIds.has(comment.id)}
      onToggleSubmitSelect={(commentId, selected) => {
        explicitSelectionTouchedRef.current.add(commentId);
        setSelectedSubmitIds((prev) => {
          const next = new Set(prev);
          if (selected) next.add(commentId);
          else next.delete(commentId);
          return next;
        });
      }}
      editOpen={Boolean(openEdits[comment.id])}
      editDraft={drafts[`edit:${comment.id}`] ?? comment.body}
      editBaseline={editBaselines[comment.id] ?? null}
      editError={editErrors[comment.id] ?? null}
      editBusy={Boolean(editBusyIds[comment.id])}
      onOpenEdit={handleOpenEdit}
      onChangeEditDraft={(id, val) => handleChangeDraft(`edit:${id}`, val)}
      onSaveEdit={handleSaveEdit}
      onReconcileEdit={handleReconcileEdit}
      onCancelEdit={handleCancelEdit}
      onDelete={handleDeleteComment}
      deleteError={deleteErrors[comment.id] ?? null}
      deleteBusy={Boolean(deleteBusyIds[comment.id])}
      replyOpen={Boolean(openReplies[comment.id])}
      replyDraft={drafts[`reply:${comment.id}`] ?? ''}
      replyError={replyErrors[comment.id] ?? null}
      replyBusy={Boolean(replyBusyIds[comment.id])}
      onOpenReply={handleOpenReply}
      onChangeReplyDraft={(id, val) => handleChangeDraft(`reply:${id}`, val)}
      onSubmitReply={handleSubmitReply}
      onCancelReply={handleCancelReply}
      onToggleComplete={handleToggleComplete}
      completeBusy={Boolean(completeBusyIds[comment.id])}
      completeError={completeErrors[comment.id] ?? null}
      showQuote={showQuote}
      staleComment={staleComment}
      planItemTitle={itemTitle}
      rateLimitActive={rateLimitActive}
      onSelectCidUrl={handleSelectSidebarTarget}
      htmlAttachmentUrls={htmlAttachmentUrls}
      knownCidUrls={knownTargetUrls}
    />
  );

  if (rateLimitMode === 'read' && !visiblePlanView) {
    return (
      <main className="rv-center-stage">
        <section className="rv-card rv-error-card" role="alert">
          <h1>Rate limit reached</h1>
          <p>
            <strong>{rateLimitCode}:</strong> {rateLimitMessage}
          </p>
          <p>
            {rateLimitActive && rateLimitRetryAfterSeconds !== null
              ? `Wait ${formatCooldownDuration(rateLimitRetryAfterSeconds)} before explicitly retrying.`
              : 'Cooldown elapsed — click Retry to reload the plan review.'}
          </p>
          {planError && (
            <p className="rv-inline-error">
              <strong>{planError.code}:</strong> {planError.message}
            </p>
          )}
          {hasUnsavedDrafts && (
            <p>
              Your unsaved edits are preserved for this account and will be restored when the plan
              review reloads.
            </p>
          )}
          <div className="rv-form-actions">
            <button
              type="button"
              className="rv-btn rv-btn-primary"
              disabled={rateLimitActive || planLoading}
              onClick={() => void loadPlan()}
            >
              {planLoading ? 'Retrying...' : 'Retry'}
            </button>
            <button type="button" className="rv-btn rv-btn-secondary" onClick={onNavigateHome}>
              Back to review home
            </button>
          </div>
        </section>
      </main>
    );
  }

  if (!visiblePlanView) {
    if (planError) {
      return (
        <main className="rv-center-stage">
          <section className="rv-card rv-error-card" role="alert">
            <h1>Unable to load plan review</h1>
            <p>
              <strong>{planError.code}:</strong> {planError.message}
            </p>
            <div className="rv-form-actions">
              <button
                type="button"
                className="rv-btn rv-btn-primary"
                disabled={rateLimitActive || planLoading}
                onClick={() => void loadPlan()}
              >
                {planLoading ? 'Reloading...' : 'Reload plan'}
              </button>
              <button type="button" className="rv-btn rv-btn-secondary" onClick={onNavigateHome}>
                Back to review home
              </button>
            </div>
          </section>
        </main>
      );
    }

    return (
      <main className="rv-center-stage">
        <div className="rv-loading-panel" role="status">
          Loading plan review...
        </div>
      </main>
    );
  }

  return (
    <div className="rv-main-layout">
      <PlanSidebar
        items={visiblePlanView.items}
        attachments={visiblePlanView.attachments}
        htmlAttachmentUrls={htmlAttachmentUrls}
        commentCounts={commentCounts}
        selectedUrl={selectedUrl}
        sidebarOpen={sidebarOpen}
        onSelectTarget={handleSelectSidebarTarget}
        onCloseMobile={onCloseMobileSidebar}
      />

      <main className="rv-content-column">
        {planError && (
          <div className="rv-banner rv-banner-warn" role="alert">
            <div className="rv-banner-body">
              <strong>{planError.code}:</strong> {planError.message}
            </div>
            <div className="rv-banner-actions">
              <button
                type="button"
                className="rv-btn rv-btn-secondary rv-btn-sm"
                disabled={rateLimitActive || planLoading}
                onClick={() => void loadPlan()}
              >
                Reload plan
              </button>
            </div>
          </div>
        )}

        <>
          <SubmitBar
              review={visiblePlanView.review.review}
              reviewRevision={visiblePlanView.review.revision}
              target={target}
              actor={actor}
              selectedIds={selectedSubmitIds}
              onSelectAllMine={() => {
                const ownIds = visiblePlanView.review.review.comments
                  .filter((c) => isOwnComment(c, actor))
                  .map((c) => c.id);
                for (const id of ownIds) {
                  explicitSelectionTouchedRef.current.add(id);
                }
                setSelectedSubmitIds(new Set(ownIds));
              }}
              onClearSelection={() => {
                for (const comment of visiblePlanView.review.review.comments) {
                  if (isOwnComment(comment, actor)) {
                    explicitSelectionTouchedRef.current.add(comment.id);
                  }
                }
                setSelectedSubmitIds(new Set());
              }}
              onSubmit={handleSubmitPlan}
              submitBusy={submitBusy}
              submitError={submitError}
              submitConflict={submitConflict}
              onDismissConflict={() => setActiveSubmitConflict(null)}
              rateLimitActive={rateLimitActive}
            />

            <div className="rv-workspace">
              {visiblePlanView.items.map((item) => {
                const itemComments = commentsByTargetUrl.get(item.url) ?? [];
                const mode = viewModes[item.url] ?? 'source';
                const lines = splitPlanLines(item.content);
                const iDraftKey = itemDraftKey(item.url);
                const itemComposerOpen =
                  Boolean(openItemComposers[item.url]) || (drafts[iDraftKey]?.length ?? 0) > 0;
                const activeLine = effectiveLineComposers[item.url] ?? null;
                const activeLineBusy = isLineComposerBusy(item.url);
                const activeDrag =
                  dragSelection && dragSelection.itemUrl === item.url ? dragSelection : null;
                const highlightStart = activeDrag
                  ? Math.min(activeDrag.anchor, activeDrag.current)
                  : activeLine?.start ?? null;
                const highlightEnd = activeDrag
                  ? Math.max(activeDrag.anchor, activeDrag.current)
                  : activeLine?.end ?? null;

                const topComments: ReviewComment[] = [];
                const inlineByEndLine = new Map<number, ReviewComment[]>();
                const staleCommentFor = (comment: ReviewComment): StaleComment | null => {
                  const explicit = visiblePlanView.stale_comments[comment.id];
                  if (explicit) return explicit;
                  const anchorRev = comment.anchor.plan?.revision;
                  if (
                    anchorRev !== undefined &&
                    anchorRev !== null &&
                    anchorRev !== item.revision
                  ) {
                    return { current_revision: item.revision };
                  }
                  return null;
                };

                for (const comment of itemComments) {
                  const lineAnchor = comment.anchor.plan?.lines;
                  const anchorRev = comment.anchor.plan?.revision;
                  const stale = staleCommentFor(comment);
                  if (
                    mode === 'source' &&
                    !stale &&
                    anchorRev === item.revision &&
                    lineAnchor &&
                    lineAnchor.end <= lines.length
                  ) {
                    const list = inlineByEndLine.get(lineAnchor.end) ?? [];
                    list.push(comment);
                    inlineByEndLine.set(lineAnchor.end, list);
                  } else {
                    topComments.push(comment);
                  }
                }

                const lineComposerOutOfRange =
                  activeLine !== null && activeLine.end > lines.length;

                const renderLineComposer = (composer: ActivePlanLineComposer) => {
                  const lDraftKey = lineDraftKey(item.url, composer.start, composer.end);
                  const draftValue = drafts[lDraftKey] ?? '';
                  const unsettledAttempt = findUnsettledPlanAttempt(
                    unsettledKeys,
                    planScopeKey,
                    lDraftKey,
                    draftValue,
                    generation,
                    item.url,
                    { start: composer.start, end: composer.end },
                  );
                  const attemptPhase = unsettledAttempt?.planPhase ?? 'retry_original';
                  const activeAttemptPayload = unsettledAttempt?.planPayloads?.[0];
                  const replayOriginalActive =
                    activeAttemptPayload !== undefined && attemptPhase !== 'rebase';
                  const unsettledRetry =
                    replayOriginalActive &&
                    activeAttemptPayload?.revision !== undefined &&
                    (attemptPhase === 'reconcile_original' ||
                      activeAttemptPayload.revision !== item.revision ||
                      lineComposerOutOfRange)
                      ? {
                          mode:
                            attemptPhase === 'reconcile_original'
                              ? ('reconcile_original' as const)
                              : ('retry_original' as const),
                          attemptRevision: activeAttemptPayload.revision,
                          currentRevision: item.revision,
                        }
                      : null;
                  const staleRevision =
                    !replayOriginalActive && composer.revision !== item.revision
                      ? {
                          draftRevision: composer.revision ?? null,
                          currentRevision: item.revision,
                        }
                      : null;
                  const reconcileOutOfRangeRevision =
                    !replayOriginalActive &&
                    lineComposerOutOfRange &&
                    activeAttemptPayload?.revision !== undefined
                      ? activeAttemptPayload.revision
                      : null;
                  const closeLineComposer = () =>
                    setLineComposers((prev) => {
                      const current = prev[item.url];
                      return current &&
                        current.start === composer.start &&
                        current.end === composer.end
                        ? { ...prev, [item.url]: null }
                        : prev;
                    });
                  return (
                    <PlanCommentForm
                      title={`Comment on L${composer.start}${
                        composer.end !== composer.start ? `–L${composer.end}` : ''
                      }`}
                      draftKey={lDraftKey}
                      value={draftValue}
                      error={createErrors[lDraftKey] ?? null}
                      busy={Boolean(createBusyKeys[lDraftKey])}
                      rateLimitActive={rateLimitActive}
                      staleRevision={staleRevision}
                      unsettledRetry={unsettledRetry}
                      outOfRange={!replayOriginalActive && lineComposerOutOfRange}
                      reconcileOutOfRangeRevision={reconcileOutOfRangeRevision}
                      onReconcileOriginal={
                        reconcileOutOfRangeRevision !== null
                          ? () =>
                              handleCreatePlanComment({
                                itemUrl: item.url,
                                revision: composer.revision,
                                expectedCurrentRevision: item.revision,
                                lines: { start: composer.start, end: composer.end },
                                draftKey: lDraftKey,
                                forceReplayOriginal: true,
                                closeOnSuccess: closeLineComposer,
                              })
                          : undefined
                      }
                      onConfirmRevision={() => {
                        setLineComposers((prev) => {
                          const current = prev[item.url] ?? composer;
                          if (
                            current.start !== composer.start ||
                            current.end !== composer.end
                          ) {
                            return prev;
                          }
                          return {
                            ...prev,
                            [item.url]: { ...current, revision: item.revision },
                          };
                        });
                        if (planScopeKey) {
                          clearCreateError(planScopeKey, lDraftKey);
                        }
                      }}
                      onChange={(val) => handleChangeDraft(lDraftKey, val)}
                      onSubmit={() =>
                        handleCreatePlanComment({
                          itemUrl: item.url,
                          revision: composer.revision,
                          expectedCurrentRevision: item.revision,
                          lines: { start: composer.start, end: composer.end },
                          draftKey: lDraftKey,
                          closeOnSuccess: closeLineComposer,
                        })
                      }
                      onCancel={() => handleCloseLineComposer(composer)}
                    />
                  );
                };

                return (
                  <section
                    key={item.url}
                    ref={(node) => registerCardNode(item.url, node)}
                    tabIndex={-1}
                    className="rv-file-card rv-plan-card"
                    aria-label={`${itemKindLabel(item.kind)}: ${item.title}`}
                    data-plan-item-url={item.url}
                    data-plan-item-kind={item.kind}
                  >
                    <header className="rv-file-header">
                      <div className="rv-file-header-left">
                        <span className="rv-file-status-tag">{itemKindLabel(item.kind)}</span>
                        <span className="rv-file-path">{item.title || shortCidLabel(item.url)}</span>
                        <span className="rv-sha-meta">rev {item.revision}</span>
                        {itemComments.length > 0 && (
                          <span className="rv-count-pill">
                            {itemComments.length} comment{itemComments.length === 1 ? '' : 's'}
                          </span>
                        )}
                      </div>

                      <div className="rv-file-header-right">
                        <div
                          className="rv-segmented"
                          role="group"
                          aria-label={`View mode for ${item.title}`}
                        >
                          <button
                            type="button"
                            className={mode === 'source' ? 'rv-seg-btn is-active' : 'rv-seg-btn'}
                            aria-pressed={mode === 'source'}
                            onClick={() =>
                              setViewModes((prev) => ({ ...prev, [item.url]: 'source' }))
                            }
                          >
                            Source
                          </button>
                          <button
                            type="button"
                            className={mode === 'rendered' ? 'rv-seg-btn is-active' : 'rv-seg-btn'}
                            aria-pressed={mode === 'rendered'}
                            onClick={() =>
                              setViewModes((prev) => ({ ...prev, [item.url]: 'rendered' }))
                            }
                          >
                            Rendered
                          </button>
                        </div>

                        <button
                          type="button"
                          className="rv-btn rv-btn-secondary rv-btn-sm"
                          onClick={() =>
                            setOpenItemComposers((prev) => ({ ...prev, [item.url]: true }))
                          }
                        >
                          Comment on item
                        </button>
                      </div>
                    </header>

                    <div className="rv-file-body">
                      {itemComposerOpen && (() => {
                        const itemDraftValue = drafts[iDraftKey] ?? '';
                        const unsettledItemAttempt = findUnsettledPlanAttempt(
                          unsettledKeys,
                          planScopeKey,
                          iDraftKey,
                          itemDraftValue,
                          generation,
                          item.url,
                        );
                        const itemAttemptPhase = unsettledItemAttempt?.planPhase ?? 'retry_original';
                        const activeItemAttemptPayload = unsettledItemAttempt?.planPayloads?.[0];
                        const itemReplayOriginal =
                          activeItemAttemptPayload !== undefined &&
                          itemAttemptPhase !== 'rebase';
                        const itemUnsettledRetry =
                          itemReplayOriginal &&
                          activeItemAttemptPayload?.revision !== undefined &&
                          (itemAttemptPhase === 'reconcile_original' ||
                            activeItemAttemptPayload.revision !== item.revision)
                            ? {
                                mode:
                                  itemAttemptPhase === 'reconcile_original'
                                    ? ('reconcile_original' as const)
                                    : ('retry_original' as const),
                                attemptRevision: activeItemAttemptPayload.revision,
                                currentRevision: item.revision,
                              }
                            : null;
                        return (
                          <div className="rv-file-composer-wrap">
                            <PlanCommentForm
                              title={`Item comment on ${item.title}`}
                              draftKey={iDraftKey}
                              value={itemDraftValue}
                              error={createErrors[iDraftKey] ?? null}
                              busy={Boolean(createBusyKeys[iDraftKey])}
                              rateLimitActive={rateLimitActive}
                              unsettledRetry={itemUnsettledRetry}
                              onChange={(val) => handleChangeDraft(iDraftKey, val)}
                              onSubmit={() =>
                                handleCreatePlanComment({
                                  itemUrl: item.url,
                                  revision: item.revision,
                                  draftKey: iDraftKey,
                                  closeOnSuccess: () =>
                                    setOpenItemComposers((prev) => ({
                                      ...prev,
                                      [item.url]: false,
                                    })),
                                })
                              }
                              onCancel={() => {
                                setOpenItemComposers((prev) => ({
                                  ...prev,
                                  [item.url]: false,
                                }));
                                if (planScopeKey) {
                                  clearDraftKey(planScopeKey, iDraftKey);
                                  clearCreateError(planScopeKey, iDraftKey);
                                }
                              }}
                            />
                          </div>
                        );
                      })()}

                      {topComments.length > 0 && (
                        <div className="rv-file-annotations">
                          {topComments.map((comment) =>
                            renderComment(
                              comment,
                              true,
                              staleCommentFor(comment),
                              item.title,
                            ),
                          )}
                        </div>
                      )}

                      {mode === 'source' && activeLine && lineComposerOutOfRange && (
                        <div className="rv-file-composer-wrap">
                          {renderLineComposer(activeLine)}
                        </div>
                      )}

                      {mode === 'rendered' ? (
                        <PlanMarkdown
                          content={item.content}
                          onSelectCidUrl={handleSelectSidebarTarget}
                          htmlAttachmentUrls={htmlAttachmentUrls}
                          knownCidUrls={knownTargetUrls}
                        />
                      ) : (
                        <div
                          className="rv-plan-source"
                          role="region"
                          aria-label={`Source lines for ${item.title}`}
                        >
                          {lines.length === 0 ? (
                            <p className="rv-empty-note rv-plan-empty-source">(empty item)</p>
                          ) : (
                            lines.map((lineText, idx) => {
                              const lineNumber = idx + 1;
                              const isSelected =
                                highlightStart !== null &&
                                highlightEnd !== null &&
                                lineNumber >= highlightStart &&
                                lineNumber <= highlightEnd;
                              const inlineComments = inlineByEndLine.get(lineNumber) ?? [];
                              const showInlineComposer =
                                activeLine !== null &&
                                !lineComposerOutOfRange &&
                                activeLine.end === lineNumber;

                              return (
                                <div key={lineNumber} className="rv-plan-line-block">
                                  <div
                                    className={
                                      isSelected ? 'rv-plan-line is-selected' : 'rv-plan-line'
                                    }
                                    data-line-number={lineNumber}
                                  >
                                      <button
                                        type="button"
                                        className="rv-plan-line-num"
                                        aria-label={`Select line ${lineNumber} of ${item.title}`}
                                        aria-pressed={isSelected}
                                        aria-disabled={activeLineBusy || undefined}
                                        onMouseDown={(event) =>
                                          handleLineMouseDown(
                                            item.url,
                                            lineNumber,
                                            item.revision,
                                            event,
                                          )
                                        }
                                        onMouseEnter={() =>
                                          handleLineMouseEnter(item.url, lineNumber)
                                        }
                                        onClick={(event) =>
                                          handleLineClick(
                                            item.url,
                                            lineNumber,
                                            item.revision,
                                            event,
                                          )
                                        }
                                      >
                                        {lineNumber}
                                      </button>
                                      <pre className="rv-plan-line-code">
                                        <code>{lineText.length > 0 ? lineText : ' '}</code>
                                      </pre>
                                    </div>

                                    {(inlineComments.length > 0 || showInlineComposer) && (
                                      <div className="rv-plan-inline-thread">
                                        {inlineComments.map((comment) =>
                                          renderComment(
                                            comment,
                                            false,
                                            staleCommentFor(comment),
                                            item.title,
                                          ),
                                        )}
                                      {showInlineComposer && activeLine && renderLineComposer(activeLine)}
                                    </div>
                                  )}
                                </div>
                              );
                            })
                          )}
                        </div>
                      )}
                    </div>
                  </section>
                );
              })}

              {visiblePlanView.attachments.map((attachment) => {
                const attComments = commentsByTargetUrl.get(attachment.url) ?? [];
                const aDraftKey = attachmentDraftKey(attachment.url);
                const composerOpen =
                  Boolean(openAttachmentComposers[attachment.url]) ||
                  (drafts[aDraftKey]?.length ?? 0) > 0;
                const label = shortCidLabel(attachment.url);
                const openHref = attachmentOpenHref(attachment);
                const summary = (
                  <>
                    <span className="rv-file-path" title={attachment.url}>
                      {label}
                    </span>{' '}
                    <span className="rv-sha-meta">
                      {attachment.mime_type ?? 'unknown type'} · {formatByteSize(attachment.size)}
                    </span>{' '}
                    <span
                      className={openHref ? 'rv-badge rv-badge-context' : 'rv-badge rv-badge-muted'}
                    >
                      {attachmentBadgeLabel(attachment)}
                    </span>
                  </>
                );

                return (
                  <section
                    key={attachment.url}
                    ref={(node) => registerCardNode(attachment.url, node)}
                    tabIndex={-1}
                    className="rv-file-card rv-plan-attachment-card"
                    aria-label={`Attachment ${label}`}
                    data-attachment-url={attachment.url}
                  >
                    <header className="rv-file-header">
                      <div className="rv-file-header-left">
                        <span className="rv-file-status-tag">Attachment</span>
                        {openHref ? (
                          <a
                            className="rv-attachment-link"
                            href={openHref}
                            target="_blank"
                            rel="noopener noreferrer"
                          >
                            {summary}
                          </a>
                        ) : (
                          summary
                        )}
                        {attComments.length > 0 && (
                          <span className="rv-count-pill">
                            {attComments.length} comment{attComments.length === 1 ? '' : 's'}
                          </span>
                        )}
                      </div>

                      <div className="rv-file-header-right">
                        <button
                          type="button"
                          className="rv-btn rv-btn-secondary rv-btn-sm"
                          onClick={() =>
                            setOpenAttachmentComposers((prev) => ({
                              ...prev,
                              [attachment.url]: true,
                            }))
                          }
                        >
                          Comment on attachment
                        </button>
                      </div>
                    </header>

                    {(attachment.preview !== 'html' ||
                      !attachmentShown(attachment) ||
                      composerOpen ||
                      attComments.length > 0) && (
                      <div className="rv-file-body">
                        {openHref && attachment.preview === 'image' ? (
                          <div className="rv-attachment-image-wrap">
                            <a href={openHref} target="_blank" rel="noopener noreferrer">
                              <img
                                key={refreshNonce}
                                className="rv-attachment-image"
                                src={openHref}
                                alt={`Attachment preview for ${label}`}
                              />
                              <span className="rv-sr-only"> (opens in new tab)</span>
                            </a>
                          </div>
                        ) : !(attachmentShown(attachment) && attachment.preview === 'html') ? (
                          <div className="rv-placeholder-box">
                            <strong>{attachmentUnavailableTitle(attachment)}</strong>
                            <p>
                              {attachmentUnavailableMessage(
                                attachment,
                                visiblePlanView.max_attachment_bytes,
                              )}
                            </p>
                            <p className="rv-section-subtitle">
                              <code>{attachment.url}</code>
                              {attachment.referenced_by.length > 0 && (
                                <>
                                  {' '}
                                  · Referenced by{' '}
                                  {attachment.referenced_by
                                    .map((refUrl) => titleByUrl.get(refUrl) ?? shortCidLabel(refUrl))
                                    .join(', ')}
                                </>
                              )}
                            </p>
                          </div>
                        ) : null}

                        {composerOpen && (
                          <div className="rv-file-composer-wrap">
                            <PlanCommentForm
                              title={`Attachment comment on ${label}`}
                              draftKey={aDraftKey}
                              value={drafts[aDraftKey] ?? ''}
                              error={createErrors[aDraftKey] ?? null}
                              busy={Boolean(createBusyKeys[aDraftKey])}
                              rateLimitActive={rateLimitActive}
                              onChange={(val) => handleChangeDraft(aDraftKey, val)}
                              onSubmit={() =>
                                handleCreatePlanComment({
                                  itemUrl: attachment.url,
                                  draftKey: aDraftKey,
                                  closeOnSuccess: () =>
                                    setOpenAttachmentComposers((prev) => ({
                                      ...prev,
                                      [attachment.url]: false,
                                    })),
                                })
                              }
                              onCancel={() => {
                                setOpenAttachmentComposers((prev) => ({
                                  ...prev,
                                  [attachment.url]: false,
                                }));
                                if (planScopeKey) {
                                  clearDraftKey(planScopeKey, aDraftKey);
                                  clearCreateError(planScopeKey, aDraftKey);
                                }
                              }}
                            />
                          </div>
                        )}

                        {attComments.length > 0 && (
                          <div className="rv-file-annotations">
                            {attComments.map((comment) =>
                              renderComment(
                                comment,
                                true,
                                visiblePlanView.stale_comments[comment.id] ?? null,
                                label,
                              ),
                            )}
                          </div>
                        )}
                      </div>
                    )}
                  </section>
                );
              })}

              {orphanComments.length > 0 && (
                <section
                  className="rv-retained-section"
                  aria-label="Retained and unmatched plan comments"
                >
                  <h2 className="rv-section-title">
                    Retained &amp; Unmatched Comments ({orphanComments.length})
                  </h2>
                  <p className="rv-section-subtitle">
                    These saved comments refer to items or attachments no longer present in the
                    current plan.
                  </p>
                  <div className="rv-comment-stack">
                    {orphanComments.map((comment) =>
                      renderComment(
                        comment,
                        true,
                        visiblePlanView.stale_comments[comment.id] ?? null,
                        null,
                      ),
                    )}
                  </div>
                </section>
              )}
            </div>
          </>
      </main>
    </div>
  );
}

interface PlanCommentFormProps {
  title: string;
  draftKey: string;
  value: string;
  error: FormErrorState | null;
  busy: boolean;
  rateLimitActive?: boolean;
  staleRevision?: { draftRevision: number | null; currentRevision: number } | null;
  unsettledRetry?: {
    mode: 'retry_original' | 'reconcile_original';
    attemptRevision: number;
    currentRevision: number;
  } | null;
  outOfRange?: boolean;
  reconcileOutOfRangeRevision?: number | null;
  onReconcileOriginal?: () => Promise<void>;
  onConfirmRevision?: () => void;
  onChange: (value: string) => void;
  onSubmit: () => Promise<void>;
  onCancel: () => void;
}

function PlanCommentForm({
  title,
  draftKey,
  value,
  error,
  busy,
  rateLimitActive = false,
  staleRevision = null,
  unsettledRetry = null,
  outOfRange = false,
  reconcileOutOfRangeRevision = null,
  onReconcileOriginal,
  onConfirmRevision,
  onChange,
  onSubmit,
  onCancel,
}: PlanCommentFormProps) {
  const saveButtonRef = useRef<HTMLButtonElement | null>(null);
  const cancelButtonRef = useRef<HTMLButtonElement | null>(null);
  const pendingConfirmFocusRef = useRef(false);

  useEffect(() => {
    if (!pendingConfirmFocusRef.current) return;
    if (unsettledRetry || (!staleRevision && !outOfRange)) {
      pendingConfirmFocusRef.current = false;
      if (saveButtonRef.current && !saveButtonRef.current.disabled) {
        saveButtonRef.current.focus();
      } else {
        cancelButtonRef.current?.focus();
      }
    } else if (outOfRange && reconcileOutOfRangeRevision === null) {
      pendingConfirmFocusRef.current = false;
      cancelButtonRef.current?.focus();
    }
  }, [staleRevision, outOfRange, unsettledRetry, reconcileOutOfRangeRevision]);

  const handleFormSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy || rateLimitActive || staleRevision || outOfRange) return;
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
      {unsettledRetry ? (
        <div className="rv-conflict-banner" role="status">
          <div className="rv-conflict-text">
            {unsettledRetry.mode === 'reconcile_original' ? (
              <>
                <strong>
                  Earlier save at rev {unsettledRetry.attemptRevision} already committed (item is now
                  rev {unsettledRetry.currentRevision}).
                </strong>{' '}
                <span>
                  The saved comment is shown above after reload. Save again to acknowledge and clear
                  this draft, or edit the text or Cancel to keep only the saved comment.
                </span>
              </>
            ) : (
              <>
                <strong>
                  Previous save at rev {unsettledRetry.attemptRevision} may have committed (item is
                  now rev {unsettledRetry.currentRevision}).
                </strong>{' '}
                <span>
                  Save again to check whether the rev {unsettledRetry.attemptRevision} comment was
                  recorded before rebasing to rev {unsettledRetry.currentRevision}.
                </span>
              </>
            )}
          </div>
        </div>
      ) : outOfRange ? (
        <div className="rv-conflict-banner" role="status">
          <div className="rv-conflict-text">
            <strong>
              {staleRevision && staleRevision.draftRevision !== null
                ? `Item changed from rev ${staleRevision.draftRevision} to rev ${staleRevision.currentRevision}.`
                : 'Selected line range is no longer in range.'}
            </strong>{' '}
            <span>
              The selected lines exceed the updated item length. Choose a new line range below or
              cancel to discard this draft.
            </span>
          </div>
          {reconcileOutOfRangeRevision !== null && onReconcileOriginal && (
            <div className="rv-conflict-actions">
              <button
                type="button"
                className="rv-btn rv-btn-secondary rv-btn-sm"
                disabled={busy || rateLimitActive}
                onClick={() => {
                  pendingConfirmFocusRef.current = true;
                  void onReconcileOriginal();
                }}
              >
                Check rev {reconcileOutOfRangeRevision} save
              </button>
            </div>
          )}
        </div>
      ) : (
        staleRevision && (
          <div className="rv-conflict-banner" role="status">
            <div className="rv-conflict-text">
              <strong>
                {staleRevision.draftRevision !== null
                  ? `Item changed from rev ${staleRevision.draftRevision} to rev ${staleRevision.currentRevision}.`
                  : `Draft restored without a verified revision (current rev ${staleRevision.currentRevision}).`}
              </strong>{' '}
              <span>
                Review the updated lines above, choose a new line range, or confirm saving against
                rev {staleRevision.currentRevision}.
              </span>
            </div>
            {onConfirmRevision && (
              <div className="rv-conflict-actions">
                <button
                  type="button"
                  className="rv-btn rv-btn-secondary rv-btn-sm"
                  disabled={busy || rateLimitActive}
                  onClick={() => {
                    pendingConfirmFocusRef.current = true;
                    onConfirmRevision();
                  }}
                >
                  Confirm rev {staleRevision.currentRevision}
                </button>
              </div>
            )}
          </div>
        )
      )}
      {error && (
        <p className="rv-inline-error" role="alert">
          {error.message}
        </p>
      )}
      <div className="rv-inline-actions">
        <button
          ref={saveButtonRef}
          type="submit"
          className="rv-btn rv-btn-primary rv-btn-sm"
          disabled={busy || rateLimitActive || Boolean(staleRevision) || outOfRange}
        >
          {busy ? 'Saving...' : 'Save comment'}
        </button>
        <button
          ref={cancelButtonRef}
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

function itemKindLabel(kind: PlanItemKind): string {
  switch (kind) {
    case 'index':
      return 'Plan';
    case 'task':
      return 'Task';
    case 'note':
      return 'Note';
  }
}

const ATTACHMENTS_NOT_CONFIGURED = "Attachments aren't configured on this review server";

/**
 * The attachment can be shown: the server allows a preview and gave a URL on the attachment
 * origin. An eligible attachment without one means the server has no attachment origin.
 */
function attachmentShown(att: AttachmentView): boolean {
  return att.eligible && att.href !== null;
}

/** Where the attachment's card links to, or null when the browser can't show it. */
function attachmentOpenHref(att: AttachmentView): string | null {
  return attachmentShown(att) && att.preview !== 'none' ? att.href : null;
}

function attachmentsNotConfigured(att: AttachmentView): boolean {
  return att.eligible && att.href === null;
}

function attachmentBadgeLabel(att: AttachmentView): string {
  if (attachmentOpenHref(att)) return 'opens in new tab';
  if (attachmentsNotConfigured(att)) return 'not configured';
  if (att.reason === 'unavailable') return 'unavailable';
  return 'metadata only';
}

function attachmentUnavailableTitle(att: AttachmentView): string {
  if (attachmentsNotConfigured(att)) return ATTACHMENTS_NOT_CONFIGURED;
  switch (att.reason) {
    case 'missing':
      return 'Attachment missing from store';
    case 'unavailable':
      return 'Attachment temporarily unavailable';
    case 'too_large':
      return 'Attachment exceeds preview size limit';
    case 'no_preview':
    default:
      return 'Preview not available for this media type';
  }
}

function attachmentUnavailableMessage(att: AttachmentView, maxBytes: number): string {
  if (attachmentsNotConfigured(att)) {
    return 'Previews need a separate attachment origin (--attachment-base); the comments still work.';
  }
  switch (att.reason) {
    case 'missing':
      return 'The attachment object is referenced by the plan, but its bytes could not be found in the attachment store.';
    case 'unavailable':
      return "The attachment store can't be read right now — retry shortly (Refresh) to load the preview.";
    case 'too_large':
      return `Size ${formatByteSize(att.size)} exceeds the ${formatByteSize(maxBytes)} preview limit.`;
    case 'no_preview':
    default:
      return `MIME type "${att.mime_type ?? 'unknown'}" is shown as metadata only; only text/html and raster images (PNG, JPEG, GIF, WebP) are supported.`;
  }
}
