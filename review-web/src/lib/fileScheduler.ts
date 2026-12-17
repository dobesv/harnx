// SPDX-License-Identifier: MIT OR Apache-2.0

import type { FileEntry, Snapshot } from '../types.ts';
import { type ApiError, computePreparingDelayMs, PREPARING_MAX_WAIT_MS } from './api.ts';
import { fileKey } from './reviewState.ts';

export const FILE_FETCH_CONCURRENCY = 4;
export const FILE_PREFETCH_ROOT_MARGIN = '400px 0px';
export const FILE_FETCH_TIMEOUT_MS = 60_000;

export type FileFetchReason = 'visibility' | 'priority';

export type FileFetchOutcome =
  | { status: 'done' }
  | { status: 'preparing'; error: ApiError };

export interface FileSchedulerCallbacks {
  canDispatch: () => boolean;
  isEligible: (key: string, file: FileEntry, reason: FileFetchReason) => boolean;
  startFetch: (
    snapshot: Snapshot,
    file: FileEntry,
    signal: AbortSignal,
  ) => Promise<FileFetchOutcome | void>;
  onPreparingExhausted?: (snapshot: Snapshot, file: FileEntry, error: ApiError) => void;
  onPreparingCancelled?: (
    snapshot: Snapshot,
    file: FileEntry,
    reason: 'cooldown' | 'ineligible',
  ) => void;
}

interface PreparingWaitEntry {
  file: FileEntry;
  reason: FileFetchReason;
  readyAtMs: number;
  timerId: ReturnType<typeof globalThis.setTimeout> | null;
}

interface PreparingHistoryEntry {
  startedAtMs: number;
  attempts: number;
  lastError: ApiError;
}

interface PriorityQueueEntry {
  file: FileEntry;
  readyAtMs?: number;
}

export class FileFetchScheduler {
  private readonly maxConcurrent: number;
  private readonly preparingMaxWaitMs: number;
  private readonly callbacks: FileSchedulerCallbacks;
  private snapshot: Snapshot | null = null;
  private filesByKey: Map<string, FileEntry> = new Map();
  private fileOrder: string[] = [];
  private visibleKeys: Set<string> = new Set();
  private priorityQueue: Map<string, PriorityQueueEntry> = new Map();
  private visibilityQueue: Map<string, FileEntry> = new Map();
  private inFlight: Map<string, FileFetchReason> = new Map();
  private preparingWait: Map<string, PreparingWaitEntry> = new Map();
  private preparingHistory: Map<string, PreparingHistoryEntry> = new Map();
  private batchController: AbortController | null = null;
  private batchId = 0;

  constructor(
    callbacks: FileSchedulerCallbacks,
    maxConcurrent = FILE_FETCH_CONCURRENCY,
    preparingMaxWaitMs = PREPARING_MAX_WAIT_MS,
  ) {
    this.callbacks = callbacks;
    this.maxConcurrent = maxConcurrent;
    this.preparingMaxWaitMs = preparingMaxWaitMs;
  }

  private clearPreparingWaitTimers(): void {
    for (const entry of this.preparingWait.values()) {
      if (entry.timerId !== null) {
        globalThis.clearTimeout(entry.timerId);
        entry.timerId = null;
      }
    }
    this.preparingWait.clear();
  }

  resetBatch(): void {
    this.batchId += 1;
    const prev = this.batchController;
    this.batchController = null;
    this.priorityQueue.clear();
    this.visibilityQueue.clear();
    this.inFlight.clear();
    this.clearPreparingWaitTimers();
    this.preparingHistory.clear();
    prev?.abort();
  }

  private isQueuedEntryEligible(
    key: string,
    file: FileEntry,
    reason: FileFetchReason,
  ): boolean {
    if (reason === 'visibility' && !this.visibleKeys.has(key)) {
      return false;
    }
    return this.callbacks.isEligible(key, file, reason);
  }

  private cancelPreparingRetry(
    snapshot: Snapshot | null,
    key: string,
    file: FileEntry,
    reason: 'cooldown' | 'ineligible',
  ): void {
    const hadPreparing = this.preparingHistory.delete(key);
    if (hadPreparing && snapshot) {
      this.callbacks.onPreparingCancelled?.(snapshot, file, reason);
    }
  }

  private exhaustIfPastPreparingDeadline(
    snapshot: Snapshot,
    key: string,
    file: FileEntry,
  ): boolean {
    const history = this.preparingHistory.get(key);
    if (!history) {
      return false;
    }
    if (Date.now() < history.startedAtMs + this.preparingMaxWaitMs) {
      return false;
    }
    this.preparingHistory.delete(key);
    this.callbacks.onPreparingExhausted?.(snapshot, file, history.lastError);
    return true;
  }

  private schedulePreparingWait(
    snapshot: Snapshot,
    key: string,
    file: FileEntry,
    reason: FileFetchReason,
    readyAtMs: number,
    capturedBatchId: number,
  ): void {
    const delayMs = Math.max(0, readyAtMs - Date.now());
    const entry: PreparingWaitEntry = {
      file,
      reason,
      readyAtMs,
      timerId: null,
    };
    this.preparingWait.set(key, entry);
    entry.timerId = globalThis.setTimeout(() => {
      if (this.batchId !== capturedBatchId || this.snapshot !== snapshot) {
        return;
      }
      const current = this.preparingWait.get(key);
      if (!current) {
        return;
      }
      this.preparingWait.delete(key);
      if (!this.callbacks.canDispatch()) {
        if (current.reason === 'priority') {
          const hadPreparing = this.preparingHistory.delete(key);
          this.priorityQueue.set(key, {
            file: current.file,
            readyAtMs: current.readyAtMs,
          });
          if (hadPreparing) {
            this.callbacks.onPreparingCancelled?.(snapshot, current.file, 'cooldown');
          }
        } else {
          this.cancelPreparingRetry(snapshot, key, current.file, 'cooldown');
        }
        return;
      }
      if (!this.isQueuedEntryEligible(key, current.file, current.reason)) {
        this.cancelPreparingRetry(snapshot, key, current.file, 'ineligible');
        return;
      }
      if (this.exhaustIfPastPreparingDeadline(snapshot, key, current.file)) {
        return;
      }
      if (current.reason === 'priority') {
        this.priorityQueue.set(key, { file: current.file });
      } else {
        this.visibilityQueue.set(key, current.file);
      }
      this.drain();
    }, delayMs);
  }

  /**
   * Aborts in-flight fetches for a file rate-limit cooldown. Queued priority requests come
   * from explicit user actions (Retry, Load diff, expand, tree jump), so they stay queued and
   * dispatch first once the cooldown releases. Queued visibility work is dropped and rebuilt
   * from the visible set then; reads aborted here fail and wait for their own Retry.
   */
  abortForCooldown(): void {
    this.batchId += 1;
    const snapshot = this.snapshot;
    const prev = this.batchController;
    const waitingEntries = Array.from(this.preparingWait.entries());
    const queuedVisibility = Array.from(this.visibilityQueue.entries());
    const queuedPriority = Array.from(this.priorityQueue.entries());
    const abortedInFlightKeys = Array.from(this.inFlight.keys());
    this.batchController = null;
    this.visibilityQueue.clear();
    this.inFlight.clear();
    this.clearPreparingWaitTimers();
    for (const key of abortedInFlightKeys) {
      this.preparingHistory.delete(key);
    }
    for (const [key, entry] of waitingEntries) {
      if (entry.reason === 'priority') {
        const hadPreparing = this.preparingHistory.delete(key);
        this.priorityQueue.set(key, {
          file: entry.file,
          readyAtMs: entry.readyAtMs,
        });
        if (hadPreparing && snapshot) {
          this.callbacks.onPreparingCancelled?.(snapshot, entry.file, 'cooldown');
        }
      } else {
        this.cancelPreparingRetry(snapshot, key, entry.file, 'cooldown');
      }
    }
    for (const [key, file] of queuedVisibility) {
      this.cancelPreparingRetry(snapshot, key, file, 'cooldown');
    }
    for (const [key, entry] of queuedPriority) {
      this.cancelPreparingRetry(snapshot, key, entry.file, 'cooldown');
    }
    prev?.abort();
  }

  detachSnapshot(): void {
    this.resetBatch();
    this.snapshot = null;
    this.filesByKey.clear();
    this.fileOrder = [];
  }

  clearVisibleKeys(): void {
    this.visibleKeys.clear();
    const queued = Array.from(this.visibilityQueue.entries());
    this.visibilityQueue.clear();
    for (const [key, file] of queued) {
      this.cancelPreparingRetry(this.snapshot, key, file, 'ineligible');
    }
  }

  setComparisonContext(comparison: { snapshot: Snapshot; files: FileEntry[] } | null): void {
    if (!comparison) {
      this.resetBatch();
      this.snapshot = null;
      this.filesByKey.clear();
      this.fileOrder = [];
      this.visibleKeys.clear();
      return;
    }

    if (this.snapshot !== comparison.snapshot) {
      this.resetBatch();
      this.snapshot = comparison.snapshot;
      this.filesByKey.clear();
      this.fileOrder = [];
      for (const file of comparison.files) {
        const key = fileKey(file);
        this.filesByKey.set(key, file);
        this.fileOrder.push(key);
      }
      for (const key of Array.from(this.visibleKeys)) {
        if (!this.filesByKey.has(key)) {
          this.visibleKeys.delete(key);
        }
      }
    }

    this.syncEligibleVisible();
  }

  updateVisibility(changes: ReadonlyArray<{ key: string; visible: boolean }>): void {
    for (const { key, visible } of changes) {
      if (visible) {
        this.visibleKeys.add(key);
        const file = this.filesByKey.get(key);
        if (
          file &&
          !this.inFlight.has(key) &&
          !this.preparingWait.has(key) &&
          !this.priorityQueue.has(key) &&
          !this.visibilityQueue.has(key) &&
          this.callbacks.isEligible(key, file, 'visibility')
        ) {
          this.visibilityQueue.set(key, file);
        }
      } else {
        this.visibleKeys.delete(key);
        const queued = this.visibilityQueue.get(key);
        if (queued) {
          this.visibilityQueue.delete(key);
          this.cancelPreparingRetry(this.snapshot, key, queued, 'ineligible');
        }
      }
    }
    this.drain();
  }

  enqueuePriority(snapshot: Snapshot, file: FileEntry): void {
    if (!this.snapshot || this.snapshot !== snapshot) {
      return;
    }
    if (!this.callbacks.canDispatch()) {
      return;
    }
    const key = fileKey(file);
    const waiting = this.preparingWait.get(key);
    if (waiting) {
      waiting.reason = 'priority';
      return;
    }
    if (this.inFlight.has(key)) {
      if (this.inFlight.get(key) === 'visibility') {
        this.inFlight.set(key, 'priority');
      }
      return;
    }
    if (this.priorityQueue.has(key)) {
      this.drain();
      return;
    }
    if (!this.callbacks.isEligible(key, file, 'priority')) {
      return;
    }
    this.visibilityQueue.delete(key);
    this.priorityQueue.set(key, { file });
    this.drain();
  }

  syncEligibleVisible(): void {
    if (!this.snapshot || !this.callbacks.canDispatch()) {
      return;
    }

    for (const [key, file] of Array.from(this.visibilityQueue.entries())) {
      if (!this.visibleKeys.has(key) || !this.callbacks.isEligible(key, file, 'visibility')) {
        this.visibilityQueue.delete(key);
        this.cancelPreparingRetry(this.snapshot, key, file, 'ineligible');
      }
    }

    for (const key of this.fileOrder) {
      if (
        !this.visibleKeys.has(key) ||
        this.inFlight.has(key) ||
        this.preparingWait.has(key) ||
        this.priorityQueue.has(key) ||
        this.visibilityQueue.has(key)
      ) {
        continue;
      }
      const file = this.filesByKey.get(key);
      if (file && this.callbacks.isEligible(key, file, 'visibility')) {
        this.visibilityQueue.set(key, file);
      }
    }

    this.drain();
  }

  private ensureBatchController(): AbortController | null {
    if (!this.callbacks.canDispatch()) {
      return null;
    }
    if (!this.batchController || this.batchController.signal.aborted) {
      const controller = new AbortController();
      this.batchController = controller;
    }
    return this.batchController;
  }

  private takeNext(): {
    key: string;
    file: FileEntry;
    reason: FileFetchReason;
    readyAtMs?: number;
  } | null {
    const nextPriority = this.priorityQueue.entries().next();
    if (!nextPriority.done) {
      const [key, entry] = nextPriority.value;
      this.priorityQueue.delete(key);
      return { key, file: entry.file, reason: 'priority', readyAtMs: entry.readyAtMs };
    }
    const nextVisible = this.visibilityQueue.entries().next();
    if (!nextVisible.done) {
      const [key, file] = nextVisible.value;
      this.visibilityQueue.delete(key);
      return { key, file, reason: 'visibility' };
    }
    return null;
  }

  private drain(): void {
    if (!this.snapshot || !this.callbacks.canDispatch()) {
      return;
    }
    const snapshot = this.snapshot;
    if (this.priorityQueue.size === 0 && this.visibilityQueue.size === 0) {
      return;
    }
    const controller = this.ensureBatchController();
    if (!controller) {
      return;
    }

    while (this.inFlight.size < this.maxConcurrent) {
      if (!this.callbacks.canDispatch() || this.batchController !== controller || controller.signal.aborted) {
        break;
      }
      const next = this.takeNext();
      if (!next) {
        break;
      }
      if (!this.isQueuedEntryEligible(next.key, next.file, next.reason)) {
        this.cancelPreparingRetry(snapshot, next.key, next.file, 'ineligible');
        continue;
      }
      if (this.exhaustIfPastPreparingDeadline(snapshot, next.key, next.file)) {
        continue;
      }
      if (next.readyAtMs !== undefined && next.readyAtMs > Date.now()) {
        this.schedulePreparingWait(
          snapshot,
          next.key,
          next.file,
          next.reason,
          next.readyAtMs,
          this.batchId,
        );
        continue;
      }
      const { key, file, reason } = next;
      const capturedBatchId = this.batchId;
      const history = this.preparingHistory.get(key);
      const startedAtMs = history?.startedAtMs ?? Date.now();
      const attemptCount = history?.attempts ?? 0;
      this.inFlight.set(key, reason);
      void this.runFetchAttempt(
        snapshot,
        file,
        key,
        reason,
        controller.signal,
        capturedBatchId,
        startedAtMs,
        attemptCount,
      );
    }
  }

  private async runFetchAttempt(
    snapshot: Snapshot,
    file: FileEntry,
    key: string,
    reason: FileFetchReason,
    signal: AbortSignal,
    capturedBatchId: number,
    startedAtMs: number,
    attemptCount: number,
  ): Promise<void> {
    let outcome: FileFetchOutcome | void;
    try {
      outcome = await this.callbacks.startFetch(snapshot, file, signal);
    } catch {
      if (this.batchId === capturedBatchId) {
        this.inFlight.delete(key);
        this.preparingHistory.delete(key);
        this.drain();
      }
      return;
    }

    const effectiveReason =
      (this.batchId === capturedBatchId ? this.inFlight.get(key) : undefined) ?? reason;
    if (this.batchId === capturedBatchId) {
      this.inFlight.delete(key);
    }
    if (this.batchId !== capturedBatchId || this.snapshot !== snapshot) {
      return;
    }

    if (outcome && outcome.status === 'preparing') {
      const now = Date.now();
      const remainingMs = startedAtMs + this.preparingMaxWaitMs - now;
      const delayMs = computePreparingDelayMs(outcome.error, attemptCount, remainingMs);
      if (delayMs === null) {
        this.preparingHistory.delete(key);
        this.callbacks.onPreparingExhausted?.(snapshot, file, outcome.error);
        this.drain();
        return;
      }
      this.preparingHistory.set(key, {
        startedAtMs,
        attempts: attemptCount + 1,
        lastError: outcome.error,
      });
      this.schedulePreparingWait(
        snapshot,
        key,
        file,
        effectiveReason,
        now + delayMs,
        capturedBatchId,
      );
      this.drain();
      return;
    }

    this.preparingHistory.delete(key);
    this.drain();
  }
}
