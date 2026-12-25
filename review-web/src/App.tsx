// SPDX-License-Identifier: MIT OR Apache-2.0

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type {
  Comparison,
  FileContent,
  FileEntry,
  InvalidateEvent,
  LineSelection,
  PlanCreatePayload,
  PlanUnsettledPhase,
  ReviewComment,
  ReviewTarget,
  ReviewVersion,
  RuntimeConfig,
  SessionInfo,
  Snapshot,
  UnsettledAttempt,
  ViewedState,
  ViewedVersion,
} from './types.ts';
import {
  ReviewApiClient,
  isApiError,
  isPreparingError,
  newIdempotencyKey,
  PREPARING_MAX_WAIT_MS,
  type ApiError,
} from './lib/api.ts';
import {
  FILE_FETCH_TIMEOUT_MS,
  FileFetchScheduler,
  type FileFetchOutcome,
} from './lib/fileScheduler.ts';
import {
  createCooldownSchedule,
  DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS,
  formatCooldownDuration,
  scheduleCooldownExpiry,
} from './lib/rateLimit.ts';
import {
  buildViewedFilePayload,
  classifyComment,
  fileKey,
  formatStaleSubmitConflictNotice,
  isOwnComment,
  isSameReviewTarget,
  makeCompareScopeKey,
  makeReviewScopeKey,
  matchViewedForFile,
  normalizeSelection,
} from './lib/reviewState.ts';
import {
  extractRelativeHref,
  normalizeReturnTo,
  parseCompareRoute,
  type AppRoute,
  type CompareRouteParams,
} from './lib/routes.ts';
import { HeaderBar, type LiveConnectionState } from './components/HeaderBar.tsx';
import { LandingPage } from './components/LandingPage.tsx';
import { FileTree } from './components/FileTree.tsx';
import { DiffWorkspace, type ActiveLineComposer } from './components/DiffWorkspace.tsx';
import { PlanWorkspace } from './components/PlanWorkspace.tsx';
import {
  SubmitBar,
  type SubmitConflictConfirm,
  type SubmitConflictState,
} from './components/SubmitBar.tsx';
import type {
  EditBaseline,
  EditReconcileMode,
  FormErrorState,
} from './components/CommentThread.tsx';

type RateLimitMode = 'read' | 'file' | 'mutation' | 'session';

interface RateLimitCooldownState {
  mode: RateLimitMode;
  code: string;
  message: string;
  retryAfterSeconds: number;
  untilMs: number;
  elapsed: boolean;
  actorId: number | null;
}

/** Keeps only the idempotency keys whose draft still exists. */
function retainDraftKeys(
  keys: Record<string, Record<string, string>>,
  drafts: Record<string, Record<string, string>>,
): Record<string, Record<string, string>> {
  const next: Record<string, Record<string, string>> = {};
  for (const [scope, bucket] of Object.entries(keys)) {
    const draftBucket = drafts[scope];
    if (!draftBucket) continue;
    for (const [draftKey, key] of Object.entries(bucket)) {
      if (draftKey in draftBucket) {
        next[scope] = { ...next[scope], [draftKey]: key };
      }
    }
  }
  return next;
}

/**
 * Whether a failed write may still have been applied: no response (abort, network) or a 5xx.
 * A 4xx is the server refusing the request before it committed anything.
 */
function writeMayHaveCommitted(error: unknown): boolean {
  return !isApiError(error) || error.status >= 500;
}

/** Unsettled attempts kept per draft; the oldest give way first. */
const UNSETTLED_PER_DRAFT = 8;

function combineSignals(
  ...signals: Array<AbortSignal | undefined>
): { signal: AbortSignal; cleanup: () => void } {
  const active = signals.filter((s): s is AbortSignal => s !== undefined);
  if (active.length === 0) {
    return { signal: new AbortController().signal, cleanup: () => {} };
  }
  if (active.length === 1) {
    return { signal: active[0], cleanup: () => {} };
  }
  const controller = new AbortController();
  if (active.some((s) => s.aborted)) {
    controller.abort();
    return { signal: controller.signal, cleanup: () => {} };
  }
  const onAbort = () => controller.abort();
  for (const s of active) {
    s.addEventListener('abort', onAbort, { once: true });
  }
  return {
    signal: controller.signal,
    cleanup: () => {
      for (const s of active) {
        s.removeEventListener('abort', onAbort);
      }
    },
  };
}

/**
 * Read failures that handleApiFailure treats as terminal (cooldown, sign-in, access
 * denied), so a reconcile pass must not spend another request looking for a successor.
 */
function endsReadWithoutFallback(error: unknown): boolean {
  return (
    isApiError(error) &&
    (error.status === 429 ||
      error.status === 401 ||
      error.status === 403 ||
      (error.status === 404 && error.code === 'ref_unavailable'))
  );
}

type LogoutOutcome =
  | { signedOut: true }
  | { signedOut: false; error: FormErrorState; session: SessionInfo | null };

function formatLogoutError(error: unknown): FormErrorState {
  return isApiError(error)
    ? { code: error.code, message: error.message }
    : {
        code: 'logout_failed',
        message: error instanceof Error ? error.message : 'Failed to revoke session on server.',
      };
}

/**
 * Signs out, refreshing the session and retrying once if another tab rotated the CSRF token.
 * The retry can't repeat work: a `csrf_rejected` request never reached the revocation. It is
 * only sent for the same account, so one account's sign-out never ends another's session.
 */
async function revokeSession(
  client: ReviewApiClient,
  accepted: SessionInfo | null,
): Promise<LogoutOutcome> {
  let session = accepted;
  let refreshed = false;
  for (;;) {
    try {
      await client.logout(session?.csrf_token ?? null);
      return { signedOut: true };
    } catch (error) {
      const csrfRejected =
        isApiError(error) && error.status === 403 && error.code === 'csrf_rejected';
      const unauthorized =
        isApiError(error) && error.status === 401 && error.code !== 'logout_redirected';
      if (!unauthorized && (!csrfRejected || refreshed)) {
        return { signedOut: false, error: formatLogoutError(error), session };
      }

      let current: SessionInfo | null;
      try {
        current = await client.getSession();
      } catch (refreshError) {
        const cause = csrfRejected ? refreshError : error;
        return { signedOut: false, error: formatLogoutError(cause), session };
      }
      if (current === null) return { signedOut: true };
      if (unauthorized) {
        return { signedOut: false, error: formatLogoutError(error), session };
      }
      if (current.actor.github_user_id !== session?.actor.github_user_id) {
        return {
          signedOut: false,
          error: {
            code: 'session_changed',
            message: `This browser is now signed in as @${current.actor.login}, and that session is still active`,
          },
          session: current,
        };
      }
      session = current;
      refreshed = true;
    }
  }
}

export function App() {
  const [config, setConfig] = useState<RuntimeConfig | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const [session, setSession] = useState<SessionInfo | null>(null);
  const [authChecked, setAuthChecked] = useState(false);
  const [authBanner, setAuthBanner] = useState<FormErrorState | null>(null);
  const [csrfChecking, setCsrfChecking] = useState(false);
  const [sessionRefreshError, setSessionRefreshError] = useState<FormErrorState | null>(null);
  const [compareRefreshNonce, setCompareRefreshNonce] = useState(0);
  const [planRefreshNonce, setPlanRefreshNonce] = useState(0);
  const [planTitle, setPlanTitle] = useState<string | null>(null);
  const [planLoading, setPlanLoading] = useState(false);
  const [planHasView, setPlanHasView] = useState(false);
  const [logoutBusy, setLogoutBusy] = useState(false);
  const [localRetryBusy, setLocalRetryBusy] = useState(false);
  const [logoutError, setLogoutError] = useState<FormErrorState | null>(null);
  const [accessDenied, setAccessDenied] = useState<FormErrorState | null>(null);
  const [rateLimitCooldown, setRateLimitCooldown] = useState<RateLimitCooldownState | null>(null);
  // Bumped when a blocking cooldown ends (expiry or clear) so the file batch skipped
  // during it runs for the comparison already on screen.
  const [cooldownReleaseNonce, setCooldownReleaseNonce] = useState(0);
  const [preservedActorId, setPreservedActorId] = useState<number | null>(null);

  const [locationUrl, setLocationUrl] = useState(() => ({
    pathname: window.location.pathname,
    search: window.location.search,
  }));
  const locationUrlRef = useRef(locationUrl);

  const [comparison, setComparison] = useState<Comparison | null>(null);
  const [retainedTarget, setRetainedTarget] = useState<ReviewTarget | null>(null);
  const [compareLoading, setCompareLoading] = useState(false);
  const [comparePreparing, setComparePreparing] = useState(false);
  const [compareError, setCompareError] = useState<FormErrorState | null>(null);

  const [reviewVersion, setReviewVersion] = useState<ReviewVersion | null>(null);
  const [viewedVersion, setViewedVersion] = useState<ViewedVersion | null>(null);

  const [fileContents, setFileContents] = useState<Record<string, FileContent>>({});
  const [fileLoading, setFileLoading] = useState<Record<string, boolean>>({});
  const [fileErrors, setFileErrors] = useState<Record<string, FormErrorState>>({});

  const [diffStyle, setDiffStyle] = useState<'split' | 'unified'>('split');
  const [wrapLines, setWrapLines] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [activeFileKey, setActiveFileKey] = useState<string | null>(null);
  const [liveState, setLiveState] = useState<LiveConnectionState>('offline');

  // Scoped editor state isolated by (actor, target, generation[, comparison snapshot])
  const [scopedDrafts, setScopedDrafts] = useState<Record<string, Record<string, string>>>({});
  const [scopedOpenFileComposers, setScopedOpenFileComposers] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [scopedLineComposers, setScopedLineComposers] = useState<
    Record<string, ActiveLineComposer | null>
  >({});
  const [createBusyKeys, setCreateBusyKeys] = useState<Record<string, boolean>>({});
  const [scopedCreateErrors, setScopedCreateErrors] = useState<
    Record<string, Record<string, FormErrorState>>
  >({});

  const [scopedOpenEdits, setScopedOpenEdits] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [scopedEditBaselines, setScopedEditBaselines] = useState<
    Record<string, Record<string, EditBaseline>>
  >({});
  const [editBusyIds, setEditBusyIds] = useState<Record<string, boolean>>({});
  const [scopedEditErrors, setScopedEditErrors] = useState<
    Record<string, Record<string, FormErrorState>>
  >({});

  const [deleteBusyIds, setDeleteBusyIds] = useState<Record<string, boolean>>({});
  const [scopedDeleteErrors, setScopedDeleteErrors] = useState<
    Record<string, Record<string, FormErrorState>>
  >({});

  const [scopedOpenReplies, setScopedOpenReplies] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [replyBusyIds, setReplyBusyIds] = useState<Record<string, boolean>>({});
  const [scopedReplyErrors, setScopedReplyErrors] = useState<
    Record<string, Record<string, FormErrorState>>
  >({});

  const [completeBusyIds, setCompleteBusyIds] = useState<Record<string, boolean>>({});
  const [scopedCompleteErrors, setScopedCompleteErrors] = useState<
    Record<string, Record<string, FormErrorState>>
  >({});

  const [viewedBusyKeys, setViewedBusyKeys] = useState<Record<string, boolean>>({});
  const [pendingViewed, setPendingViewed] = useState<
    Record<string, { viewed: boolean; collapsed: boolean }>
  >({});
  const [viewedBannerError, setViewedBannerError] = useState<FormErrorState | null>(null);

  const [selectedSubmitIds, setSelectedSubmitIds] = useState<Set<string>>(() => new Set());
  const [unsettledKeys, setUnsettledKeys] = useState<
    Record<string, Record<string, UnsettledAttempt[]>>
  >({});
  const [submitBusy, setSubmitBusy] = useState(false);
  const [submitError, setSubmitError] = useState<FormErrorState | null>(null);
  const [submitConflict, setSubmitConflict] = useState<SubmitConflictState | null>(null);
  const submitConflictRef = useRef<SubmitConflictState | null>(null);

  const setActiveSubmitConflict = useCallback((next: SubmitConflictState | null) => {
    submitConflictRef.current = next;
    setSubmitConflict(next);
  }, []);

  const client = useMemo(() => (config ? new ReviewApiClient(config) : null), [config]);
  const clientRef = useRef<ReviewApiClient | null>(null);
  const sessionRef = useRef<SessionInfo | null>(null);
  const logoutErrorRef = useRef<FormErrorState | null>(null);
  const accessDeniedRef = useRef<FormErrorState | null>(null);
  const preservedActorIdRef = useRef<number | null>(null);
  const reviewRevisionRef = useRef<number | null>(null);
  const reviewGenRef = useRef<string | null>(null);
  const reviewTargetRef = useRef<ReviewTarget | null>(null);
  const reviewCommentsRef = useRef<ReviewComment[]>([]);
  const scopedDraftsRef = useRef<Record<string, Record<string, string>>>({});
  const scopedEditBaselinesRef = useRef<Record<string, Record<string, EditBaseline>>>({});
  const viewedRevisionRef = useRef<number | null>(null);
  const viewedGenRef = useRef<string | null>(null);
  const viewedTargetRef = useRef<ReviewTarget | null>(null);
  const viewedStateRef = useRef<ViewedState | null>(null);
  const viewedSettledRef = useRef<boolean>(false);
  // Mirrors viewedSettledRef for rendering: cards offer a manual load while it's false.
  const [viewedSettled, setViewedSettled] = useState(false);
  const comparisonSnapshotRef = useRef<Snapshot | null>(null);
  const loadedFileKeysRef = useRef<Set<string>>(new Set());
  const failedFileKeysRef = useRef<Set<string>>(new Set());
  const initializedGenRef = useRef<string | null>(null);
  const fileSchedulerRef = useRef<FileFetchScheduler | null>(null);
  const contextEpochRef = useRef(0);
  const authCheckSeqRef = useRef(0);
  const epochControllerRef = useRef<AbortController>(new AbortController());
  // Comment/reply writes have their own fence. A read 429 or a comparison reload must not abort
  // a write the server may already have committed; auth loss, account switch, CSRF rejection,
  // route changes and logout still do (they bump both fences).
  const writeEpochRef = useRef(0);
  const writeControllerRef = useRef<AbortController>(new AbortController());
  // scope -> draft key -> Idempotency-Key, kept while the draft exists so retrying the same
  // draft reuses its key and a new draft gets a new one.
  const idempotencyKeysRef = useRef<Record<string, Record<string, string>>>({});
  // scope -> draft key -> key and text of a write whose outcome the client never saw (aborted,
  // network failure, 5xx): it may have committed. Kept after the draft is discarded, so typing
  // the same text into a reopened composer replays that key instead of posting a duplicate.
  const unsettledKeysRef = useRef<Record<string, Record<string, UnsettledAttempt[]>>>({});
  // Bumped by clearAllDrafts, so a write sent before a scrub can't store the old actor's text.
  const draftsGenerationRef = useRef(0);
  const refetchInFlightEpochRef = useRef<number | null>(null);
  const refetchQueuedEpochRef = useRef<number | null>(null);
  const lastRefetchFailedRef = useRef<boolean>(false);
  const viewedQueueRef = useRef<Promise<void>>(Promise.resolve());
  const viewedOpSeqRef = useRef<Record<string, number>>({});
  const planItemsButtonRef = useRef<HTMLButtonElement | null>(null);
  const rateLimitUntilRef = useRef<number>(0);
  // Latest create/reply request per busy key; only that request clears the busy flag.
  const writeBusyTokenRef = useRef<Record<string, object>>({});
  // Bumped whenever a cooldown starts. A request that succeeds may only clear the
  // cooldown when no new one started while it was in flight; comparing deadlines
  // doesn't work because the expiry timer resets rateLimitUntilRef to 0.
  const rateLimitSeqRef = useRef<number>(0);
  // Mode of the cooldown card on screen, kept after expiry until something clears it.
  const rateLimitModeRef = useRef<RateLimitMode | null>(null);

  const isRateLimitCooldownActive = useCallback(() => {
    const until = rateLimitUntilRef.current;
    return until === Number.POSITIVE_INFINITY || Date.now() < until;
  }, []);

  const clearRateLimitCooldown = useCallback(() => {
    if (rateLimitUntilRef.current !== 0) {
      setCooldownReleaseNonce((n) => n + 1);
    }
    rateLimitUntilRef.current = 0;
    rateLimitModeRef.current = null;
    setRateLimitCooldown(null);
  }, []);

  /** Clear the cooldown only if none started since `seq` was read from rateLimitSeqRef. */
  const clearRateLimitCooldownSince = useCallback(
    (seq: number) => {
      if (rateLimitSeqRef.current === seq) {
        clearRateLimitCooldown();
      }
    },
    [clearRateLimitCooldown],
  );

  /**
   * After a successful reload: clear the cooldown, or, when a write 429 arrived during
   * the reload, keep its deadline but stop treating it as a read cooldown since the
   * protected payloads are back.
   */
  const settleCooldownAfterReload = useCallback(
    (seq: number) => {
      if (rateLimitSeqRef.current === seq) {
        clearRateLimitCooldown();
      } else if (rateLimitModeRef.current === 'read') {
        rateLimitModeRef.current = 'mutation';
        setRateLimitCooldown((prev) => (prev ? { ...prev, mode: 'mutation' } : prev));
      }
    },
    [clearRateLimitCooldown],
  );

  const updateSession = useCallback((nextSession: SessionInfo | null) => {
    sessionRef.current = nextSession;
    setSession(nextSession);
  }, []);

  useEffect(() => {
    sessionRef.current = session;
  }, [session]);

  useEffect(() => {
    logoutErrorRef.current = logoutError;
  }, [logoutError]);

  useEffect(() => {
    preservedActorIdRef.current = preservedActorId;
  }, [preservedActorId]);

  const bumpReadEpoch = useCallback(() => {
    fileSchedulerRef.current?.detachSnapshot();
    epochControllerRef.current.abort();
    const nextController = new AbortController();
    epochControllerRef.current = nextController;
    contextEpochRef.current += 1;
    refetchInFlightEpochRef.current = null;
    refetchQueuedEpochRef.current = null;
    return {
      epoch: contextEpochRef.current,
      signal: nextController.signal,
    };
  }, []);

  const bumpContextEpoch = useCallback(() => {
    writeControllerRef.current.abort();
    writeControllerRef.current = new AbortController();
    writeEpochRef.current += 1;
    return bumpReadEpoch();
  }, [bumpReadEpoch]);

  const isCurrentEpoch = useCallback((epoch: number, signal?: AbortSignal) => {
    return contextEpochRef.current === epoch && !signal?.aborted;
  }, []);

  const isCurrentWriteEpoch = useCallback((epoch: number, signal: AbortSignal) => {
    return writeEpochRef.current === epoch && !signal.aborted;
  }, []);

  const setUnsettledAttempts = useCallback(
    (scope: string, draftKey: string, attempts: UnsettledAttempt[]) => {
      const nextBucket = { ...unsettledKeysRef.current[scope] };
      if (attempts.length === 0) {
        delete nextBucket[draftKey];
      } else {
        nextBucket[draftKey] = attempts;
      }
      const next = { ...unsettledKeysRef.current, [scope]: nextBucket };
      unsettledKeysRef.current = next;
      setUnsettledKeys(next);
    },
    [],
  );

  /** Forgets the unsettled attempt made under `key`, whose outcome the server confirmed. */
  const forgetUnsettledKey = useCallback(
    (scope: string, draftKey: string, key: string) => {
      const attempts = unsettledKeysRef.current[scope]?.[draftKey] ?? [];
      if (!attempts.some((a) => a.key === key)) return;
      setUnsettledAttempts(scope, draftKey, attempts.filter((a) => a.key !== key));
    },
    [setUnsettledAttempts],
  );

  const draftIdempotencyKey = useCallback((scope: string, draftKey: string, body: string) => {
    const attempts = unsettledKeysRef.current[scope]?.[draftKey] ?? [];
    const existing = idempotencyKeysRef.current[scope]?.[draftKey];
    // Text that may already have committed replays its own key. Otherwise keep the draft's key,
    // unless that key belongs to an attempt with other text: reusing it would get a 422.
    const key =
      attempts.find((a) => a.body === body)?.key ??
      (existing && !attempts.some((a) => a.key === existing) ? existing : newIdempotencyKey());
    if (key === existing) return key;
    idempotencyKeysRef.current = {
      ...idempotencyKeysRef.current,
      [scope]: { ...idempotencyKeysRef.current[scope], [draftKey]: key },
    };
    return key;
  }, []);

  /**
   * Releases the draft's key once the server answered for it. `committedKey` is forgotten as an
   * unsettled attempt; a 422 passes null, since the attempt it collided with stays unconfirmed.
   */
  const dropIdempotencyKey = useCallback((scope: string, draftKey: string, committedKey: string | null) => {
    if (committedKey !== null) forgetUnsettledKey(scope, draftKey, committedKey);
    const bucket = idempotencyKeysRef.current[scope];
    if (!bucket || !(draftKey in bucket)) return;
    const nextBucket = { ...bucket };
    delete nextBucket[draftKey];
    idempotencyKeysRef.current = { ...idempotencyKeysRef.current, [scope]: nextBucket };
  }, [forgetUnsettledKey]);

  /**
   * Remembers a write that may have committed under `key`. Only a server answer for that same
   * key clears it: a later 4xx (such as a 429) proves nothing about the earlier attempt.
   */
  const rememberUnsettledKey = useCallback(
    (
      scope: string,
      draftKey: string,
      key: string,
      body: string,
      draftsGeneration: number,
      planPayloads?: PlanCreatePayload[],
      planPhase?: PlanUnsettledPhase,
    ) => {
      if (draftsGeneration !== draftsGenerationRef.current) return;
      const others = (unsettledKeysRef.current[scope]?.[draftKey] ?? []).filter(
        (a) => a.key !== key && a.body !== body,
      );
      const nextAttempt: UnsettledAttempt =
        planPayloads && planPayloads.length > 0
          ? planPhase
            ? { key, body, planPayloads, planPhase }
            : { key, body, planPayloads }
          : { key, body };
      setUnsettledAttempts(scope, draftKey, [...others, nextAttempt].slice(-UNSETTLED_PER_DRAFT));
    },
    [setUnsettledAttempts],
  );

  const clearProtectedPayloads = useCallback(() => {
    setComparison(null);
    setRetainedTarget(null);
    setReviewVersion(null);
    setViewedVersion(null);
    setFileContents({});
    setFileLoading({});
    setFileErrors({});
    setSelectedSubmitIds(new Set());
    submitConflictRef.current = null;
    setSubmitConflict(null);
    setSubmitError(null);
    setSubmitBusy(false);
    setViewedBannerError(null);
    setPendingViewed({});
    setViewedBusyKeys({});
    setCompareError(null);
    setCompareLoading(false);
    setComparePreparing(false);
    setActiveFileKey(null);
    setSidebarOpen(false);
    setAccessDenied(null);
    setPlanTitle(null);
    setPlanLoading(false);
    setPlanHasView(false);
    // Create and reply busy flags are cleared by their own request when it settles
    // (see writeBusyTokenRef). A read 429 lets those writes finish, and clearing the
    // flag here would let the draft be cancelled (dropping its idempotency key) and
    // resent while the first request is still in flight.
    setEditBusyIds({});
    setDeleteBusyIds({});
    setCompleteBusyIds({});
    setLiveState('offline');
    initializedGenRef.current = null;
    reviewRevisionRef.current = null;
    reviewGenRef.current = null;
    reviewTargetRef.current = null;
    reviewCommentsRef.current = [];
    viewedRevisionRef.current = null;
    viewedGenRef.current = null;
    viewedTargetRef.current = null;
    viewedStateRef.current = null;
    viewedSettledRef.current = false;
    setViewedSettled(false);
    loadedFileKeysRef.current.clear();
    failedFileKeysRef.current.clear();
    lastRefetchFailedRef.current = false;
    viewedOpSeqRef.current = {};
  }, []);

  const updateScopedDrafts = useCallback(
    (
      updater: (
        prev: Record<string, Record<string, string>>,
      ) => Record<string, Record<string, string>>,
    ) => {
      const next = updater(scopedDraftsRef.current);
      scopedDraftsRef.current = next;
      // A discarded draft's key must not leak into a new draft that reuses its draft key.
      idempotencyKeysRef.current = retainDraftKeys(idempotencyKeysRef.current, next);
      setScopedDrafts(next);
    },
    [],
  );

  const updateScopedEditBaselines = useCallback(
    (
      updater: (
        prev: Record<string, Record<string, EditBaseline>>,
      ) => Record<string, Record<string, EditBaseline>>,
    ) => {
      const next = updater(scopedEditBaselinesRef.current);
      scopedEditBaselinesRef.current = next;
      setScopedEditBaselines(next);
    },
    [],
  );

  const clearAllDrafts = useCallback(() => {
    preservedActorIdRef.current = null;
    setPreservedActorId(null);
    scopedDraftsRef.current = {};
    idempotencyKeysRef.current = {};
    unsettledKeysRef.current = {};
    setUnsettledKeys({});
    draftsGenerationRef.current += 1;
    setScopedDrafts({});
    setScopedOpenFileComposers({});
    setScopedLineComposers({});
    setScopedOpenEdits({});
    scopedEditBaselinesRef.current = {};
    setScopedEditBaselines({});
    setScopedOpenReplies({});
    setScopedCreateErrors({});
    setScopedEditErrors({});
    setScopedDeleteErrors({});
    setScopedReplyErrors({});
    setScopedCompleteErrors({});
  }, []);

  const resetCompareView = useCallback(() => {
    bumpContextEpoch();
    clearProtectedPayloads();
    if (!isRateLimitCooldownActive()) {
      clearRateLimitCooldown();
    }
  }, [bumpContextEpoch, clearProtectedPayloads, isRateLimitCooldownActive, clearRateLimitCooldown]);

  const cooldownUntilMs = rateLimitCooldown?.untilMs ?? null;
  const cooldownElapsed = rateLimitCooldown?.elapsed ?? true;
  useEffect(() => {
    if (cooldownUntilMs === null || cooldownElapsed) {
      return;
    }
    return scheduleCooldownExpiry(cooldownUntilMs, () => {
      // A newer 429 may have moved the deadline before this render's cleanup cancelled the
      // timer; only the timer for the current deadline may end the cooldown.
      if (rateLimitUntilRef.current !== cooldownUntilMs) return;
      rateLimitUntilRef.current = 0;
      setCooldownReleaseNonce((n) => n + 1);
      setRateLimitCooldown((prev) =>
        prev && prev.untilMs === cooldownUntilMs ? { ...prev, elapsed: true } : prev,
      );
    });
  }, [cooldownUntilMs, cooldownElapsed]);

  useEffect(() => {
    const onPopState = () => {
      const next = {
        pathname: window.location.pathname,
        search: window.location.search,
      };
      if (
        next.pathname === locationUrlRef.current.pathname &&
        next.search === locationUrlRef.current.search
      ) {
        return;
      }
      locationUrlRef.current = next;
      setLocationUrl(next);
      resetCompareView();
      setAuthBanner(null);
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, [resetCompareView]);

  // Load runtime config and current session on startup
  useEffect(() => {
    let active = true;
    const controller = new AbortController();
    (async () => {
      try {
        const loadedConfig = await ReviewApiClient.loadConfig();
        if (!active) return;
        setConfig(loadedConfig);
        const api = new ReviewApiClient(loadedConfig);
        try {
          const loadedSession = await api.getSessionWhenReady(controller.signal);
          if (!active) return;
          updateSession(loadedSession);
          setAuthChecked(true);
        } catch (error) {
          if (!active) return;
          setAuthChecked(true);
          if (isApiError(error)) {
            if (error.status === 429) {
              const schedule = createCooldownSchedule(
                error.retryAfterSeconds ?? DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS,
              );
              rateLimitUntilRef.current = schedule.untilMs;
              rateLimitSeqRef.current += 1;
              rateLimitModeRef.current = 'session';
              setRateLimitCooldown({
                mode: 'session',
                code: error.code,
                message: error.message,
                retryAfterSeconds: schedule.retryAfterSeconds,
                untilMs: schedule.untilMs,
                elapsed: false,
                actorId: null,
              });
            }
            setAuthBanner({ code: error.code, message: error.message });
          } else {
            setAuthBanner({
              code: 'auth_check_failed',
              message: 'Failed to check GitHub authentication session.',
            });
          }
        }
      } catch (error) {
        if (!active) return;
        setConfigError(
          isApiError(error)
            ? error.message
            : 'Unable to load harnx-review runtime configuration.',
        );
        setAuthChecked(true);
      }
    })();
    return () => {
      active = false;
      controller.abort();
    };
  }, [updateSession]);

  const route: AppRoute = useMemo(() => {
    if (!config) {
      return { kind: 'home' };
    }
    return parseCompareRoute(locationUrl.pathname, locationUrl.search, config.public_base);
  }, [config, locationUrl]);

  const navigateTo = useCallback(
    (nextPath: string) => {
      const url = new URL(nextPath, window.location.origin);
      const next = { pathname: url.pathname, search: url.search };
      window.history.pushState(null, '', `${next.pathname}${next.search}`);
      resetCompareView();
      setAuthBanner(null);
      locationUrlRef.current = next;
      setLocationUrl(next);
    },
    [resetCompareView],
  );

  const target: ReviewTarget | null = useMemo(() => {
    return comparison?.target ?? retainedTarget ?? reviewVersion?.review.target ?? null;
  }, [comparison, retainedTarget, reviewVersion]);

  const generation = reviewVersion?.review.generation ?? null;

  const reviewScopeKey = useMemo(
    () => makeReviewScopeKey(session?.actor.github_user_id, target, generation),
    [session, target, generation],
  );

  const compareScopeKey = useMemo(
    () =>
      makeCompareScopeKey(
        session?.actor.github_user_id,
        target,
        generation,
        comparison?.snapshot,
      ),
    [session, target, generation, comparison],
  );

  const syncSelectionForNewReview = useCallback(
    (nextReview: ReviewVersion, actorId: number | null) => {
      const nextGen = nextReview.review.generation;
      if (initializedGenRef.current !== nextGen) {
        initializedGenRef.current = nextGen;
        if (actorId !== null) {
          const existingReady = nextReview.review.reviewers[String(actorId)];
          if (existingReady) {
            setSelectedSubmitIds(new Set(existingReady.selected.map((item) => item.id)));
          } else {
            const ownIds = nextReview.review.comments
              .filter(
                (c) => c.author.kind === 'github' && c.author.github_user_id === actorId,
              )
              .map((c) => c.id);
            setSelectedSubmitIds(new Set(ownIds));
          }
        } else {
          setSelectedSubmitIds(new Set());
        }
        return;
      }

      // Preserve user's explicit checkboxes across SSE/mutation updates, dropping deleted comments
      setSelectedSubmitIds((prev) => {
        const ownCommentIds = new Set(
          nextReview.review.comments
            .filter(
              (c) =>
                actorId !== null &&
                c.author.kind === 'github' &&
                c.author.github_user_id === actorId,
            )
            .map((c) => c.id),
        );
        const filtered = new Set<string>();
        for (const id of prev) {
          if (ownCommentIds.has(id)) {
            filtered.add(id);
          }
        }
        return filtered;
      });
    },
    [],
  );

  const applyReviewState = useCallback(
    (
      nextReview: ReviewVersion,
      actorId: number | null,
      options?: { syncSelection?: boolean },
    ): boolean => {
      const nextTarget = nextReview.review.target;
      const nextGen = nextReview.review.generation;
      if (
        reviewTargetRef.current !== null &&
        isSameReviewTarget(reviewTargetRef.current, nextTarget) &&
        reviewGenRef.current === nextGen &&
        reviewRevisionRef.current !== null &&
        nextReview.revision < reviewRevisionRef.current
      ) {
        return false;
      }
      reviewTargetRef.current = nextTarget;
      reviewGenRef.current = nextGen;
      reviewRevisionRef.current = nextReview.revision;
      reviewCommentsRef.current = nextReview.review.comments;
      setReviewVersion(nextReview);
      const prevConflict = submitConflictRef.current;
      if (
        prevConflict &&
        (prevConflict.generation !== nextGen || prevConflict.refreshedRevision !== nextReview.revision)
      ) {
        setActiveSubmitConflict(null);
        setSubmitError(formatStaleSubmitConflictNotice(prevConflict, nextGen, nextReview.revision));
      }
      if (options?.syncSelection !== false) {
        syncSelectionForNewReview(nextReview, actorId);
      }
      return true;
    },
    [setActiveSubmitConflict, syncSelectionForNewReview],
  );

  const applyViewedState = useCallback(
    (nextViewed: ViewedVersion, activeTarget: ReviewTarget): boolean => {
      const nextGen = nextViewed.viewed.generation;
      if (
        viewedTargetRef.current !== null &&
        isSameReviewTarget(viewedTargetRef.current, activeTarget) &&
        viewedGenRef.current === nextGen &&
        viewedRevisionRef.current !== null &&
        nextViewed.revision < viewedRevisionRef.current
      ) {
        return false;
      }
      viewedTargetRef.current = activeTarget;
      viewedGenRef.current = nextGen;
      viewedRevisionRef.current = nextViewed.revision;
      viewedStateRef.current = nextViewed.viewed;
      viewedSettledRef.current = true;
      setViewedSettled(true);
      setViewedVersion(nextViewed);
      return true;
    },
    [],
  );

  const applyRateLimitCooldown = useCallback(
    (error: ApiError, mode: RateLimitMode) => {
      const fresh = createCooldownSchedule(
        error.retryAfterSeconds ?? DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS,
      );
      // A write 429 arriving while the read-429 card is up must not replace it: the
      // protected payloads are gone and only that card offers Retry. Keep the later
      // of the two deadlines so neither Retry-After is cut short.
      const keepRead = mode !== 'read' && rateLimitModeRef.current === 'read';
      const effectiveMode: RateLimitMode = keepRead ? 'read' : mode;
      const schedule =
        isRateLimitCooldownActive() && rateLimitUntilRef.current > fresh.untilMs
          ? {
              untilMs: rateLimitUntilRef.current,
              retryAfterSeconds:
                rateLimitUntilRef.current === Number.POSITIVE_INFINITY
                  ? fresh.retryAfterSeconds
                  : Math.max(
                      fresh.retryAfterSeconds,
                      Math.ceil((rateLimitUntilRef.current - Date.now()) / 1000),
                    ),
            }
          : fresh;
      rateLimitUntilRef.current = schedule.untilMs;
      rateLimitSeqRef.current += 1;
      rateLimitModeRef.current = effectiveMode;
      if (mode === 'read') {
        // Reads only: an in-flight comment/reply may already be committed, so let it finish.
        bumpReadEpoch();
        clearProtectedPayloads();
      } else if (mode === 'file') {
        fileSchedulerRef.current?.abortForCooldown();
      }
      setRateLimitCooldown({
        mode: effectiveMode,
        code: error.code,
        message: error.message,
        retryAfterSeconds: schedule.retryAfterSeconds,
        untilMs: schedule.untilMs,
        elapsed: false,
        actorId:
          sessionRef.current?.actor.github_user_id ?? preservedActorIdRef.current ?? null,
      });
    },
    [bumpReadEpoch, clearProtectedPayloads, isRateLimitCooldownActive],
  );

  const handleUnauthorized = useCallback(
    (code: string, message: string) => {
      authCheckSeqRef.current += 1;
      const activeActorId = sessionRef.current?.actor.github_user_id ?? null;
      if (activeActorId !== null) {
        preservedActorIdRef.current = activeActorId;
        setPreservedActorId(activeActorId);
      }
      bumpContextEpoch();
      clearProtectedPayloads();
      clearRateLimitCooldown();
      updateSession(null);
      setCsrfChecking(false);
      setSessionRefreshError(null);
      setLogoutError(null);
      setAuthBanner({ code, message });
    },
    [bumpContextEpoch, clearProtectedPayloads, clearRateLimitCooldown, updateSession],
  );

  const handleForbidden = useCallback(
    (code: string, message: string) => {
      authCheckSeqRef.current += 1;
      bumpContextEpoch();
      clearProtectedPayloads();
      clearRateLimitCooldown();
      clearAllDrafts();
      setCsrfChecking(false);
      setSessionRefreshError(null);
      setAuthBanner(null);
      setAccessDenied({ code, message });
    },
    [bumpContextEpoch, clearProtectedPayloads, clearRateLimitCooldown, clearAllDrafts],
  );

  const handleCsrfRejected = useCallback(async () => {
    if (!client) return;
    const seq = ++authCheckSeqRef.current;
    const priorActorId =
      sessionRef.current?.actor.github_user_id ?? preservedActorIdRef.current ?? null;
    if (priorActorId !== null) {
      preservedActorIdRef.current = priorActorId;
      setPreservedActorId(priorActorId);
    }
    bumpContextEpoch();
    clearProtectedPayloads();
    updateSession(null);
    setLogoutError(null);
    setSessionRefreshError(null);
    setAuthBanner(null);
    setCsrfChecking(true);

    try {
      const fresh = await client.getSession();
      if (authCheckSeqRef.current !== seq) return;
      setCsrfChecking(false);

      if (fresh) {
        clearRateLimitCooldown();
        if (priorActorId !== null && fresh.actor.github_user_id === priorActorId) {
          preservedActorIdRef.current = null;
          setPreservedActorId(null);
          setLogoutError(null);
          setAccessDenied(null);
          setSessionRefreshError(null);
          updateSession(fresh);
          setCompareRefreshNonce((n) => n + 1);
          setAuthBanner({
            code: 'csrf_refreshed',
            message:
              'Your session security token was refreshed from another tab. Your unsaved edits were preserved — please retry your last action.',
          });
        } else {
          clearAllDrafts();
          setLogoutError(null);
          setAccessDenied(null);
          setSessionRefreshError(null);
          updateSession(fresh);
          setCompareRefreshNonce((n) => n + 1);
          setAuthBanner({
            code: 'session_changed',
            message:
              'Signed-in GitHub account changed; cleared previous session state and drafts.',
          });
        }
      } else {
        clearRateLimitCooldown();
        setSessionRefreshError(null);
        setAuthBanner({
          code: 'authentication_required',
          message:
            'Your GitHub session expired or was revoked. Sign in again — your unsaved editor text is preserved for this account.',
        });
      }
    } catch (error) {
      if (authCheckSeqRef.current !== seq) return;
      setCsrfChecking(false);
      if (
        isApiError(error) &&
        ((error.status === 403 && error.code !== 'csrf_rejected') ||
          (error.status === 404 && error.code === 'ref_unavailable'))
      ) {
        handleForbidden(error.code, error.message);
        return;
      }
      if (isApiError(error) && error.status === 429) {
        applyRateLimitCooldown(error, 'session');
      }
      const formatted: FormErrorState = isApiError(error)
        ? { code: error.code, message: error.message }
        : {
            code: 'network_error',
            message:
              error instanceof Error ? error.message : 'Failed to verify GitHub session.',
          };
      setSessionRefreshError(formatted);
      setAuthBanner(null);
    }
  }, [
    client,
    bumpContextEpoch,
    clearProtectedPayloads,
    clearRateLimitCooldown,
    applyRateLimitCooldown,
    updateSession,
    clearAllDrafts,
    handleForbidden,
  ]);

  const handleApiFailure = useCallback(
    (error: unknown, mode: 'read' | 'file' | 'mutation' = 'mutation'): FormErrorState => {
      if (isApiError(error)) {
        if (error.status === 401) {
          // Local mode has no session to renew: GitHub rejected the server's own token, so the
          // token card shows the server's message instead of asking for a sign-in.
          handleUnauthorized(
            error.code,
            config?.auth_required === false
              ? error.message
              : 'Your GitHub session expired or was revoked. Sign in again — your unsaved editor text is preserved for this account.',
          );
        } else if (error.status === 403 && error.code === 'csrf_rejected') {
          void handleCsrfRejected();
        } else if (
          error.status === 403 ||
          (error.status === 404 && error.code === 'ref_unavailable')
        ) {
          handleForbidden(error.code, error.message);
        } else if (error.status === 429) {
          applyRateLimitCooldown(error, mode);
        } else if (mode === 'mutation' && isPreparingError(error)) {
          return {
            code: 'preparing',
            message: 'Repository is updating; try again in a moment',
          };
        }
        return { code: error.code, message: error.message };
      }
      return {
        code: 'network_error',
        message: error instanceof Error ? error.message : 'Request failed.',
      };
    },
    [config, handleUnauthorized, handleCsrfRejected, handleForbidden, applyRateLimitCooldown],
  );

  const loadComparison = useCallback(
    async (params: CompareRouteParams) => {
      const activeSession = sessionRef.current;
      if (!client || !activeSession || logoutErrorRef.current || isRateLimitCooldownActive()) {
        return;
      }

      const capturedActorId = activeSession.actor.github_user_id;
      // Success clears the cooldown only if no write 429 arrived during the reload.
      const capturedCooldownSeq = rateLimitSeqRef.current;
      // A reload (including the explicit retry after a read 429) replaces reads, not writes.
      const { epoch: capturedEpoch, signal: epochSignal } = bumpReadEpoch();
      clearProtectedPayloads();
      const requestScope = { csrfToken: activeSession.csrf_token, signal: epochSignal };
      const preparingDeadlineMs = Date.now() + PREPARING_MAX_WAIT_MS;
      const onPreparing = () => {
        if (isCurrentEpoch(capturedEpoch, epochSignal)) {
          setComparePreparing(true);
        }
      };
      setCompareLoading(true);
      setComparePreparing(false);
      let comparisonCommitted = false;

      try {
        if (params.snapshot) {
          const verified = await client.reopenSnapshotWhenReady(params.snapshot, requestScope, {
            deadlineMs: preparingDeadlineMs,
            onPreparing,
          });
          if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
          const openedReview = await client.openReviewWhenReady(verified.snapshot, requestScope, {
            deadlineMs: preparingDeadlineMs,
            onPreparing,
          });
          if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
          if (!isSameReviewTarget(openedReview.review.target, verified.target)) return;

          const syntheticComparison: Comparison = {
            snapshot: verified.snapshot,
            target: verified.target,
            files: verified.files,
            url: window.location.href,
            branches: {
              base: params.base_label ?? null,
              head: params.head_label ?? null,
              remote_head_matches_pin: false,
            },
            pr: {
              pull_request: null,
              open_url: null,
              unavailable: false,
            },
          };
          setComparison(syntheticComparison);
          setRetainedTarget(verified.target);
          comparisonCommitted = true;
          applyReviewState(openedReview, capturedActorId);

          const viewed = await client.getViewed(
            verified.target,
            openedReview.review.generation,
            epochSignal,
          );
          if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
          const viewedApplied =
            viewed.viewed.github_user_id === capturedActorId &&
            applyViewedState(viewed, verified.target);
          viewedSettledRef.current = true;
          setViewedSettled(true);
          if (!viewedApplied) {
            fileSchedulerRef.current?.syncEligibleVisible();
          }
          settleCooldownAfterReload(capturedCooldownSeq);
          return;
        }

        const result = await client.compareWhenReady(params, {
          signal: epochSignal,
          deadlineMs: preparingDeadlineMs,
          onPreparing,
        });
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (result.review && !isSameReviewTarget(result.review.review.target, result.target)) {
          return;
        }

        setComparison(result);
        setRetainedTarget(result.target);
        comparisonCommitted = true;
        let viewedApplied = false;
        if (result.review) {
          applyReviewState(result.review, capturedActorId);
          const viewed = await client.getViewed(
            result.target,
            result.review.review.generation,
            epochSignal,
          );
          if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
          if (viewed.viewed.github_user_id === capturedActorId) {
            viewedApplied = applyViewedState(viewed, result.target);
          }
        }
        viewedSettledRef.current = true;
        setViewedSettled(true);
        if (!viewedApplied) {
          fileSchedulerRef.current?.syncEligibleVisible();
        }
        settleCooldownAfterReload(capturedCooldownSeq);
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'read');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (comparisonCommitted) {
          viewedSettledRef.current = true;
          setViewedSettled(true);
          if (!isRateLimitCooldownActive()) {
            fileSchedulerRef.current?.syncEligibleVisible();
          }
        }
        setCompareError(formatted);

        // If pinned code snapshot is unavailable (410) or stale (409), attempt retained review read
        if (isApiError(error) && (error.status === 410 || error.status === 409)) {
          let fallbackTarget: ReviewTarget | null = null;
          if (params.snapshot?.worktree) {
            fallbackTarget = {
              kind: 'worktree',
              repo_id: params.snapshot.repo.id,
              mapping: params.snapshot.worktree.mapping,
              head_sha: params.snapshot.head_sha,
              fingerprint: params.snapshot.worktree.fingerprint,
            };
          } else if (params.snapshot && /^[0-9a-f]{40}$/.test(params.snapshot.head_sha)) {
            fallbackTarget = {
              kind: params.snapshot.source === 'local' ? 'local_commit' : 'commit',
              repo_id: params.snapshot.repo.id,
              head_sha: params.snapshot.head_sha,
            };
          } else if (params.repo_id && /^[0-9a-f]{40}$/.test(params.head)) {
            fallbackTarget = {
              kind: params.source === 'local' ? 'local_commit' : 'commit',
              repo_id: params.repo_id,
              head_sha: params.head,
            };
          }
          if (fallbackTarget) {
            setRetainedTarget(fallbackTarget);
            try {
              const retained = await client.getReview(fallbackTarget, epochSignal);
              if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
              if (!isSameReviewTarget(retained.review.target, fallbackTarget)) return;
              applyReviewState(retained, capturedActorId);
              const viewed = await client.getViewed(
                fallbackTarget,
                retained.review.generation,
                epochSignal,
              );
              if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
              if (viewed.viewed.github_user_id === capturedActorId) {
                applyViewedState(viewed, fallbackTarget);
              }
              settleCooldownAfterReload(capturedCooldownSeq);
            } catch (innerError) {
              if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
              if (
                isApiError(innerError) &&
                (innerError.status === 401 ||
                  innerError.status === 403 ||
                  innerError.status === 429 ||
                  (innerError.status === 404 && innerError.code === 'ref_unavailable'))
              ) {
                handleApiFailure(innerError, 'read');
              }
            }
          }
        }
      } finally {
        if (isCurrentEpoch(capturedEpoch, epochSignal)) {
          setCompareLoading(false);
          setComparePreparing(false);
        }
      }
    },
    [
      client,
      bumpReadEpoch,
      clearProtectedPayloads,
      settleCooldownAfterReload,
      isRateLimitCooldownActive,
      isCurrentEpoch,
      handleApiFailure,
      applyReviewState,
      applyViewedState,
    ],
  );

  // Trigger compare load when route is compare and session is active
  const sessionActorId = session?.actor.github_user_id ?? null;
  const hasLogoutError = logoutError !== null;
  useEffect(() => {
    if (!config || !client || sessionActorId === null || hasLogoutError) {
      return;
    }
    if (route.kind !== 'compare') {
      if (route.kind !== 'plan') {
        bumpContextEpoch();
      }
      return;
    }

    const params = route.params;
    void (async () => {
      await Promise.resolve();
      if (
        sessionRef.current?.actor.github_user_id === sessionActorId &&
        !logoutErrorRef.current &&
        !isRateLimitCooldownActive()
      ) {
        await loadComparison(params);
      }
    })();
  }, [
    config,
    client,
    sessionActorId,
    hasLogoutError,
    compareRefreshNonce,
    route,
    bumpContextEpoch,
    loadComparison,
    isRateLimitCooldownActive,
  ]);

  const fetchSingleFile = useCallback(
    async (
      snapshot: Snapshot,
      file: FileEntry,
      callerSignal?: AbortSignal,
    ): Promise<FileFetchOutcome> => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      if (!client || !activeSession || isRateLimitCooldownActive()) {
        return { status: 'done' };
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      // Use setTimeout + AbortController rather than AbortSignal.timeout() so Vitest fake
      // timers drive the deadline and `timedOut` distinguishes it from caller/epoch aborts.
      const timeoutController = new AbortController();
      let timedOut = false;
      const timeoutId = globalThis.setTimeout(() => {
        timedOut = true;
        timeoutController.abort();
      }, FILE_FETCH_TIMEOUT_MS);
      const { signal: combinedSignal, cleanup } = combineSignals(
        epochSignal,
        callerSignal,
        timeoutController.signal,
      );
      const key = fileKey(file);
      let isRateLimitedError = false;
      let retryingPreparing = false;

      setFileLoading((prev) => ({ ...prev, [key]: true }));
      failedFileKeysRef.current.delete(key);
      setFileErrors((prev) => {
        if (!prev[key]) return prev;
        const next = { ...prev };
        delete next[key];
        return next;
      });
      try {
        const content = await client.getFile(snapshot, file, {
          csrfToken: activeSession.csrf_token,
          signal: combinedSignal,
        });
        if (!isCurrentEpoch(capturedEpoch, epochSignal) || callerSignal?.aborted) {
          return { status: 'done' };
        }
        loadedFileKeysRef.current.add(key);
        setFileContents((prev) => ({ ...prev, [key]: content }));
        clearRateLimitCooldownSince(capturedCooldownSeq);
        return { status: 'done' };
      } catch (error) {
        isRateLimitedError = isApiError(error) && error.status === 429;
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) {
          return { status: 'done' };
        }
        if (callerSignal?.aborted && !isRateLimitedError) {
          if (isRateLimitCooldownActive()) {
            const rateLimitError: FormErrorState = {
              code: 'github_rate_limited',
              message: 'GitHub rate limit reached; wait before explicitly retrying',
            };
            failedFileKeysRef.current.add(key);
            setFileErrors((prev) => ({
              ...prev,
              [key]: rateLimitError,
            }));
          }
          return { status: 'done' };
        }
        if (timedOut && !isRateLimitedError) {
          const timeoutError: FormErrorState = {
            code: 'request_timeout',
            message: 'Timed out loading file diff. Click Retry to try again.',
          };
          failedFileKeysRef.current.add(key);
          setFileErrors((prev) => ({ ...prev, [key]: timeoutError }));
          return { status: 'done' };
        }
        if (isPreparingError(error)) {
          retryingPreparing = true;
          return { status: 'preparing', error };
        }
        const formatted = handleApiFailure(error, 'file');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) {
          return { status: 'done' };
        }
        failedFileKeysRef.current.add(key);
        setFileErrors((prev) => ({ ...prev, [key]: formatted }));
        if (isApiError(error) && (error.status === 409 || error.status === 410)) {
          setCompareError(formatted);
        }
        return { status: 'done' };
      } finally {
        globalThis.clearTimeout(timeoutId);
        cleanup();
        if (
          !retryingPreparing &&
          isCurrentEpoch(capturedEpoch, epochSignal) &&
          (!callerSignal?.aborted || isRateLimitedError || isRateLimitCooldownActive())
        ) {
          setFileLoading((prev) => ({ ...prev, [key]: false }));
        }
      }
    },
    [client, isCurrentEpoch, handleApiFailure, isRateLimitCooldownActive, clearRateLimitCooldownSince],
  );

  const fetchSingleFileRef = useRef(fetchSingleFile);
  const handleApiFailureRef = useRef(handleApiFailure);

  useLayoutEffect(() => {
    clientRef.current = client;
    accessDeniedRef.current = accessDenied;
    comparisonSnapshotRef.current = comparison?.snapshot ?? null;
    fetchSingleFileRef.current = fetchSingleFile;
    handleApiFailureRef.current = handleApiFailure;
  }, [client, accessDenied, comparison, fetchSingleFile, handleApiFailure]);

  useLayoutEffect(() => {
    const scheduler = new FileFetchScheduler({
      canDispatch: () =>
        Boolean(
          clientRef.current &&
            sessionRef.current &&
            !logoutErrorRef.current &&
            !accessDeniedRef.current &&
            !isRateLimitCooldownActive(),
        ),
      isEligible: (key, file, reason) => {
        if (loadedFileKeysRef.current.has(key)) {
          return false;
        }
        if (reason === 'visibility') {
          if (failedFileKeysRef.current.has(key) || !viewedSettledRef.current) {
            return false;
          }
          const snapshot = comparisonSnapshotRef.current;
          if (!snapshot) {
            return false;
          }
          const match = matchViewedForFile(viewedStateRef.current, snapshot, file);
          return !match.collapsed;
        }
        return true;
      },
      startFetch: (snapshot, file, signal) => fetchSingleFileRef.current(snapshot, file, signal),
      onPreparingExhausted: (snapshot, file, error) => {
        if (
          epochControllerRef.current.signal.aborted ||
          comparisonSnapshotRef.current !== snapshot
        ) {
          return;
        }
        const key = fileKey(file);
        const formatted = handleApiFailureRef.current(error, 'file');
        failedFileKeysRef.current.add(key);
        setFileErrors((prev) => ({ ...prev, [key]: formatted }));
        setFileLoading((prev) => ({ ...prev, [key]: false }));
      },
      onPreparingCancelled: (snapshot, file) => {
        if (
          epochControllerRef.current.signal.aborted ||
          comparisonSnapshotRef.current !== snapshot
        ) {
          return;
        }
        const key = fileKey(file);
        setFileLoading((prev) => ({ ...prev, [key]: false }));
      },
    });
    fileSchedulerRef.current = scheduler;
    return () => {
      scheduler.resetBatch();
      if (fileSchedulerRef.current === scheduler) {
        fileSchedulerRef.current = null;
      }
    };
  }, [isRateLimitCooldownActive]);

  const handleFileVisibilityChange = useCallback(
    (changes: ReadonlyArray<{ key: string; visible: boolean }>) => {
      fileSchedulerRef.current?.updateVisibility(changes);
    },
    [],
  );

  const handleFileVisibilityReset = useCallback(() => {
    fileSchedulerRef.current?.clearVisibleKeys();
  }, []);

  // Keep the bounded file-fetch scheduler scoped to the active comparison and
  // resume eligible visible cards when viewed state or cooldown changes.
  useEffect(() => {
    const scheduler = fileSchedulerRef.current;
    if (!scheduler) return;
    if (!comparison || !client || !session) {
      scheduler.setComparisonContext(null);
      return;
    }
    scheduler.setComparisonContext(comparison);
  }, [comparison, client, session]);

  useEffect(() => {
    void viewedVersion;
    void cooldownReleaseNonce;
    fileSchedulerRef.current?.syncEligibleVisible();
  }, [viewedVersion, cooldownReleaseNonce]);

  const refetchReviewAndViewed = useCallback(
    async (overrides?: {
      epoch?: number;
      signal?: AbortSignal;
      target?: ReviewTarget;
      generation?: string;
      actorId?: number;
    }) => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const activeTarget = overrides?.target ?? target;
      const activeGen = overrides?.generation ?? generation;
      const activeActorId = overrides?.actorId ?? activeSession?.actor.github_user_id;
      if (
        !client ||
        !activeSession ||
        !activeTarget ||
        !activeGen ||
        activeActorId === undefined ||
        isRateLimitCooldownActive()
      ) {
        return;
      }

      const capturedEpoch = overrides?.epoch ?? contextEpochRef.current;
      const epochSignal = overrides?.signal ?? epochControllerRef.current.signal;
      if (!isCurrentEpoch(capturedEpoch, epochSignal)) {
        return;
      }

      if (refetchInFlightEpochRef.current === capturedEpoch) {
        refetchQueuedEpochRef.current = capturedEpoch;
        return;
      }

      refetchInFlightEpochRef.current = capturedEpoch;
      let currentGen = activeGen;
      try {
        do {
          refetchQueuedEpochRef.current = null;
          let initialViewed: ViewedVersion | null = null;
          let expired410 = false;
          // A transient viewed-state failure (5xx, network) must not hide a successor
          // generation: the review read below still runs, and the failure only surfaces
          // when the generation turns out unchanged.
          let viewedFailure: unknown = null;
          try {
            initialViewed = await client.getViewed(activeTarget, currentGen, epochSignal);
          } catch (error) {
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (
              isApiError(error) &&
              error.status === 410 &&
              error.code === 'review_expired'
            ) {
              expired410 = true;
            } else if (endsReadWithoutFallback(error)) {
              // Rate limits, auth failures and an unavailable ref go straight to
              // handleApiFailure without another request.
              throw error;
            } else {
              viewedFailure = error;
            }
          }
          if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;

          let nextReview: ReviewVersion;
          let nextViewed: ViewedVersion;
          if (expired410) {
            nextReview = await client.getReview(activeTarget, epochSignal);
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (!isSameReviewTarget(nextReview.review.target, activeTarget)) return;
            currentGen = nextReview.review.generation;
            nextViewed = await client.getViewed(activeTarget, currentGen, epochSignal);
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
          } else if (initialViewed?.review) {
            nextReview = initialViewed.review;
            if (!isSameReviewTarget(nextReview.review.target, activeTarget)) return;
            currentGen = nextReview.review.generation;
            nextViewed = initialViewed;
          } else {
            nextReview = await client.getReview(activeTarget, epochSignal);
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (!isSameReviewTarget(nextReview.review.target, activeTarget)) return;
            if (nextReview.review.generation !== currentGen) {
              currentGen = nextReview.review.generation;
              nextViewed = await client.getViewed(activeTarget, currentGen, epochSignal);
              if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            } else if (initialViewed) {
              nextViewed = initialViewed;
            } else {
              throw viewedFailure;
            }
          }
          if (nextViewed.viewed.github_user_id !== activeActorId) return;

          lastRefetchFailedRef.current = false;
          applyReviewState(nextReview, activeActorId);
          applyViewedState(nextViewed, activeTarget);
          clearRateLimitCooldownSince(capturedCooldownSeq);
        } while (
          refetchQueuedEpochRef.current === capturedEpoch &&
          isCurrentEpoch(capturedEpoch, epochSignal)
        );
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        lastRefetchFailedRef.current = true;
        handleApiFailure(error, 'read');
      } finally {
        if (refetchInFlightEpochRef.current === capturedEpoch) {
          refetchInFlightEpochRef.current = null;
        }
        if (refetchQueuedEpochRef.current === capturedEpoch) {
          refetchQueuedEpochRef.current = null;
        }
      }
    },
    [
      client,
      target,
      generation,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      applyViewedState,
    ],
  );

  // A refetch refetchShownReview couldn't run during a cooldown; runs when the cooldown ends.
  const pendingShownRefetchRef = useRef<{ target: ReviewTarget; actorId: number } | null>(null);
  /**
   * Refetch review state after a write when the review it targeted is still on screen.
   * Writes outlive read epochs, so this uses the current read epoch rather than the one
   * captured when the write started: after a Retry reload that captured epoch is stale.
   */
  const refetchShownReview = useCallback(
    (writeTarget: ReviewTarget, actorId: number | null) => {
      if (actorId !== null && isRateLimitCooldownActive()) {
        pendingShownRefetchRef.current = { target: writeTarget, actorId };
        return;
      }
      const shownTarget = reviewTargetRef.current;
      const shownGeneration = reviewGenRef.current;
      if (
        actorId === null ||
        shownTarget === null ||
        shownGeneration === null ||
        !isSameReviewTarget(shownTarget, writeTarget)
      ) {
        return;
      }
      void refetchReviewAndViewed({
        epoch: contextEpochRef.current,
        signal: epochControllerRef.current.signal,
        target: shownTarget,
        generation: shownGeneration,
        actorId,
      });
    },
    [refetchReviewAndViewed, isRateLimitCooldownActive],
  );

  useEffect(() => {
    const pending = pendingShownRefetchRef.current;
    if (!pending || isRateLimitCooldownActive()) return;
    pendingShownRefetchRef.current = null;
    // Only for the actor that wrote; the shown target and generation are checked inside.
    if (sessionRef.current?.actor.github_user_id !== pending.actorId) return;
    refetchShownReview(pending.target, pending.actorId);
  }, [cooldownReleaseNonce, isRateLimitCooldownActive, refetchShownReview]);

  // Authenticated SSE invalidation stream with reconnect & tab-resume authoritative reread
  const hasRateLimitCooldown = rateLimitCooldown !== null;
  useEffect(() => {
    if (
      !client ||
      !session ||
      !target ||
      !generation ||
      route.kind !== 'compare' ||
      logoutError ||
      accessDenied ||
      hasRateLimitCooldown
    ) {
      return;
    }

    const capturedEpoch = contextEpochRef.current;
    const epochSignal = epochControllerRef.current.signal;
    const capturedTarget = target;
    const capturedGen = generation;
    const capturedActorId = session.actor.github_user_id;

    let closed = false;
    let currentSource: EventSource | null = null;
    let reconnectTimer: number | null = null;
    let attempt = 0;

    const triggerRefetch = () => {
      if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
      void refetchReviewAndViewed({
        epoch: capturedEpoch,
        signal: epochSignal,
        target: capturedTarget,
        generation: capturedGen,
        actorId: capturedActorId,
      });
    };

    const connect = () => {
      if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
      setLiveState(attempt === 0 ? 'connecting' : 'reconnecting');
      const url = client.eventsUrl(capturedTarget, capturedGen);
      const source = new EventSource(url, { withCredentials: true });
      currentSource = source;

      source.onopen = () => {
        if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
        attempt = 0;
        setLiveState('live');
      };

      source.addEventListener('invalidate', (rawEvent: MessageEvent<string>) => {
        if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
        try {
          const payload = JSON.parse(rawEvent.data) as InvalidateEvent;
          if (payload.reason === 'initial' || payload.reason === 'reconcile') {
            const hasCompleteHint =
              typeof payload.generation === 'string' &&
              payload.generation.length > 0 &&
              typeof payload.review_revision === 'number' &&
              Number.isSafeInteger(payload.review_revision) &&
              payload.review_revision >= 0 &&
              typeof payload.viewed_revision === 'number' &&
              Number.isSafeInteger(payload.viewed_revision) &&
              payload.viewed_revision >= 0;
            const matchesApplied =
              hasCompleteHint &&
              !lastRefetchFailedRef.current &&
              refetchInFlightEpochRef.current !== capturedEpoch &&
              sessionRef.current?.actor.github_user_id === capturedActorId &&
              reviewTargetRef.current !== null &&
              viewedTargetRef.current !== null &&
              isSameReviewTarget(reviewTargetRef.current, capturedTarget) &&
              isSameReviewTarget(viewedTargetRef.current, capturedTarget) &&
              reviewGenRef.current === payload.generation &&
              viewedGenRef.current === payload.generation &&
              reviewRevisionRef.current === payload.review_revision &&
              viewedRevisionRef.current === payload.viewed_revision;
            if (matchesApplied) {
              return;
            }
          }
          triggerRefetch();
        } catch {
          triggerRefetch();
        }
      });

      source.onerror = () => {
        source.close();
        if (currentSource === source) {
          currentSource = null;
        }
        if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setLiveState('reconnecting');
        const delayMs = Math.min(10_000, 1000 * 2 ** Math.min(attempt, 3));
        attempt += 1;
        reconnectTimer = window.setTimeout(async () => {
          if (closed || !isCurrentEpoch(capturedEpoch, epochSignal) || isRateLimitCooldownActive()) {
            return;
          }
          try {
            // getSession has no side effects: a response discarded here (effect closed by a
            // throttle, stale epoch) leaves both the accepted actor and its CSRF token alone.
            const activeSession = await client.getSession(epochSignal);
            if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (!activeSession) {
              handleUnauthorized(
                'authentication_required',
                'Your GitHub session expired. Sign in again — unsaved editor text is preserved for this account.',
              );
              return;
            }
            if (activeSession.actor.github_user_id !== capturedActorId) {
              bumpContextEpoch();
              clearProtectedPayloads();
              clearRateLimitCooldown();
              clearAllDrafts();
              updateSession(activeSession);
              setAuthBanner({
                code: 'session_changed',
                message:
                  'Signed-in GitHub account changed; cleared previous session state and drafts.',
              });
              return;
            }
            if (activeSession.csrf_token !== sessionRef.current?.csrf_token) {
              sessionRef.current = activeSession;
            }
            await refetchReviewAndViewed({
              epoch: capturedEpoch,
              signal: epochSignal,
              target: capturedTarget,
              generation: capturedGen,
              actorId: capturedActorId,
            });
          } catch (error) {
            if (closed || !isCurrentEpoch(capturedEpoch, epochSignal)) return;
            handleApiFailure(error, 'read');
          }
          if (!closed && isCurrentEpoch(capturedEpoch, epochSignal) && !isRateLimitCooldownActive()) {
            connect();
          }
        }, delayMs);
      };
    };

    connect();

    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        triggerRefetch();
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);

    return () => {
      closed = true;
      if (reconnectTimer !== null) {
        window.clearTimeout(reconnectTimer);
      }
      currentSource?.close();
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, [
    client,
    session,
    target,
    generation,
    route.kind,
    logoutError,
    accessDenied,
    hasRateLimitCooldown,
    isCurrentEpoch,
    isRateLimitCooldownActive,
    clearRateLimitCooldown,
    refetchReviewAndViewed,
    handleUnauthorized,
    handleApiFailure,
    bumpContextEpoch,
    clearProtectedPayloads,
    clearAllDrafts,
    updateSession,
  ]);

  const handleLogout = useCallback(async () => {
    if (!client || logoutBusy) return;
    authCheckSeqRef.current += 1;
    setCsrfChecking(false);
    setSessionRefreshError(null);
    bumpContextEpoch();
    clearProtectedPayloads();
    clearRateLimitCooldown();
    clearAllDrafts();
    setAuthBanner(null);
    setLogoutError(null);
    setLogoutBusy(true);

    try {
      const outcome = await revokeSession(client, sessionRef.current);
      if (outcome.signedOut) {
        updateSession(null);
        setLogoutError(null);
        setAuthBanner(null);
      } else {
        // Keep the refreshed session so "Retry sign out" sends its token, not the rejected one.
        updateSession(outcome.session);
        setLogoutError(outcome.error);
        setAuthBanner({
          code: outcome.error.code,
          message: `Sign-out failed: ${outcome.error.message}. Protected review data has been cleared from view; retry sign-out to revoke your server session.`,
        });
      }
    } finally {
      setLogoutBusy(false);
    }
  }, [
    client,
    logoutBusy,
    bumpContextEpoch,
    clearProtectedPayloads,
    clearRateLimitCooldown,
    clearAllDrafts,
    updateSession,
  ]);

  const handleResumeSession = useCallback(async () => {
    if (!client || isRateLimitCooldownActive()) return;
    const seq = ++authCheckSeqRef.current;
    setSessionRefreshError(null);
    try {
      const fresh = await client.getSession();
      if (authCheckSeqRef.current !== seq) return;
      setCsrfChecking(false);
      clearRateLimitCooldown();
      if (fresh) {
        const priorActorId =
          preservedActorIdRef.current ?? sessionRef.current?.actor.github_user_id ?? null;
        if (priorActorId === null || priorActorId !== fresh.actor.github_user_id) {
          clearAllDrafts();
          if (priorActorId !== null) {
            setAuthBanner({
              code: 'session_changed',
              message:
                'Signed-in GitHub account changed; cleared previous session state and drafts.',
            });
          } else {
            setAuthBanner(null);
          }
        } else {
          preservedActorIdRef.current = null;
          setPreservedActorId(null);
          setAuthBanner(null);
        }
        setLogoutError(null);
        setAccessDenied(null);
        setSessionRefreshError(null);
        updateSession(fresh);
        setCompareRefreshNonce((n) => n + 1);
      } else {
        setAuthBanner({
          code: 'authentication_required',
          message: 'Still signed out. Complete GitHub sign-in first, then click Resume.',
        });
      }
    } catch (error) {
      if (authCheckSeqRef.current !== seq) return;
      setCsrfChecking(false);
      if (
        isApiError(error) &&
        ((error.status === 403 && error.code !== 'csrf_rejected') ||
          (error.status === 404 && error.code === 'ref_unavailable'))
      ) {
        handleForbidden(error.code, error.message);
        return;
      }
      if (isApiError(error) && error.status === 429) {
        applyRateLimitCooldown(error, 'session');
      }
      const formatted: FormErrorState = isApiError(error)
        ? { code: error.code, message: error.message }
        : {
            code: 'network_error',
            message:
              error instanceof Error ? error.message : 'Failed to verify GitHub session.',
          };
      setSessionRefreshError(formatted);
      setAuthBanner(null);
    }
  }, [
    client,
    clearAllDrafts,
    updateSession,
    handleForbidden,
    isRateLimitCooldownActive,
    clearRateLimitCooldown,
    applyRateLimitCooldown,
  ]);

  const drafts = useMemo(
    () => ({
      ...(reviewScopeKey ? scopedDrafts[reviewScopeKey] : undefined),
      ...(compareScopeKey ? scopedDrafts[compareScopeKey] : undefined),
    }),
    [reviewScopeKey, compareScopeKey, scopedDrafts],
  );

  const openFileComposers = useMemo(
    () => (compareScopeKey ? (scopedOpenFileComposers[compareScopeKey] ?? {}) : {}),
    [compareScopeKey, scopedOpenFileComposers],
  );

  const activeLineComposer = useMemo(
    () => (compareScopeKey ? (scopedLineComposers[compareScopeKey] ?? null) : null),
    [compareScopeKey, scopedLineComposers],
  );

  const createErrors = useMemo(
    () => (compareScopeKey ? (scopedCreateErrors[compareScopeKey] ?? {}) : {}),
    [compareScopeKey, scopedCreateErrors],
  );

  const openEdits = useMemo(
    () => (reviewScopeKey ? (scopedOpenEdits[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedOpenEdits],
  );

  const editBaselines = useMemo(
    () => (reviewScopeKey ? (scopedEditBaselines[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedEditBaselines],
  );

  const editErrors = useMemo(
    () => (reviewScopeKey ? (scopedEditErrors[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedEditErrors],
  );

  const deleteErrors = useMemo(
    () => (reviewScopeKey ? (scopedDeleteErrors[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedDeleteErrors],
  );

  const openReplies = useMemo(
    () => (reviewScopeKey ? (scopedOpenReplies[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedOpenReplies],
  );

  const replyErrors = useMemo(
    () => (reviewScopeKey ? (scopedReplyErrors[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedReplyErrors],
  );

  const completeErrors = useMemo(
    () => (reviewScopeKey ? (scopedCompleteErrors[reviewScopeKey] ?? {}) : {}),
    [reviewScopeKey, scopedCompleteErrors],
  );

  const handleChangeDraft = useCallback(
    (key: string, value: string) => {
      const targetScope =
        key.startsWith('edit:') || key.startsWith('reply:')
          ? reviewScopeKey
          : compareScopeKey;
      if (!targetScope) return;
      updateScopedDrafts((prev) => ({
        ...prev,
        [targetScope]: {
          ...prev[targetScope],
          [key]: value,
        },
      }));
    },
    [reviewScopeKey, compareScopeKey, updateScopedDrafts],
  );

  const handleCreateComment = useCallback(
    async (file: FileEntry, lines: LineSelection | null, draftKey: string) => {
      const activeSession = sessionRef.current;
      if (
        !client ||
        !activeSession ||
        !comparison ||
        !target ||
        !generation ||
        !compareScopeKey ||
        isRateLimitCooldownActive()
      ) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedWriteEpoch = writeEpochRef.current;
      const writeSignal = writeControllerRef.current.signal;
      const capturedTarget = target;
      const capturedScope = compareScopeKey;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const body = scopedDraftsRef.current[capturedScope]?.[draftKey] ?? '';
      if (!body.trim()) return;
      const idempotencyKey = draftIdempotencyKey(capturedScope, draftKey, body);
      const capturedDraftsGeneration = draftsGenerationRef.current;
      const writeIsCurrent = () => isCurrentWriteEpoch(capturedWriteEpoch, writeSignal);
      // A read 429 or reload may have replaced the review view while this write was in flight.
      const reviewIsCurrent = () =>
        isCurrentEpoch(capturedEpoch, epochSignal) ||
        (reviewTargetRef.current !== null &&
          isSameReviewTarget(reviewTargetRef.current, capturedTarget) &&
          reviewGenRef.current === generation);

      const busyToken = {};
      writeBusyTokenRef.current[`create:${draftKey}`] = busyToken;
      setCreateBusyKeys((prev) => ({ ...prev, [draftKey]: true }));
      setScopedCreateErrors((prev) => {
        const scopeBucket = prev[capturedScope];
        if (!scopeBucket?.[draftKey]) return prev;
        const nextBucket = { ...scopeBucket };
        delete nextBucket[draftKey];
        return { ...prev, [capturedScope]: nextBucket };
      });
      try {
        const beforeIds = new Set(reviewCommentsRef.current.map((c) => c.id));
        const nextReview = await client.createComment(
          capturedTarget,
          {
            generation,
            body,
            snapshot: comparison.snapshot,
            file,
            lines,
          },
          { csrfToken: activeSession.csrf_token, signal: writeSignal },
          idempotencyKey,
        );
        if (!writeIsCurrent()) {
          // Committed, but nothing below runs: keep the key in case the draft is retyped.
          rememberUnsettledKey(capturedScope, draftKey, idempotencyKey, body, capturedDraftsGeneration);
          return;
        }
        if (!isSameReviewTarget(nextReview.review.target, capturedTarget)) return;
        // The server holds this draft now; any further text is a new comment with a new key.
        dropIdempotencyKey(capturedScope, draftKey, idempotencyKey);

        const matchesDraft = (c: ReviewComment) =>
          isOwnComment(c, activeSession.actor) &&
          c.body === body &&
          c.anchor.file?.old_path === file.old_path &&
          c.anchor.file?.new_path === file.new_path &&
          (lines === null
            ? c.anchor.quote === null
            : c.anchor.quote?.side === lines.side &&
              c.anchor.quote?.start === lines.start &&
              c.anchor.quote?.end === lines.end);
        // Prefer a comment new to this client. A replayed key answers with a comment a refetch
        // may already have shown, so fall back to any matching one, never to an unrelated
        // comment that merely appeared since.
        const created =
          nextReview.review.comments.findLast((c) => !beforeIds.has(c.id) && matchesDraft(c)) ??
          nextReview.review.comments.findLast(matchesDraft);
        if (reviewIsCurrent()) {
          applyReviewState(nextReview, activeSession.actor.github_user_id);
          setSelectedSubmitIds((prev) => {
            const next = new Set(prev);
            if (created) {
              next.add(created.id);
            }
            return next;
          });
        }
        const latestDraft = scopedDraftsRef.current[capturedScope]?.[draftKey];
        const hasNewerDraft = latestDraft !== undefined && latestDraft !== body;
        if (!hasNewerDraft) {
          updateScopedDrafts((prev) => {
            const scopeBucket = prev[capturedScope];
            if (!scopeBucket || !(draftKey in scopeBucket)) return prev;
            const nextBucket = { ...scopeBucket };
            delete nextBucket[draftKey];
            return { ...prev, [capturedScope]: nextBucket };
          });
          if (lines === null) {
            const fk = fileKey(file);
            setScopedOpenFileComposers((prev) => ({
              ...prev,
              [capturedScope]: {
                ...prev[capturedScope],
                [fk]: false,
              },
            }));
          } else {
            const fk = fileKey(file);
            setScopedLineComposers((prev) => {
              const current = prev[capturedScope];
              if (
                !current ||
                current.fileKey !== fk ||
                current.side !== lines.side ||
                current.start !== lines.start ||
                current.end !== lines.end
              ) {
                return prev;
              }
              return { ...prev, [capturedScope]: null };
            });
          }
        }
        if (reviewIsCurrent()) {
          setActiveSubmitConflict(null);
        }
        // Never clear a cooldown that started while this write was in flight.
        clearRateLimitCooldownSince(capturedCooldownSeq);
      } catch (error) {
        if (writeMayHaveCommitted(error)) {
          rememberUnsettledKey(capturedScope, draftKey, idempotencyKey, body, capturedDraftsGeneration);
        }
        if (!writeIsCurrent()) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!writeIsCurrent()) return;
        if (isApiError(error) && error.code === 'idempotency_key_reused') {
          // The earlier text was saved; posting this edited text again is a new comment.
          dropIdempotencyKey(capturedScope, draftKey, null);
          // Show the saved comment so the user can see it before posting again.
          refetchShownReview(capturedTarget, sessionRef.current?.actor.github_user_id ?? null);
        }
        setScopedCreateErrors((prev) => ({
          ...prev,
          [capturedScope]: {
            ...prev[capturedScope],
            [draftKey]: formatted,
          },
        }));
        if (
          isApiError(error) &&
          (error.status === 409 || error.status === 410) &&
          reviewIsCurrent()
        ) {
          setCompareError(formatted);
        }
      } finally {
        // Cleared even after a context change, which aborts this request.
        if (writeBusyTokenRef.current[`create:${draftKey}`] === busyToken) {
          delete writeBusyTokenRef.current[`create:${draftKey}`];
          setCreateBusyKeys((prev) => ({ ...prev, [draftKey]: false }));
        }
      }
    },
    [
      client,
      comparison,
      target,
      generation,
      compareScopeKey,
      updateScopedDrafts,
      draftIdempotencyKey,
      dropIdempotencyKey,
      rememberUnsettledKey,
      isCurrentWriteEpoch,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      setActiveSubmitConflict,
      refetchShownReview,
    ],
  );

  const handleOpenEdit = useCallback(
    (comment: ReviewComment) => {
      if (!reviewScopeKey) return;
      const scope = reviewScopeKey;
      const key = `edit:${comment.id}`;
      updateScopedDrafts((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [key]: prev[scope]?.[key] ?? comment.body,
        },
      }));
      updateScopedEditBaselines((prev) => {
        if (prev[scope]?.[comment.id]) {
          return prev;
        }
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
        [scope]: {
          ...prev[scope],
          [comment.id]: true,
        },
      }));
      setScopedEditErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[comment.id]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[comment.id];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [reviewScopeKey, updateScopedDrafts, updateScopedEditBaselines],
  );

  const handleSaveEdit = useCallback(
    async (comment: ReviewComment) => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      if (
        !client ||
        !activeSession ||
        !target ||
        !generation ||
        !reviewScopeKey ||
        isRateLimitCooldownActive()
      ) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedTarget = target;
      const capturedActorId = activeSession.actor.github_user_id;
      const capturedScope = reviewScopeKey;
      const key = `edit:${comment.id}`;
      const body = scopedDraftsRef.current[capturedScope]?.[key] ?? comment.body;
      const expectedContentVersion =
        scopedEditBaselinesRef.current[capturedScope]?.[comment.id]?.contentVersion ??
        comment.content_version;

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
          capturedTarget,
          comment.id,
          {
            generation,
            content_version: expectedContentVersion,
            body,
          },
          { csrfToken: activeSession.csrf_token, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, capturedTarget)) return;

        applyReviewState(nextReview, capturedActorId);
        const savedComment = nextReview.review.comments.find((c) => c.id === comment.id);
        const latestDraft = scopedDraftsRef.current[capturedScope]?.[key];
        const hasNewerDraft = latestDraft !== undefined && latestDraft !== body;
        if (hasNewerDraft) {
          const nextBaseline: EditBaseline = savedComment
            ? {
                contentVersion: savedComment.content_version,
                body: savedComment.body,
              }
            : {
                contentVersion: expectedContentVersion + 1,
                body,
              };
          updateScopedEditBaselines((prev) => ({
            ...prev,
            [capturedScope]: {
              ...prev[capturedScope],
              [comment.id]: nextBaseline,
            },
          }));
        } else {
          setScopedOpenEdits((prev) => ({
            ...prev,
            [capturedScope]: {
              ...prev[capturedScope],
              [comment.id]: false,
            },
          }));
          updateScopedDrafts((prev) => {
            const bucket = prev[capturedScope];
            if (!bucket || !(key in bucket)) return prev;
            const nextBucket = { ...bucket };
            delete nextBucket[key];
            return { ...prev, [capturedScope]: nextBucket };
          });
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
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setScopedEditErrors((prev) => ({
          ...prev,
          [capturedScope]: {
            ...prev[capturedScope],
            [comment.id]: formatted,
          },
        }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed({
            epoch: capturedEpoch,
            signal: epochSignal,
            target: capturedTarget,
            generation,
            actorId: capturedActorId,
          });
        }
      } finally {
        if (isCurrentEpoch(capturedEpoch, epochSignal)) {
          setEditBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      client,
      target,
      generation,
      reviewScopeKey,
      updateScopedDrafts,
      updateScopedEditBaselines,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      setActiveSubmitConflict,
      refetchReviewAndViewed,
    ],
  );

  const handleReconcileEdit = useCallback(
    (comment: ReviewComment, mode: EditReconcileMode) => {
      if (!reviewScopeKey) return;
      const scope = reviewScopeKey;
      const key = `edit:${comment.id}`;
      updateScopedEditBaselines((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [comment.id]: {
            contentVersion: comment.content_version,
            body: comment.body,
          },
        },
      }));
      if (mode === 'use-latest') {
        updateScopedDrafts((prev) => ({
          ...prev,
          [scope]: {
            ...prev[scope],
            [key]: comment.body,
          },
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
    [reviewScopeKey, updateScopedDrafts, updateScopedEditBaselines],
  );

  const handleCancelEdit = useCallback(
    (commentId: string) => {
      if (!reviewScopeKey) return;
      const scope = reviewScopeKey;
      setScopedOpenEdits((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [commentId]: false,
        },
      }));
      setScopedEditErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[commentId]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
      updateScopedDrafts((prev) => {
        const bucket = prev[scope];
        const key = `edit:${commentId}`;
        if (!bucket || !(key in bucket)) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[key];
        return { ...prev, [scope]: nextBucket };
      });
      updateScopedEditBaselines((prev) => {
        const bucket = prev[scope];
        if (!bucket || !(commentId in bucket)) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [reviewScopeKey, updateScopedDrafts, updateScopedEditBaselines],
  );

  const handleDeleteComment = useCallback(
    async (comment: ReviewComment, expectedContentVersion?: number) => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      if (
        !client ||
        !activeSession ||
        !target ||
        !generation ||
        !reviewScopeKey ||
        isRateLimitCooldownActive()
      ) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedTarget = target;
      const capturedActorId = activeSession.actor.github_user_id;
      const capturedScope = reviewScopeKey;
      const contentVersion = expectedContentVersion ?? comment.content_version;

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
          capturedTarget,
          comment.id,
          {
            generation,
            content_version: contentVersion,
          },
          { csrfToken: activeSession.csrf_token, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, capturedTarget)) return;

        applyReviewState(nextReview, capturedActorId);
        setActiveSubmitConflict(null);
        clearRateLimitCooldownSince(capturedCooldownSeq);
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setScopedDeleteErrors((prev) => ({
          ...prev,
          [capturedScope]: {
            ...prev[capturedScope],
            [comment.id]: formatted,
          },
        }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed({
            epoch: capturedEpoch,
            signal: epochSignal,
            target: capturedTarget,
            generation,
            actorId: capturedActorId,
          });
        }
      } finally {
        if (isCurrentEpoch(capturedEpoch, epochSignal)) {
          setDeleteBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      client,
      target,
      generation,
      reviewScopeKey,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      setActiveSubmitConflict,
      refetchReviewAndViewed,
    ],
  );

  const handleOpenReply = useCallback(
    (commentId: string) => {
      if (!reviewScopeKey) return;
      const scope = reviewScopeKey;
      setScopedOpenReplies((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [commentId]: true,
        },
      }));
      setScopedReplyErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[commentId]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [reviewScopeKey],
  );

  const handleSubmitReply = useCallback(
    async (comment: ReviewComment) => {
      const activeSession = sessionRef.current;
      if (
        !client ||
        !activeSession ||
        !target ||
        !generation ||
        !reviewScopeKey ||
        isRateLimitCooldownActive()
      ) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedWriteEpoch = writeEpochRef.current;
      const writeSignal = writeControllerRef.current.signal;
      const capturedTarget = target;
      const capturedActorId = activeSession.actor.github_user_id;
      const capturedScope = reviewScopeKey;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      const key = `reply:${comment.id}`;
      const body = scopedDraftsRef.current[capturedScope]?.[key] ?? '';
      if (!body.trim()) return;
      const idempotencyKey = draftIdempotencyKey(capturedScope, key, body);
      const capturedDraftsGeneration = draftsGenerationRef.current;
      const writeIsCurrent = () => isCurrentWriteEpoch(capturedWriteEpoch, writeSignal);
      const reviewIsCurrent = () =>
        isCurrentEpoch(capturedEpoch, epochSignal) ||
        (reviewTargetRef.current !== null &&
          isSameReviewTarget(reviewTargetRef.current, capturedTarget) &&
          reviewGenRef.current === generation);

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
          capturedTarget,
          comment.id,
          {
            generation,
            version: comment.version,
            body,
          },
          { csrfToken: activeSession.csrf_token, signal: writeSignal },
          idempotencyKey,
        );
        if (!writeIsCurrent()) {
          rememberUnsettledKey(capturedScope, key, idempotencyKey, body, capturedDraftsGeneration);
          return;
        }
        if (!isSameReviewTarget(nextReview.review.target, capturedTarget)) return;
        dropIdempotencyKey(capturedScope, key, idempotencyKey);

        if (reviewIsCurrent()) {
          applyReviewState(nextReview, capturedActorId);
        }
        const latestDraft = scopedDraftsRef.current[capturedScope]?.[key];
        const hasNewerDraft = latestDraft !== undefined && latestDraft !== body;
        if (!hasNewerDraft) {
          setScopedOpenReplies((prev) => ({
            ...prev,
            [capturedScope]: {
              ...prev[capturedScope],
              [comment.id]: false,
            },
          }));
          updateScopedDrafts((prev) => {
            const bucket = prev[capturedScope];
            if (!bucket || !(key in bucket)) return prev;
            const nextBucket = { ...bucket };
            delete nextBucket[key];
            return { ...prev, [capturedScope]: nextBucket };
          });
        }
        clearRateLimitCooldownSince(capturedCooldownSeq);
      } catch (error) {
        if (writeMayHaveCommitted(error)) {
          rememberUnsettledKey(capturedScope, key, idempotencyKey, body, capturedDraftsGeneration);
        }
        if (!writeIsCurrent()) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!writeIsCurrent()) return;
        if (isApiError(error) && error.code === 'idempotency_key_reused') {
          dropIdempotencyKey(capturedScope, key, null);
          refetchShownReview(capturedTarget, capturedActorId);
        }
        setScopedReplyErrors((prev) => ({
          ...prev,
          [capturedScope]: {
            ...prev[capturedScope],
            [comment.id]: formatted,
          },
        }));
        if (isApiError(error) && error.status === 409) {
          refetchShownReview(capturedTarget, capturedActorId);
        }
      } finally {
        if (writeBusyTokenRef.current[key] === busyToken) {
          delete writeBusyTokenRef.current[key];
          setReplyBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      client,
      target,
      generation,
      reviewScopeKey,
      updateScopedDrafts,
      draftIdempotencyKey,
      dropIdempotencyKey,
      rememberUnsettledKey,
      isCurrentWriteEpoch,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      refetchShownReview,
    ],
  );

  const handleCancelReply = useCallback(
    (commentId: string) => {
      if (!reviewScopeKey) return;
      const scope = reviewScopeKey;
      setScopedOpenReplies((prev) => ({
        ...prev,
        [scope]: {
          ...prev[scope],
          [commentId]: false,
        },
      }));
      setScopedReplyErrors((prev) => {
        const bucket = prev[scope];
        if (!bucket?.[commentId]) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[commentId];
        return { ...prev, [scope]: nextBucket };
      });
      updateScopedDrafts((prev) => {
        const bucket = prev[scope];
        const key = `reply:${commentId}`;
        if (!bucket || !(key in bucket)) return prev;
        const nextBucket = { ...bucket };
        delete nextBucket[key];
        return { ...prev, [scope]: nextBucket };
      });
    },
    [reviewScopeKey, updateScopedDrafts],
  );

  const handleToggleComplete = useCallback(
    async (comment: ReviewComment) => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      if (
        !client ||
        !activeSession ||
        !target ||
        !generation ||
        !reviewScopeKey ||
        isRateLimitCooldownActive()
      ) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedTarget = target;
      const capturedActorId = activeSession.actor.github_user_id;
      const capturedScope = reviewScopeKey;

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
          capturedTarget,
          comment.id,
          {
            generation,
            version: comment.version,
            completed: !comment.completed,
          },
          { csrfToken: activeSession.csrf_token, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, capturedTarget)) return;

        applyReviewState(nextReview, capturedActorId);
        clearRateLimitCooldownSince(capturedCooldownSeq);
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        setScopedCompleteErrors((prev) => ({
          ...prev,
          [capturedScope]: {
            ...prev[capturedScope],
            [comment.id]: formatted,
          },
        }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed({
            epoch: capturedEpoch,
            signal: epochSignal,
            target: capturedTarget,
            generation,
            actorId: capturedActorId,
          });
        }
      } finally {
        if (isCurrentEpoch(capturedEpoch, epochSignal)) {
          setCompleteBusyIds((prev) => ({ ...prev, [comment.id]: false }));
        }
      }
    },
    [
      client,
      target,
      generation,
      reviewScopeKey,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      refetchReviewAndViewed,
    ],
  );

  const handleSubmitReview = useCallback(
    async (confirmConflict?: SubmitConflictConfirm) => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      if (!client || !activeSession || !target || !reviewVersion || isRateLimitCooldownActive()) {
        return;
      }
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
      const capturedTarget = target;
      const capturedActorId = activeSession.actor.github_user_id;
      const expectedGeneration = confirmConflict?.generation ?? reviewVersion.review.generation;
      const expectedRevision = confirmConflict?.revision ?? reviewVersion.revision;
      const selected = normalizeSelection(
        reviewVersion.review.comments,
        activeSession.actor,
        selectedSubmitIds,
      );

      setSubmitBusy(true);
      setSubmitError(null);
      try {
        const nextReview = await client.submitReview(
          capturedTarget,
          {
            generation: expectedGeneration,
            expected_revision: expectedRevision,
            selected,
          },
          { csrfToken: activeSession.csrf_token, signal: epochSignal },
        );
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (!isSameReviewTarget(nextReview.review.target, capturedTarget)) return;

        setActiveSubmitConflict(null);
        setSubmitError(null);
        applyReviewState(nextReview, capturedActorId);
        clearRateLimitCooldownSince(capturedCooldownSeq);
      } catch (error) {
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        const formatted = handleApiFailure(error, 'mutation');
        if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
        if (isApiError(error) && error.status === 409) {
          // Never auto-replace stale Submit selection: refetch fresh revision & require reconfirm
          try {
            const fresh = await client.getReview(capturedTarget, epochSignal);
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (!isSameReviewTarget(fresh.review.target, capturedTarget)) return;
            setActiveSubmitConflict(null);
            const applied = applyReviewState(fresh, capturedActorId, { syncSelection: false });
            const resolvedGen = applied ? fresh.review.generation : reviewGenRef.current;
            const resolvedRev = applied ? fresh.revision : reviewRevisionRef.current;
            if (
              resolvedGen === expectedGeneration &&
              resolvedRev !== null &&
              resolvedRev !== expectedRevision
            ) {
              setActiveSubmitConflict({
                generation: resolvedGen,
                staleRevision: expectedRevision,
                refreshedRevision: resolvedRev,
                message: formatted.message,
              });
              setSubmitError(null);
            } else {
              setActiveSubmitConflict(null);
              setSubmitError(formatted);
            }
          } catch (innerError) {
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            const innerFormatted = handleApiFailure(innerError, 'read');
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            setActiveSubmitConflict(null);
            setSubmitError(innerFormatted);
          }
        } else {
          setSubmitError(formatted);
        }
      } finally {
        if (isCurrentEpoch(capturedEpoch, epochSignal)) {
          setSubmitBusy(false);
        }
      }
    },
    [
      client,
      target,
      reviewVersion,
      selectedSubmitIds,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      handleApiFailure,
      applyReviewState,
      setActiveSubmitConflict,
    ],
  );

  const updateViewedState = useCallback(
    async (file: FileEntry, viewed: boolean, collapsed: boolean) => {
      const activeSession = sessionRef.current;
      const capturedCooldownSeq = rateLimitSeqRef.current;
      if (
        !client ||
        !activeSession ||
        !comparison ||
        !target ||
        !generation ||
        isRateLimitCooldownActive()
      ) {
        return;
      }
      const capturedEpoch = contextEpochRef.current;
      const epochSignal = epochControllerRef.current.signal;
      const capturedTarget = target;
      const capturedGen = generation;
      const capturedActorId = activeSession.actor.github_user_id;
      const capturedSnapshot = comparison.snapshot;
      const key = fileKey(file);
      const opSeq = (viewedOpSeqRef.current[key] ?? 0) + 1;
      viewedOpSeqRef.current[key] = opSeq;

      setViewedBusyKeys((prev) => ({ ...prev, [key]: true }));
      setPendingViewed((prev) => ({ ...prev, [key]: { viewed, collapsed } }));
      setViewedBannerError(null);

      const run = viewedQueueRef.current
        .catch(() => {})
        .then(async () => {
          if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
          if (reviewGenRef.current !== capturedGen) return;
          try {
            const expectedRevision =
              viewedGenRef.current === capturedGen ? (viewedRevisionRef.current ?? 0) : 0;
            const payload = buildViewedFilePayload(
              capturedSnapshot,
              file,
              viewed,
              collapsed,
            );
            const nextViewed = await client.putViewed(
              capturedTarget,
              {
                generation: capturedGen,
                expected_revision: expectedRevision,
                file: payload,
              },
              { csrfToken: activeSession.csrf_token, signal: epochSignal },
            );
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (nextViewed.viewed.github_user_id !== capturedActorId) return;

            applyViewedState(nextViewed, capturedTarget);
            clearRateLimitCooldownSince(capturedCooldownSeq);
            if (!collapsed && !loadedFileKeysRef.current.has(key)) {
              fileSchedulerRef.current?.enqueuePriority(capturedSnapshot, file);
            }
          } catch (error) {
            if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
            if (isApiError(error) && error.status === 409) {
              try {
                const freshViewed = await client.getViewed(
                  capturedTarget,
                  capturedGen,
                  epochSignal,
                );
                if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
                if (freshViewed.viewed.github_user_id !== capturedActorId) return;
                applyViewedState(freshViewed, capturedTarget);
                setViewedBannerError({
                  code: 'review_conflict',
                  message:
                    'Viewed state was updated from another device; refreshed latest viewed state.',
                });
              } catch (innerError) {
                if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
                const formatted = handleApiFailure(innerError, 'read');
                if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
                setViewedBannerError(formatted);
              }
            } else {
              const formatted = handleApiFailure(error, 'mutation');
              if (!isCurrentEpoch(capturedEpoch, epochSignal)) return;
              setViewedBannerError(formatted);
            }
          } finally {
            if (
              isCurrentEpoch(capturedEpoch, epochSignal) &&
              viewedOpSeqRef.current[key] === opSeq
            ) {
              setPendingViewed((prev) => {
                const next = { ...prev };
                delete next[key];
                return next;
              });
              setViewedBusyKeys((prev) => ({ ...prev, [key]: false }));
            }
          }
        });
      viewedQueueRef.current = run;
      await run;
    },
    [
      client,
      comparison,
      target,
      generation,
      isCurrentEpoch,
      isRateLimitCooldownActive,
      clearRateLimitCooldownSince,
      applyViewedState,
      handleApiFailure,
    ],
  );

  const commentCountsByFile = useMemo(() => {
    const counts = new Map<string, number>();
    if (!comparison || !reviewVersion) {
      return counts;
    }
    for (const comment of reviewVersion.review.comments) {
      const { matchingFile } = classifyComment(
        comment,
        comparison.snapshot,
        comparison.files,
      );
      if (matchingFile) {
        const key = fileKey(matchingFile);
        counts.set(key, (counts.get(key) ?? 0) + 1);
      }
    }
    return counts;
  }, [comparison, reviewVersion]);

  // Local mode has no sign-in: when the server can't report its token owner, show why instead
  // of a sign-in prompt with nothing to click.
  const localSessionError: FormErrorState | null =
    config && !config.auth_required && authChecked && !session
      ? (sessionRefreshError ??
        authBanner ?? {
          code: 'session_unavailable',
          message: 'The local review server did not report a GitHub identity.',
        })
      : null;

  const loginHref = useMemo(() => {
    if (!client || !config || !config.auth_required) return null;
    const returnTo = normalizeReturnTo(
      locationUrl.pathname,
      locationUrl.search,
      config.public_base,
    );
    return client.loginUrl(returnTo);
  }, [client, config, locationUrl]);

  const hasUnsavedDrafts = useMemo(() => {
    return Object.values(scopedDrafts).some((bucket) =>
      Object.values(bucket).some((text) => text.trim().length > 0),
    );
  }, [scopedDrafts]);

  if (configError) {
    return (
      <div className="rv-shell">
        <main className="rv-center-stage">
          <section className="rv-card rv-error-card" role="alert">
            <h1>Configuration Error</h1>
            <p>{configError}</p>
          </section>
        </main>
      </div>
    );
  }

  if (!config || !authChecked) {
    return (
      <div className="rv-shell">
        <main className="rv-center-stage">
          <div className="rv-loading-panel" role="status">
            Loading Harnx Review...
          </div>
        </main>
      </div>
    );
  }

  const visibleComparison =
    session && !logoutError && !accessDenied ? comparison : null;
  const visibleTarget = session && !logoutError && !accessDenied ? target : null;
  const visibleReviewVersion =
    session && !logoutError && !accessDenied ? reviewVersion : null;
  const visibleViewedVersion =
    session && !logoutError && !accessDenied ? viewedVersion : null;

  const rateLimitActive = rateLimitCooldown !== null && !rateLimitCooldown.elapsed;
  const showRateLimitReadCard = Boolean(
    session &&
      !logoutError &&
      !accessDenied &&
      route.kind === 'compare' &&
      !visibleComparison &&
      !visibleReviewVersion &&
      rateLimitCooldown?.mode === 'read',
  );
  const suppressPlanReadCooldownBanner = Boolean(
    session &&
      !logoutError &&
      !accessDenied &&
      route.kind === 'plan' &&
      !planHasView &&
      rateLimitCooldown?.mode === 'read',
  );
  const activePlanRoute =
    session && !logoutError && !accessDenied && route.kind === 'plan' ? route.planUrl : null;

  const effectiveLiveState: LiveConnectionState =
    !client ||
    !session ||
    !visibleTarget ||
    !generation ||
    logoutError ||
    accessDenied ||
    hasRateLimitCooldown
      ? 'offline'
      : liveState;

  return (
    <div className="rv-shell">
      <HeaderBar
        actor={session?.actor ?? null}
        comparison={visibleComparison}
        target={visibleTarget}
        diffStyle={diffStyle}
        onDiffStyleChange={setDiffStyle}
        wrapLines={wrapLines}
        onWrapLinesChange={setWrapLines}
        liveState={effectiveLiveState}
        sidebarOpen={sidebarOpen}
        onToggleSidebar={() => setSidebarOpen((prev) => !prev)}
        onNavigateHome={() => navigateTo(config.public_base)}
        onLogout={config.auth_required ? () => void handleLogout() : undefined}
        logoutBusy={logoutBusy}
        loginHref={loginHref}
        openLoginInNewTab={hasUnsavedDrafts}
        onCopyPermalink={
          visibleComparison
            ? () => {
                void navigator.clipboard?.writeText(visibleComparison.url);
              }
            : null
        }
        planUrl={activePlanRoute}
        planTitle={planTitle}
        planHasSidebar={planHasView}
        planItemsButtonRef={planItemsButtonRef}
        onRefreshPlan={
          activePlanRoute
            ? () => {
                setPlanRefreshNonce((n) => n + 1);
              }
            : null
        }
        planRefreshBusy={planLoading}
        planRefreshDisabled={rateLimitActive}
      />

      {authBanner && !localSessionError && (
        <div
          className={`rv-banner ${authBanner.code === 'csrf_refreshed' ? 'rv-banner-warn' : 'rv-banner-error'}`}
          role={authBanner.code === 'csrf_refreshed' ? 'status' : 'alert'}
        >
          <div className="rv-banner-body">
            <strong>{authBanner.code}:</strong> {authBanner.message}
          </div>
          <div className="rv-banner-actions">
            {logoutError && (
              <button
                type="button"
                className="rv-btn rv-btn-primary rv-btn-sm"
                disabled={logoutBusy}
                onClick={() => void handleLogout()}
              >
                {logoutBusy ? 'Signing out…' : 'Retry sign out'}
              </button>
            )}
            {!session && loginHref && (
              <>
                <a
                  className="rv-btn rv-btn-primary rv-btn-sm"
                  href={loginHref}
                  target={hasUnsavedDrafts ? '_blank' : undefined}
                  rel={hasUnsavedDrafts ? 'noopener noreferrer' : undefined}
                >
                  Sign in with GitHub
                </a>
                {(hasUnsavedDrafts || authBanner.code === 'authentication_required') && (
                  <button
                    type="button"
                    className="rv-btn rv-btn-secondary rv-btn-sm"
                    disabled={rateLimitActive}
                    onClick={() => void handleResumeSession()}
                  >
                    Resume session
                  </button>
                )}
              </>
            )}
            <button
              type="button"
              className="rv-btn rv-btn-ghost rv-btn-sm"
              onClick={() => setAuthBanner(null)}
            >
              Dismiss
            </button>
          </div>
        </div>
      )}

      {rateLimitCooldown &&
        !showRateLimitReadCard &&
        !suppressPlanReadCooldownBanner &&
        !logoutError &&
        !accessDenied && (
        <div className="rv-banner rv-banner-warn" role={rateLimitActive ? 'alert' : 'status'}>
          <div className="rv-banner-body">
            <strong>{rateLimitCooldown.code}:</strong> {rateLimitCooldown.message}{' '}
            {rateLimitActive
              ? `(wait ${formatCooldownDuration(rateLimitCooldown.retryAfterSeconds)} before explicitly retrying; unsaved edits are preserved)`
              : '(cooldown elapsed — you may explicitly retry now)'}
          </div>
          {!rateLimitActive && (
            <div className="rv-banner-actions">
              <button
                type="button"
                className="rv-btn rv-btn-ghost rv-btn-sm"
                onClick={clearRateLimitCooldown}
              >
                Dismiss
              </button>
            </div>
          )}
        </div>
      )}

      {viewedBannerError && session && !logoutError && !accessDenied && (
        <div className="rv-banner rv-banner-warn" role="alert">
          <div className="rv-banner-body">{viewedBannerError.message}</div>
          <button
            type="button"
            className="rv-btn rv-btn-ghost rv-btn-sm"
            onClick={() => setViewedBannerError(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {logoutError ? (
        <main className="rv-center-stage">
          <section className="rv-card rv-error-card" role="alert">
            <h1>Sign-out incomplete</h1>
            <p>
              Server session revocation failed ({logoutError.code}: {logoutError.message}).
              Protected review data has been cleared from this view; retry sign-out to revoke
              your server session.
            </p>
            <div className="rv-form-actions">
              <button
                type="button"
                className="rv-btn rv-btn-primary"
                disabled={logoutBusy}
                onClick={() => void handleLogout()}
              >
                {logoutBusy ? 'Signing out…' : 'Retry sign out'}
              </button>
            </div>
          </section>
        </main>
      ) : accessDenied ? (
        <main className="rv-center-stage">
          <section className="rv-card rv-error-card" role="alert">
            <h1>Access denied</h1>
            <p>
              <strong>{accessDenied.code}:</strong> {accessDenied.message}
            </p>
            <div className="rv-form-actions">
              {(route.kind === 'compare' || route.kind === 'plan') && (
                <button
                  type="button"
                  className="rv-btn rv-btn-primary"
                  disabled={rateLimitActive}
                  onClick={() => {
                    setAccessDenied(null);
                    setAuthBanner(null);
                    if (!sessionRef.current) {
                      void handleResumeSession();
                    } else if (route.kind === 'compare') {
                      void loadComparison(route.params);
                    } else {
                      setPlanRefreshNonce((n) => n + 1);
                    }
                  }}
                >
                  Retry
                </button>
              )}
              <button
                type="button"
                className="rv-btn rv-btn-secondary"
                onClick={() => navigateTo(config.public_base)}
              >
                Back to review home
              </button>
            </div>
          </section>
        </main>
      ) : !session ? (
        csrfChecking ? (
          <main className="rv-center-stage">
            <section className="rv-card rv-auth-card" role="status" aria-live="polite">
              <h1 className="rv-card-title">Verifying GitHub session…</h1>
              <p className="rv-card-subtitle">
                Your session security token changed in another tab. Verifying your signed-in
                account before restoring the review workspace.
              </p>
            </section>
          </main>
        ) : localSessionError ? (
          <main className="rv-center-stage">
            <section className="rv-card rv-error-card" role="alert">
              <h1>GitHub token check failed</h1>
              <p>
                <strong>{localSessionError.code}:</strong> {localSessionError.message}
              </p>
              <p>
                This local review server acts as the owner of its GitHub token. Fix the token and
                restart harnx-review, or retry if it was still starting.
              </p>
              <div className="rv-form-actions">
                <button
                  type="button"
                  className="rv-btn rv-btn-primary"
                  disabled={rateLimitActive || localRetryBusy}
                  aria-busy={localRetryBusy}
                  onClick={() => {
                    setLocalRetryBusy(true);
                    void handleResumeSession().finally(() => setLocalRetryBusy(false));
                  }}
                >
                  {localRetryBusy ? 'Checking…' : 'Retry'}
                </button>
              </div>
            </section>
          </main>
        ) : sessionRefreshError ? (
          <main className="rv-center-stage">
            <section className="rv-card rv-error-card" role="alert">
              <h1>Session verification unavailable</h1>
              <p>
                <strong>{sessionRefreshError.code}:</strong> {sessionRefreshError.message}
              </p>
              <p>
                Your unsaved edits remain protected until the signed-in GitHub account is verified.
              </p>
              <div className="rv-form-actions">
                <button
                  type="button"
                  className="rv-btn rv-btn-primary"
                  disabled={rateLimitActive}
                  onClick={() => void handleResumeSession()}
                >
                  Retry session check
                </button>
                {loginHref && (
                  <a
                    className="rv-btn rv-btn-secondary"
                    href={loginHref}
                    target={hasUnsavedDrafts ? '_blank' : undefined}
                    rel={hasUnsavedDrafts ? 'noopener noreferrer' : undefined}
                  >
                    Sign in with GitHub
                  </a>
                )}
              </div>
            </section>
          </main>
        ) : (
          <main className="rv-center-stage">
            <section className="rv-card rv-auth-card" aria-labelledby="rv-auth-heading">
              <h1 id="rv-auth-heading" className="rv-card-title">
                GitHub sign-in required
              </h1>
              <p className="rv-card-subtitle">
                Sign in with GitHub to verify repository Contents access before viewing diffs or
                shared review comments.
              </p>
              {loginHref && (
                <div className="rv-form-actions">
                  <a
                    className="rv-btn rv-btn-primary"
                    href={loginHref}
                    target={hasUnsavedDrafts ? '_blank' : undefined}
                    rel={hasUnsavedDrafts ? 'noopener noreferrer' : undefined}
                  >
                    Sign in with GitHub
                  </a>
                  {!authBanner && (hasUnsavedDrafts || preservedActorId !== null) && (
                    <button
                      type="button"
                      className="rv-btn rv-btn-secondary"
                      disabled={rateLimitActive}
                      onClick={() => void handleResumeSession()}
                    >
                      Resume session
                    </button>
                  )}
                </div>
              )}
            </section>
          </main>
        )
      ) : route.kind === 'home' ? (
        <LandingPage publicBase={config.public_base} onNavigate={navigateTo} />
      ) : route.kind === 'invalid' ? (
        <main className="rv-center-stage">
          <section className="rv-card rv-error-card" role="alert">
            <h1>Invalid review URL</h1>
            <p>{route.message}</p>
            <div className="rv-form-actions">
              <button
                type="button"
                className="rv-btn rv-btn-primary"
                onClick={() => navigateTo(config.public_base)}
              >
                Back to review home
              </button>
            </div>
          </section>
        </main>
      ) : showRateLimitReadCard && rateLimitCooldown ? (
        <main className="rv-center-stage">
          <section className="rv-card rv-error-card" role="alert">
            <h1>GitHub rate limit reached</h1>
            <p>
              <strong>{rateLimitCooldown.code}:</strong> {rateLimitCooldown.message}
            </p>
            <p>
              {rateLimitActive
                ? `Wait ${formatCooldownDuration(rateLimitCooldown.retryAfterSeconds)} before explicitly retrying.`
                : 'Cooldown elapsed — click Retry to reload the review explicitly.'}
            </p>
            {hasUnsavedDrafts && (
              <p>
                Your unsaved edits are preserved for this account and will be restored when the
                review reloads.
              </p>
            )}
            <div className="rv-form-actions">
              {route.kind === 'compare' && (
                <button
                  type="button"
                  className="rv-btn rv-btn-primary"
                  disabled={rateLimitActive}
                  onClick={() => void loadComparison(route.params)}
                >
                  Retry
                </button>
              )}
              <button
                type="button"
                className="rv-btn rv-btn-secondary"
                onClick={() => navigateTo(config.public_base)}
              >
                Back to review home
              </button>
            </div>
          </section>
        </main>
      ) : route.kind === 'plan' && client ? (
        <PlanWorkspace
          // A new token is a new plan link: start over rather than keep the old view.
          key={`plan:${route.planUrl}:${route.token ?? ''}:${session.actor.github_user_id}`}
          planUrl={route.planUrl}
          planToken={route.token}
          publicBase={config.public_base}
          client={client}
          actor={session.actor}
          csrfToken={session.csrf_token}
          refreshNonce={planRefreshNonce + compareRefreshNonce}
          sidebarOpen={sidebarOpen}
          hasUnsavedDrafts={hasUnsavedDrafts}
          onCloseMobileSidebar={(options) => {
            setSidebarOpen(false);
            if (options?.restoreFocus) {
              const btn = planItemsButtonRef.current;
              if (btn && window.getComputedStyle(btn).display !== 'none') {
                btn.focus();
              }
            }
          }}
          onNavigateHome={() => navigateTo(config.public_base)}
          onPlanTitleChange={setPlanTitle}
          onPlanLoadingChange={setPlanLoading}
          onPlanHasViewChange={setPlanHasView}
          handleApiFailure={handleApiFailure}
          isRateLimitCooldownActive={isRateLimitCooldownActive}
          rateLimitActive={rateLimitActive}
          rateLimitMode={rateLimitCooldown?.mode ?? null}
          rateLimitRetryAfterSeconds={rateLimitCooldown?.retryAfterSeconds ?? null}
          rateLimitMessage={rateLimitCooldown?.message ?? null}
          rateLimitCode={rateLimitCooldown?.code ?? null}
          rateLimitSeqRef={rateLimitSeqRef}
          clearRateLimitCooldownSince={clearRateLimitCooldownSince}
          settleCooldownAfterReload={settleCooldownAfterReload}
          contextEpochRef={contextEpochRef}
          writeEpochRef={writeEpochRef}
          epochControllerRef={epochControllerRef}
          writeControllerRef={writeControllerRef}
          bumpReadEpoch={bumpReadEpoch}
          isCurrentEpoch={isCurrentEpoch}
          isCurrentWriteEpoch={isCurrentWriteEpoch}
          scopedDrafts={scopedDrafts}
          scopedDraftsRef={scopedDraftsRef}
          updateScopedDrafts={updateScopedDrafts}
          scopedEditBaselines={scopedEditBaselines}
          scopedEditBaselinesRef={scopedEditBaselinesRef}
          updateScopedEditBaselines={updateScopedEditBaselines}
          scopedOpenEdits={scopedOpenEdits}
          setScopedOpenEdits={setScopedOpenEdits}
          scopedEditErrors={scopedEditErrors}
          setScopedEditErrors={setScopedEditErrors}
          scopedDeleteErrors={scopedDeleteErrors}
          setScopedDeleteErrors={setScopedDeleteErrors}
          scopedOpenReplies={scopedOpenReplies}
          setScopedOpenReplies={setScopedOpenReplies}
          scopedReplyErrors={scopedReplyErrors}
          setScopedReplyErrors={setScopedReplyErrors}
          scopedCompleteErrors={scopedCompleteErrors}
          setScopedCompleteErrors={setScopedCompleteErrors}
          draftIdempotencyKey={draftIdempotencyKey}
          dropIdempotencyKey={dropIdempotencyKey}
          rememberUnsettledKey={rememberUnsettledKey}
          unsettledKeys={unsettledKeys}
          unsettledKeysRef={unsettledKeysRef}
          draftsGenerationRef={draftsGenerationRef}
        />
      ) : (
        <div className="rv-main-layout">
          {visibleComparison && (
            <FileTree
              key={`tree:${compareScopeKey ?? 'none'}`}
              files={visibleComparison.files}
              snapshot={visibleComparison.snapshot}
              viewedState={visibleViewedVersion?.viewed ?? null}
              pendingViewed={pendingViewed}
              commentCounts={commentCountsByFile}
              activeFileKey={activeFileKey}
              sidebarOpen={sidebarOpen}
              onSelectFile={(key) => {
                setActiveFileKey(key);
                if (!visibleComparison || loadedFileKeysRef.current.has(key)) {
                  return;
                }
                const targetFile = visibleComparison.files.find((f) => fileKey(f) === key);
                if (!targetFile) {
                  return;
                }
                const pending = pendingViewed[key];
                const collapsed = pending
                  ? pending.collapsed
                  : matchViewedForFile(
                      visibleViewedVersion?.viewed ?? null,
                      visibleComparison.snapshot,
                      targetFile,
                    ).collapsed;
                if (!collapsed) {
                  fileSchedulerRef.current?.enqueuePriority(
                    visibleComparison.snapshot,
                    targetFile,
                  );
                }
              }}
              onCloseMobile={() => setSidebarOpen(false)}
            />
          )}

          <main className="rv-content-column">
            {compareLoading && !visibleComparison && !visibleReviewVersion && (
              <div className="rv-loading-panel" role="status">
                {comparePreparing
                  ? "Cloning repository. Large repositories can take a few minutes; this page will update when it's ready."
                  : 'Loading comparison and review state...'}
              </div>
            )}

            {compareError && (
              <div className="rv-banner rv-banner-warn" role="alert">
                <div className="rv-banner-body">
                  <strong>{compareError.code}:</strong> {compareError.message}
                </div>
                <div className="rv-banner-actions">
                  <button
                    type="button"
                    className="rv-btn rv-btn-secondary rv-btn-sm"
                    disabled={rateLimitActive}
                    onClick={() => {
                      if (route.kind === 'compare') {
                        void loadComparison(route.params);
                      }
                    }}
                  >
                    Reload comparison
                  </button>
                </div>
              </div>
            )}

            {visibleReviewVersion && (
              <SubmitBar
                key={`submit:${reviewScopeKey ?? 'none'}`}
                review={visibleReviewVersion.review}
                reviewRevision={visibleReviewVersion.revision}
                target={visibleTarget}
                comparison={visibleComparison}
                actor={session.actor}
                selectedIds={selectedSubmitIds}
                onSelectAllMine={() => {
                  const ownIds = visibleReviewVersion.review.comments
                    .filter((c) => isOwnComment(c, session.actor))
                    .map((c) => c.id);
                  setSelectedSubmitIds(new Set(ownIds));
                }}
                onClearSelection={() => setSelectedSubmitIds(new Set())}
                onSubmit={handleSubmitReview}
                submitBusy={submitBusy}
                submitError={submitError}
                submitConflict={submitConflict}
                onDismissConflict={() => setActiveSubmitConflict(null)}
                rateLimitActive={rateLimitActive}
              />
            )}

            {(visibleComparison || visibleReviewVersion) && (
              <DiffWorkspace
                key={`workspace:${compareScopeKey ?? reviewScopeKey ?? 'none'}`}
                snapshot={visibleComparison?.snapshot ?? null}
                files={visibleComparison?.files ?? []}
                fileContents={fileContents}
                fileLoading={fileLoading}
                fileErrors={fileErrors}
                initialViewedPending={!viewedSettled}
                onRetryFile={(file) => {
                  if (visibleComparison) {
                    fileSchedulerRef.current?.enqueuePriority(visibleComparison.snapshot, file);
                  }
                }}
                onFileVisibilityChange={handleFileVisibilityChange}
                onFileVisibilityReset={handleFileVisibilityReset}
                review={visibleReviewVersion?.review ?? null}
                actor={session.actor}
                publicBase={config.public_base}
                viewedState={visibleViewedVersion?.viewed ?? null}
                pendingViewed={pendingViewed}
                viewedBusyKeys={viewedBusyKeys}
                diffStyle={diffStyle}
                wrapLines={wrapLines}
                activeFileKey={activeFileKey}
                onToggleViewed={updateViewedState}
                onToggleCollapse={updateViewedState}
                selectedSubmitIds={selectedSubmitIds}
                onToggleSubmitSelect={(commentId, selected) => {
                  setSelectedSubmitIds((prev) => {
                    const next = new Set(prev);
                    if (selected) {
                      next.add(commentId);
                    } else {
                      next.delete(commentId);
                    }
                    return next;
                  });
                }}
                drafts={drafts}
                onChangeDraft={handleChangeDraft}
                openFileComposers={openFileComposers}
                onOpenFileComposer={(key) => {
                  if (!compareScopeKey) return;
                  const scope = compareScopeKey;
                  setScopedOpenFileComposers((prev) => ({
                    ...prev,
                    [scope]: {
                      ...prev[scope],
                      [key]: true,
                    },
                  }));
                }}
                onCloseFileComposer={(key) => {
                  if (!compareScopeKey) return;
                  const scope = compareScopeKey;
                  setScopedOpenFileComposers((prev) => ({
                    ...prev,
                    [scope]: {
                      ...prev[scope],
                      [key]: false,
                    },
                  }));
                  setScopedCreateErrors((prev) => {
                    const bucket = prev[scope];
                    const errKey = `new-file:${key}`;
                    if (!bucket?.[errKey]) return prev;
                    const nextBucket = { ...bucket };
                    delete nextBucket[errKey];
                    return { ...prev, [scope]: nextBucket };
                  });
                }}
                activeLineComposer={activeLineComposer}
                onOpenLineComposer={(composer) => {
                  if (!compareScopeKey) return;
                  const scope = compareScopeKey;
                  setScopedLineComposers((prev) => ({ ...prev, [scope]: composer }));
                }}
                onCloseLineComposer={() => {
                  if (!compareScopeKey) return;
                  const scope = compareScopeKey;
                  setScopedLineComposers((prev) => ({ ...prev, [scope]: null }));
                }}
                createBusyKeys={createBusyKeys}
                createErrors={createErrors}
                onCreateComment={handleCreateComment}
                openEdits={openEdits}
                editBaselines={editBaselines}
                editBusyIds={editBusyIds}
                editErrors={editErrors}
                onOpenEdit={handleOpenEdit}
                onSaveEdit={handleSaveEdit}
                onReconcileEdit={handleReconcileEdit}
                onCancelEdit={handleCancelEdit}
                deleteBusyIds={deleteBusyIds}
                deleteErrors={deleteErrors}
                onDeleteComment={handleDeleteComment}
                openReplies={openReplies}
                replyBusyIds={replyBusyIds}
                replyErrors={replyErrors}
                onOpenReply={handleOpenReply}
                onSubmitReply={handleSubmitReply}
                onCancelReply={handleCancelReply}
                completeBusyIds={completeBusyIds}
                completeErrors={completeErrors}
                onToggleComplete={handleToggleComplete}
                onNavigateAnchorUrl={(href) =>
                  navigateTo(extractRelativeHref(href, config.public_base))
                }
                rateLimitActive={rateLimitActive}
              />
            )}
          </main>
        </div>
      )}
    </div>
  );
}

export default App;
