// SPDX-License-Identifier: MIT OR Apache-2.0

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type {
  Comparison,
  FileContent,
  FileEntry,
  InvalidateEvent,
  LineSelection,
  ReviewComment,
  ReviewTarget,
  ReviewVersion,
  RuntimeConfig,
  SessionInfo,
  Snapshot,
  ViewedVersion,
} from './types.ts';
import { ReviewApiClient, isApiError } from './lib/api.ts';
import {
  buildViewedFilePayload,
  fileKey,
  isOwnComment,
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
import { SubmitBar, type SubmitConflictState } from './components/SubmitBar.tsx';
import type { FormErrorState } from './components/CommentThread.tsx';

export function App() {
  const [config, setConfig] = useState<RuntimeConfig | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const [session, setSession] = useState<SessionInfo | null>(null);
  const [authChecked, setAuthChecked] = useState(false);
  const [authBanner, setAuthBanner] = useState<FormErrorState | null>(null);

  const [locationUrl, setLocationUrl] = useState(() => ({
    pathname: window.location.pathname,
    search: window.location.search,
  }));

  const [comparison, setComparison] = useState<Comparison | null>(null);
  const [retainedTarget, setRetainedTarget] = useState<ReviewTarget | null>(null);
  const [compareLoading, setCompareLoading] = useState(false);
  const [compareError, setCompareError] = useState<FormErrorState | null>(null);

  const [reviewVersion, setReviewVersion] = useState<ReviewVersion | null>(null);
  const [viewedVersion, setViewedVersion] = useState<ViewedVersion | null>(null);

  const [fileContents, setFileContents] = useState<Record<string, FileContent>>({});
  const [fileLoading, setFileLoading] = useState<Record<string, boolean>>({});
  const [fileErrors, setFileErrors] = useState<Record<string, FormErrorState>>({});

  const [diffStyle, setDiffStyle] = useState<'split' | 'unified'>('split');
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [activeFileKey, setActiveFileKey] = useState<string | null>(null);
  const [liveState, setLiveState] = useState<LiveConnectionState>('offline');

  // Preserved editor state across conflicts, 401/410 errors, and SSE reloads
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [openFileComposers, setOpenFileComposers] = useState<Record<string, boolean>>({});
  const [activeLineComposer, setActiveLineComposer] = useState<ActiveLineComposer | null>(null);
  const [createBusyKeys, setCreateBusyKeys] = useState<Record<string, boolean>>({});
  const [createErrors, setCreateErrors] = useState<Record<string, FormErrorState>>({});

  const [openEdits, setOpenEdits] = useState<Record<string, boolean>>({});
  const [editBusyIds, setEditBusyIds] = useState<Record<string, boolean>>({});
  const [editErrors, setEditErrors] = useState<Record<string, FormErrorState>>({});

  const [deleteBusyIds, setDeleteBusyIds] = useState<Record<string, boolean>>({});
  const [deleteErrors, setDeleteErrors] = useState<Record<string, FormErrorState>>({});

  const [openReplies, setOpenReplies] = useState<Record<string, boolean>>({});
  const [replyBusyIds, setReplyBusyIds] = useState<Record<string, boolean>>({});
  const [replyErrors, setReplyErrors] = useState<Record<string, FormErrorState>>({});

  const [completeBusyIds, setCompleteBusyIds] = useState<Record<string, boolean>>({});
  const [completeErrors, setCompleteErrors] = useState<Record<string, FormErrorState>>({});

  const [viewedBusyKeys, setViewedBusyKeys] = useState<Record<string, boolean>>({});
  const [pendingViewed, setPendingViewed] = useState<
    Record<string, { viewed: boolean; collapsed: boolean }>
  >({});
  const [viewedBannerError, setViewedBannerError] = useState<FormErrorState | null>(null);

  const [selectedSubmitIds, setSelectedSubmitIds] = useState<Set<string>>(() => new Set());
  const [submitBusy, setSubmitBusy] = useState(false);
  const [submitError, setSubmitError] = useState<FormErrorState | null>(null);
  const [submitConflict, setSubmitConflict] = useState<SubmitConflictState | null>(null);

  const client = useMemo(() => (config ? new ReviewApiClient(config) : null), [config]);
  const reviewRevisionRef = useRef<number | null>(null);
  const viewedRevisionRef = useRef<number | null>(null);
  const initializedGenRef = useRef<string | null>(null);
  const fileAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    reviewRevisionRef.current = reviewVersion?.revision ?? null;
  }, [reviewVersion]);

  useEffect(() => {
    viewedRevisionRef.current = viewedVersion?.revision ?? null;
  }, [viewedVersion]);

  const resetCompareView = useCallback(() => {
    setComparison(null);
    setRetainedTarget(null);
    setReviewVersion(null);
    setViewedVersion(null);
    setCompareError(null);
    setSubmitConflict(null);
    setSubmitError(null);
    initializedGenRef.current = null;
  }, []);

  useEffect(() => {
    const onPopState = () => {
      const next = {
        pathname: window.location.pathname,
        search: window.location.search,
      };
      setLocationUrl(next);
      if (config) {
        const parsed = parseCompareRoute(next.pathname, next.search, config.public_base);
        if (parsed.kind !== 'compare') {
          resetCompareView();
        }
      }
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, [config, resetCompareView]);

  // Load runtime config and current session on startup
  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const loadedConfig = await ReviewApiClient.loadConfig();
        if (!active) return;
        setConfig(loadedConfig);
        const api = new ReviewApiClient(loadedConfig);
        try {
          const loadedSession = await api.getSession();
          if (!active) return;
          setSession(loadedSession);
          setAuthChecked(true);
        } catch (error) {
          if (!active) return;
          setAuthChecked(true);
          if (isApiError(error)) {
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
    };
  }, []);

  const route: AppRoute = useMemo(() => {
    if (!config) {
      return { kind: 'home' };
    }
    return parseCompareRoute(locationUrl.pathname, locationUrl.search, config.public_base);
  }, [config, locationUrl]);

  const navigateTo = useCallback(
    (nextPath: string) => {
      const url = new URL(nextPath, window.location.origin);
      window.history.pushState(null, '', `${url.pathname}${url.search}`);
      setLocationUrl({ pathname: url.pathname, search: url.search });
      if (config) {
        const parsed = parseCompareRoute(url.pathname, url.search, config.public_base);
        if (parsed.kind !== 'compare') {
          resetCompareView();
        }
      }
    },
    [config, resetCompareView],
  );

  const target: ReviewTarget | null = useMemo(() => {
    return comparison?.target ?? retainedTarget ?? reviewVersion?.review.target ?? null;
  }, [comparison, retainedTarget, reviewVersion]);

  const generation = reviewVersion?.review.generation ?? null;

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

  const handleApiFailure = useCallback((error: unknown): FormErrorState => {
    if (isApiError(error)) {
      if (error.status === 401) {
        setSession(null);
        setAuthBanner({
          code: error.code,
          message:
            'Your GitHub session expired or was revoked. Sign in again — your unsaved editor text is preserved.',
        });
      } else if (error.status === 403) {
        setAuthBanner({ code: error.code, message: error.message });
      }
      return { code: error.code, message: error.message };
    }
    return {
      code: 'network_error',
      message: error instanceof Error ? error.message : 'Request failed.',
    };
  }, []);

  const loadComparison = useCallback(
    async (params: CompareRouteParams, signal?: AbortSignal) => {
      if (!client || !session) return;
      client.setCsrfToken(session.csrf_token);
      setCompareLoading(true);
      setCompareError(null);
      setViewedBannerError(null);
      setSubmitConflict(null);
      setSubmitError(null);
      setFileContents({});
      setFileLoading({});
      setFileErrors({});
      fileAbortRef.current?.abort();

      try {
        if (params.snapshot) {
          const verified = await client.reopenSnapshot(params.snapshot, signal);
          if (signal?.aborted) return;
          const openedReview = await client.openReview(verified.snapshot, signal);
          if (signal?.aborted) return;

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
          setReviewVersion(openedReview);
          syncSelectionForNewReview(openedReview, session.actor.github_user_id);

          const viewed = await client.getViewed(
            verified.target,
            openedReview.review.generation,
            signal,
          );
          if (!signal?.aborted) {
            setViewedVersion(viewed);
          }
          return;
        }

        const result = await client.compare(params, signal);
        if (signal?.aborted) return;
        setComparison(result);
        setRetainedTarget(result.target);
        if (result.review) {
          setReviewVersion(result.review);
          syncSelectionForNewReview(result.review, session.actor.github_user_id);
          const viewed = await client.getViewed(
            result.target,
            result.review.review.generation,
            signal,
          );
          if (!signal?.aborted) {
            setViewedVersion(viewed);
          }
        }
      } catch (error) {
        if (signal?.aborted) return;
        const formatted = handleApiFailure(error);
        setCompareError(formatted);

        // If pinned code snapshot is unavailable (410) or stale (409), attempt retained review read!
        if (
          isApiError(error) &&
          (error.status === 410 || error.status === 409)
        ) {
          let fallbackTarget: ReviewTarget | null = null;
          if (params.snapshot?.worktree) {
            fallbackTarget = {
              kind: 'worktree',
              repo_id: params.snapshot.repo.id,
              mapping: params.snapshot.worktree.mapping,
              head_sha: params.snapshot.head_sha,
              fingerprint: params.snapshot.worktree.fingerprint,
            };
          } else if (params.repo_id && /^[0-9a-f]{40}$/.test(params.head)) {
            fallbackTarget = {
              kind: 'commit',
              repo_id: params.repo_id,
              head_sha: params.head,
            };
          }
          if (fallbackTarget) {
            setRetainedTarget(fallbackTarget);
            try {
              const retained = await client.getReview(fallbackTarget, signal);
              if (signal?.aborted) return;
              setReviewVersion(retained);
              syncSelectionForNewReview(retained, session.actor.github_user_id);
              const viewed = await client.getViewed(
                fallbackTarget,
                retained.review.generation,
                signal,
              );
              if (!signal?.aborted) {
                setViewedVersion(viewed);
              }
            } catch {
              // No retained review exists or access denied; compareError already shown
            }
          }
        }
      } finally {
        if (!signal?.aborted) {
          setCompareLoading(false);
        }
      }
    },
    [client, session, handleApiFailure, syncSelectionForNewReview],
  );

  // Trigger compare load when route is compare and session is active
  useEffect(() => {
    if (route.kind !== 'compare' || !client || !session) {
      return;
    }

    const controller = new AbortController();
    const params = route.params;
    void (async () => {
      await Promise.resolve();
      if (!controller.signal.aborted) {
        await loadComparison(params, controller.signal);
      }
    })();
    return () => {
      controller.abort();
    };
  }, [route, client, session, loadComparison]);

  const fetchSingleFile = useCallback(
    async (snapshot: Snapshot, file: FileEntry, signal?: AbortSignal) => {
      if (!client || !session) return;
      const key = fileKey(file);
      setFileLoading((prev) => ({ ...prev, [key]: true }));
      setFileErrors((prev) => {
        if (!prev[key]) return prev;
        const next = { ...prev };
        delete next[key];
        return next;
      });
      try {
        client.setCsrfToken(session.csrf_token);
        const content = await client.getFile(snapshot, file, signal);
        if (signal?.aborted) return;
        setFileContents((prev) => ({ ...prev, [key]: content }));
      } catch (error) {
        if (signal?.aborted) return;
        const formatted = handleApiFailure(error);
        setFileErrors((prev) => ({ ...prev, [key]: formatted }));
        if (isApiError(error) && (error.status === 409 || error.status === 410)) {
          setCompareError(formatted);
        }
      } finally {
        if (!signal?.aborted) {
          setFileLoading((prev) => ({ ...prev, [key]: false }));
        }
      }
    },
    [client, session, handleApiFailure],
  );

  // Bounded concurrent fetch for visible/uncollapsed files in the loaded comparison
  useEffect(() => {
    if (!comparison || !client || !session) return;
    const controller = new AbortController();
    fileAbortRef.current = controller;

    const queue = comparison.files.filter((file) => {
      const key = fileKey(file);
      if (fileContents[key]) return false;
      const match = matchViewedForFile(
        viewedVersion?.viewed ?? null,
        comparison.snapshot,
        file,
      );
      return !match.collapsed;
    });

    let index = 0;
    const workers = Array.from({ length: Math.min(4, queue.length) }, async () => {
      while (index < queue.length && !controller.signal.aborted) {
        const nextFile = queue[index];
        index += 1;
        await fetchSingleFile(comparison.snapshot, nextFile, controller.signal);
      }
    });
    void Promise.all(workers);

    return () => {
      controller.abort();
    };
    // Intentionally run when comparison snapshot/files change
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [comparison, client, session]);

  const refetchInFlightRef = useRef(false);
  const refetchQueuedRef = useRef(false);

  const refetchReviewAndViewed = useCallback(async () => {
    if (!client || !session || !target || !generation) {
      return;
    }
    if (refetchInFlightRef.current) {
      refetchQueuedRef.current = true;
      return;
    }
    refetchInFlightRef.current = true;
    try {
      do {
        refetchQueuedRef.current = false;
        const [nextReview, nextViewed] = await Promise.all([
          client.getReview(target),
          client.getViewed(target, generation),
        ]);
        setReviewVersion(nextReview);
        setViewedVersion(nextViewed);
        syncSelectionForNewReview(nextReview, session.actor.github_user_id);
      } while (refetchQueuedRef.current);
    } catch (error) {
      handleApiFailure(error);
    } finally {
      refetchInFlightRef.current = false;
    }
  }, [client, session, target, generation, handleApiFailure, syncSelectionForNewReview]);

  // Authenticated SSE invalidation stream with reconnect & tab-resume authoritative reread
  useEffect(() => {
    if (!client || !session || !target || !generation) {
      return;
    }

    let closed = false;
    let currentSource: EventSource | null = null;
    let reconnectTimer: number | null = null;
    let attempt = 0;

    const connect = () => {
      if (closed) return;
      setLiveState(attempt === 0 ? 'connecting' : 'reconnecting');
      const url = client.eventsUrl(target, generation);
      const source = new EventSource(url, { withCredentials: true });
      currentSource = source;

      source.onopen = () => {
        if (closed) return;
        attempt = 0;
        setLiveState('live');
      };

      source.addEventListener('invalidate', (rawEvent: MessageEvent<string>) => {
        if (closed) return;
        try {
          const payload = JSON.parse(rawEvent.data) as InvalidateEvent;
          if (payload.reason === 'initial') {
            if (
              payload.review_revision !== reviewRevisionRef.current ||
              payload.viewed_revision !== viewedRevisionRef.current
            ) {
              void refetchReviewAndViewed();
            }
            return;
          }
          void refetchReviewAndViewed();
        } catch {
          void refetchReviewAndViewed();
        }
      });

      source.onerror = () => {
        source.close();
        if (currentSource === source) {
          currentSource = null;
        }
        if (closed) return;
        setLiveState('reconnecting');
        const delayMs = Math.min(10_000, 1000 * 2 ** Math.min(attempt, 3));
        attempt += 1;
        reconnectTimer = window.setTimeout(async () => {
          if (closed) return;
          try {
            const activeSession = await client.getSession();
            if (!activeSession) {
              setSession(null);
              setLiveState('offline');
              setAuthBanner({
                code: 'authentication_required',
                message:
                  'Your GitHub session expired. Sign in again — unsaved editor text is preserved.',
              });
              return;
            }
            await refetchReviewAndViewed();
          } catch (error) {
            handleApiFailure(error);
          }
          connect();
        }, delayMs);
      };
    };

    connect();

    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible' && !closed) {
        void refetchReviewAndViewed();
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
  }, [client, session, target, generation, refetchReviewAndViewed, handleApiFailure]);

  const handleLogout = useCallback(async () => {
    if (!client) return;
    try {
      await client.logout();
    } catch {
      // Clear local session state regardless
    }
    setSession(null);
    setLiveState('offline');
  }, [client]);

  const handleResumeSession = useCallback(async () => {
    if (!client) return;
    try {
      const fresh = await client.getSession();
      if (fresh) {
        setSession(fresh);
        setAuthBanner(null);
        await refetchReviewAndViewed();
      } else {
        setAuthBanner({
          code: 'authentication_required',
          message: 'Still signed out. Complete GitHub sign-in first, then click Resume.',
        });
      }
    } catch (error) {
      handleApiFailure(error);
    }
  }, [client, refetchReviewAndViewed, handleApiFailure]);

  const handleChangeDraft = useCallback((key: string, value: string) => {
    setDrafts((prev) => ({ ...prev, [key]: value }));
  }, []);

  const handleCreateComment = useCallback(
    async (file: FileEntry, lines: LineSelection | null, draftKey: string) => {
      if (!client || !session || !comparison || !target || !generation) return;
      const body = drafts[draftKey] ?? '';
      if (!body.trim()) return;

      setCreateBusyKeys((prev) => ({ ...prev, [draftKey]: true }));
      setCreateErrors((prev) => {
        const next = { ...prev };
        delete next[draftKey];
        return next;
      });
      try {
        const beforeIds = new Set(reviewVersion?.review.comments.map((c) => c.id) ?? []);
        const nextReview = await client.createComment(target, {
          generation,
          body,
          snapshot: comparison.snapshot,
          file,
          lines,
        });
        const created = nextReview.review.comments.find((c) => !beforeIds.has(c.id));
        setReviewVersion(nextReview);
        setSelectedSubmitIds((prev) => {
          const next = new Set(prev);
          if (created) {
            next.add(created.id);
          }
          return next;
        });
        setDrafts((prev) => {
          const next = { ...prev };
          delete next[draftKey];
          return next;
        });
        if (lines === null) {
          const fk = fileKey(file);
          setOpenFileComposers((prev) => ({ ...prev, [fk]: false }));
        } else {
          setActiveLineComposer(null);
        }
        setSubmitConflict(null);
      } catch (error) {
        const formatted = handleApiFailure(error);
        setCreateErrors((prev) => ({ ...prev, [draftKey]: formatted }));
        if (isApiError(error) && (error.status === 409 || error.status === 410)) {
          setCompareError(formatted);
        }
      } finally {
        setCreateBusyKeys((prev) => ({ ...prev, [draftKey]: false }));
      }
    },
    [client, session, comparison, target, generation, drafts, reviewVersion, handleApiFailure],
  );

  const handleOpenEdit = useCallback((comment: ReviewComment) => {
    setDrafts((prev) => ({
      ...prev,
      [`edit:${comment.id}`]: prev[`edit:${comment.id}`] ?? comment.body,
    }));
    setOpenEdits((prev) => ({ ...prev, [comment.id]: true }));
    setEditErrors((prev) => {
      const next = { ...prev };
      delete next[comment.id];
      return next;
    });
  }, []);

  const handleSaveEdit = useCallback(
    async (comment: ReviewComment) => {
      if (!client || !session || !target || !generation) return;
      const key = `edit:${comment.id}`;
      const body = drafts[key] ?? comment.body;
      setEditBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setEditErrors((prev) => {
        const next = { ...prev };
        delete next[comment.id];
        return next;
      });
      try {
        const nextReview = await client.editComment(target, comment.id, {
          generation,
          content_version: comment.content_version,
          body,
        });
        setReviewVersion(nextReview);
        syncSelectionForNewReview(nextReview, session.actor.github_user_id);
        setOpenEdits((prev) => ({ ...prev, [comment.id]: false }));
        setDrafts((prev) => {
          const next = { ...prev };
          delete next[key];
          return next;
        });
        setSubmitConflict(null);
      } catch (error) {
        const formatted = handleApiFailure(error);
        setEditErrors((prev) => ({ ...prev, [comment.id]: formatted }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed();
        }
      } finally {
        setEditBusyIds((prev) => ({ ...prev, [comment.id]: false }));
      }
    },
    [client, session, target, generation, drafts, handleApiFailure, syncSelectionForNewReview, refetchReviewAndViewed],
  );

  const handleCancelEdit = useCallback((commentId: string) => {
    setOpenEdits((prev) => ({ ...prev, [commentId]: false }));
    setEditErrors((prev) => {
      const next = { ...prev };
      delete next[commentId];
      return next;
    });
    setDrafts((prev) => {
      const next = { ...prev };
      delete next[`edit:${commentId}`];
      return next;
    });
  }, []);

  const handleDeleteComment = useCallback(
    async (comment: ReviewComment) => {
      if (!client || !session || !target || !generation) return;
      setDeleteBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setDeleteErrors((prev) => {
        const next = { ...prev };
        delete next[comment.id];
        return next;
      });
      try {
        const nextReview = await client.deleteComment(target, comment.id, {
          generation,
          content_version: comment.content_version,
        });
        setReviewVersion(nextReview);
        syncSelectionForNewReview(nextReview, session.actor.github_user_id);
        setSubmitConflict(null);
      } catch (error) {
        const formatted = handleApiFailure(error);
        setDeleteErrors((prev) => ({ ...prev, [comment.id]: formatted }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed();
        }
      } finally {
        setDeleteBusyIds((prev) => ({ ...prev, [comment.id]: false }));
      }
    },
    [client, session, target, generation, handleApiFailure, syncSelectionForNewReview, refetchReviewAndViewed],
  );

  const handleOpenReply = useCallback((commentId: string) => {
    setOpenReplies((prev) => ({ ...prev, [commentId]: true }));
    setReplyErrors((prev) => {
      const next = { ...prev };
      delete next[commentId];
      return next;
    });
  }, []);

  const handleSubmitReply = useCallback(
    async (comment: ReviewComment) => {
      if (!client || !session || !target || !generation) return;
      const key = `reply:${comment.id}`;
      const body = drafts[key] ?? '';
      if (!body.trim()) return;
      setReplyBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setReplyErrors((prev) => {
        const next = { ...prev };
        delete next[comment.id];
        return next;
      });
      try {
        const nextReview = await client.replyComment(target, comment.id, {
          generation,
          version: comment.version,
          body,
        });
        setReviewVersion(nextReview);
        setOpenReplies((prev) => ({ ...prev, [comment.id]: false }));
        setDrafts((prev) => {
          const next = { ...prev };
          delete next[key];
          return next;
        });
      } catch (error) {
        const formatted = handleApiFailure(error);
        setReplyErrors((prev) => ({ ...prev, [comment.id]: formatted }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed();
        }
      } finally {
        setReplyBusyIds((prev) => ({ ...prev, [comment.id]: false }));
      }
    },
    [client, session, target, generation, drafts, handleApiFailure, refetchReviewAndViewed],
  );

  const handleCancelReply = useCallback((commentId: string) => {
    setOpenReplies((prev) => ({ ...prev, [commentId]: false }));
    setReplyErrors((prev) => {
      const next = { ...prev };
      delete next[commentId];
      return next;
    });
    setDrafts((prev) => {
      const next = { ...prev };
      delete next[`reply:${commentId}`];
      return next;
    });
  }, []);

  const handleToggleComplete = useCallback(
    async (comment: ReviewComment) => {
      if (!client || !session || !target || !generation) return;
      setCompleteBusyIds((prev) => ({ ...prev, [comment.id]: true }));
      setCompleteErrors((prev) => {
        const next = { ...prev };
        delete next[comment.id];
        return next;
      });
      try {
        const nextReview = await client.setCompleted(target, comment.id, {
          generation,
          version: comment.version,
          completed: !comment.completed,
        });
        setReviewVersion(nextReview);
      } catch (error) {
        const formatted = handleApiFailure(error);
        setCompleteErrors((prev) => ({ ...prev, [comment.id]: formatted }));
        if (isApiError(error) && error.status === 409) {
          void refetchReviewAndViewed();
        }
      } finally {
        setCompleteBusyIds((prev) => ({ ...prev, [comment.id]: false }));
      }
    },
    [client, session, target, generation, handleApiFailure, refetchReviewAndViewed],
  );

  const handleSubmitReview = useCallback(
    async (confirmConflictRevision?: number) => {
      if (!client || !session || !target || !reviewVersion) return;
      const expectedRevision = confirmConflictRevision ?? reviewVersion.revision;
      const selected = normalizeSelection(
        reviewVersion.review.comments,
        session.actor,
        selectedSubmitIds,
      );
      setSubmitBusy(true);
      setSubmitError(null);
      try {
        const nextReview = await client.submitReview(target, {
          generation: reviewVersion.review.generation,
          expected_revision: expectedRevision,
          selected,
        });
        setReviewVersion(nextReview);
        setSubmitConflict(null);
        syncSelectionForNewReview(nextReview, session.actor.github_user_id);
      } catch (error) {
        const formatted = handleApiFailure(error);
        if (isApiError(error) && error.status === 409) {
          // Never auto-replace stale Submit selection: refetch fresh revision & require reconfirm
          try {
            const fresh = await client.getReview(target);
            setReviewVersion(fresh);
            setSubmitConflict({
              staleRevision: expectedRevision,
              refreshedRevision: fresh.revision,
              message: formatted.message,
            });
          } catch {
            setSubmitError(formatted);
          }
        } else {
          setSubmitError(formatted);
        }
      } finally {
        setSubmitBusy(false);
      }
    },
    [client, session, target, reviewVersion, selectedSubmitIds, handleApiFailure, syncSelectionForNewReview],
  );

  const updateViewedState = useCallback(
    async (file: FileEntry, viewed: boolean, collapsed: boolean) => {
      if (!client || !session || !comparison || !target || !generation) return;
      const key = fileKey(file);
      setViewedBusyKeys((prev) => ({ ...prev, [key]: true }));
      setPendingViewed((prev) => ({ ...prev, [key]: { viewed, collapsed } }));
      setViewedBannerError(null);
      try {
        const expectedRevision = viewedVersion?.revision ?? 0;
        const payload = buildViewedFilePayload(
          comparison.snapshot,
          file,
          viewed,
          collapsed,
        );
        const nextViewed = await client.putViewed(target, {
          generation,
          expected_revision: expectedRevision,
          file: payload,
        });
        setViewedVersion(nextViewed);
        if (!collapsed && !fileContents[key]) {
          void fetchSingleFile(comparison.snapshot, file);
        }
      } catch (error) {
        if (isApiError(error) && error.status === 409) {
          try {
            const freshViewed = await client.getViewed(target, generation);
            setViewedVersion(freshViewed);
            setViewedBannerError({
              code: 'review_conflict',
              message:
                'Viewed state was updated from another device; refreshed latest viewed state.',
            });
          } catch (innerError) {
            setViewedBannerError(handleApiFailure(innerError));
          }
        } else {
          setViewedBannerError(handleApiFailure(error));
        }
      } finally {
        setPendingViewed((prev) => {
          const next = { ...prev };
          delete next[key];
          return next;
        });
        setViewedBusyKeys((prev) => ({ ...prev, [key]: false }));
      }
    },
    [client, session, comparison, target, generation, viewedVersion, fileContents, fetchSingleFile, handleApiFailure],
  );

  const commentCountsByFile = useMemo(() => {
    const counts = new Map<string, number>();
    if (!comparison || !reviewVersion) {
      return counts;
    }
    for (const comment of reviewVersion.review.comments) {
      const match = comparison.files.find(
        (f) =>
          f.old_path === comment.anchor.file.old_path &&
          f.new_path === comment.anchor.file.new_path,
      );
      if (match) {
        const key = fileKey(match);
        counts.set(key, (counts.get(key) ?? 0) + 1);
      }
    }
    return counts;
  }, [comparison, reviewVersion]);

  const loginHref = useMemo(() => {
    if (!client || !config) return null;
    const returnTo = normalizeReturnTo(
      locationUrl.pathname,
      locationUrl.search,
      config.public_base,
    );
    return client.loginUrl(returnTo);
  }, [client, config, locationUrl]);

  const hasUnsavedDrafts = useMemo(() => {
    return Object.values(drafts).some((text) => text.trim().length > 0);
  }, [drafts]);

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

  const showUnauthenticatedScreen =
    !session && !comparison && !reviewVersion && !hasUnsavedDrafts;

  const effectiveLiveState: LiveConnectionState =
    !client || !session || !target || !generation ? 'offline' : liveState;

  return (
    <div className="rv-shell">
      <HeaderBar
        actor={session?.actor ?? null}
        comparison={comparison}
        target={target}
        diffStyle={diffStyle}
        onDiffStyleChange={setDiffStyle}
        liveState={effectiveLiveState}
        sidebarOpen={sidebarOpen}
        onToggleSidebar={() => setSidebarOpen((prev) => !prev)}
        onNavigateHome={() => navigateTo(config.public_base)}
        onLogout={() => void handleLogout()}
        loginHref={loginHref}
        onCopyPermalink={
          comparison
            ? () => {
                void navigator.clipboard?.writeText(comparison.url);
              }
            : null
        }
      />

      {authBanner && (
        <div className="rv-banner rv-banner-error" role="alert">
          <div className="rv-banner-body">
            <strong>{authBanner.code}:</strong> {authBanner.message}
          </div>
          <div className="rv-banner-actions">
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
                {hasUnsavedDrafts && (
                  <button
                    type="button"
                    className="rv-btn rv-btn-secondary rv-btn-sm"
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

      {viewedBannerError && (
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

      {showUnauthenticatedScreen ? (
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
                <a className="rv-btn rv-btn-primary" href={loginHref}>
                  Sign in with GitHub
                </a>
              </div>
            )}
          </section>
        </main>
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
      ) : (
        <div className="rv-main-layout">
          {comparison && (
            <FileTree
              files={comparison.files}
              snapshot={comparison.snapshot}
              viewedState={viewedVersion?.viewed ?? null}
              pendingViewed={pendingViewed}
              commentCounts={commentCountsByFile}
              activeFileKey={activeFileKey}
              sidebarOpen={sidebarOpen}
              onSelectFile={(key) => setActiveFileKey(key)}
              onCloseMobile={() => setSidebarOpen(false)}
            />
          )}

          <main className="rv-content-column">
            {compareLoading && !comparison && !reviewVersion && (
              <div className="rv-loading-panel" role="status">
                Loading comparison and review state...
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

            {reviewVersion && (
              <SubmitBar
                review={reviewVersion.review}
                reviewRevision={reviewVersion.revision}
                target={target}
                actor={session?.actor ?? null}
                selectedIds={selectedSubmitIds}
                onSelectAllMine={() => {
                  const ownIds = reviewVersion.review.comments
                    .filter((c) => isOwnComment(c, session?.actor ?? null))
                    .map((c) => c.id);
                  setSelectedSubmitIds(new Set(ownIds));
                }}
                onClearSelection={() => setSelectedSubmitIds(new Set())}
                onSubmit={handleSubmitReview}
                submitBusy={submitBusy}
                submitError={submitError}
                submitConflict={submitConflict}
                onDismissConflict={() => setSubmitConflict(null)}
              />
            )}

            {(comparison || reviewVersion) && (
              <DiffWorkspace
                snapshot={comparison?.snapshot ?? null}
                files={comparison?.files ?? []}
                fileContents={fileContents}
                fileLoading={fileLoading}
                fileErrors={fileErrors}
                onRetryFile={(file) => {
                  if (comparison) {
                    void fetchSingleFile(comparison.snapshot, file);
                  }
                }}
                review={reviewVersion?.review ?? null}
                actor={session?.actor ?? null}
                publicBase={config.public_base}
                viewedState={viewedVersion?.viewed ?? null}
                pendingViewed={pendingViewed}
                viewedBusyKeys={viewedBusyKeys}
                diffStyle={diffStyle}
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
                onOpenFileComposer={(key) =>
                  setOpenFileComposers((prev) => ({ ...prev, [key]: true }))
                }
                onCloseFileComposer={(key) => {
                  setOpenFileComposers((prev) => ({ ...prev, [key]: false }));
                  setCreateErrors((prev) => {
                    const next = { ...prev };
                    delete next[`new-file:${key}`];
                    return next;
                  });
                }}
                activeLineComposer={activeLineComposer}
                onOpenLineComposer={(composer) => setActiveLineComposer(composer)}
                onCloseLineComposer={() => setActiveLineComposer(null)}
                createBusyKeys={createBusyKeys}
                createErrors={createErrors}
                onCreateComment={handleCreateComment}
                openEdits={openEdits}
                editBusyIds={editBusyIds}
                editErrors={editErrors}
                onOpenEdit={handleOpenEdit}
                onSaveEdit={handleSaveEdit}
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
              />
            )}
          </main>
        </div>
      )}
    </div>
  );
}

export default App;
