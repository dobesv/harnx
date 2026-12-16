// SPDX-License-Identifier: MIT OR Apache-2.0

import type { FileEntry, Snapshot } from '../types.ts';
import { fileKey } from './reviewState.ts';

export const FILE_FETCH_CONCURRENCY = 4;
export const FILE_PREFETCH_ROOT_MARGIN = '400px 0px';
export const FILE_FETCH_TIMEOUT_MS = 60_000;

export type FileFetchReason = 'visibility' | 'priority';

export interface FileSchedulerCallbacks {
  canDispatch: () => boolean;
  isEligible: (key: string, file: FileEntry, reason: FileFetchReason) => boolean;
  startFetch: (snapshot: Snapshot, file: FileEntry, signal: AbortSignal) => Promise<void>;
}

export class FileFetchScheduler {
  private readonly maxConcurrent: number;
  private readonly callbacks: FileSchedulerCallbacks;
  private snapshot: Snapshot | null = null;
  private filesByKey: Map<string, FileEntry> = new Map();
  private fileOrder: string[] = [];
  private visibleKeys: Set<string> = new Set();
  private priorityQueue: Map<string, FileEntry> = new Map();
  private visibilityQueue: Map<string, FileEntry> = new Map();
  private inFlight: Set<string> = new Set();
  private batchController: AbortController | null = null;
  private batchId = 0;

  constructor(callbacks: FileSchedulerCallbacks, maxConcurrent = FILE_FETCH_CONCURRENCY) {
    this.callbacks = callbacks;
    this.maxConcurrent = maxConcurrent;
  }

  resetBatch(): void {
    this.batchId += 1;
    const prev = this.batchController;
    this.batchController = null;
    this.priorityQueue.clear();
    this.visibilityQueue.clear();
    this.inFlight.clear();
    prev?.abort();
  }

  /**
   * Aborts in-flight fetches for a file rate-limit cooldown. Queued priority requests come
   * from explicit user actions (Retry, Load diff, expand, tree jump), so they stay queued and
   * dispatch first once the cooldown releases. Queued visibility work is dropped and rebuilt
   * from the visible set then; reads aborted here fail and wait for their own Retry.
   */
  abortForCooldown(): void {
    this.batchId += 1;
    const prev = this.batchController;
    this.batchController = null;
    this.visibilityQueue.clear();
    this.inFlight.clear();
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
    this.visibilityQueue.clear();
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
          !this.priorityQueue.has(key) &&
          !this.visibilityQueue.has(key) &&
          this.callbacks.isEligible(key, file, 'visibility')
        ) {
          this.visibilityQueue.set(key, file);
        }
      } else {
        this.visibleKeys.delete(key);
        this.visibilityQueue.delete(key);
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
    if (this.inFlight.has(key) || this.priorityQueue.has(key)) {
      return;
    }
    if (!this.callbacks.isEligible(key, file, 'priority')) {
      return;
    }
    this.visibilityQueue.delete(key);
    this.priorityQueue.set(key, file);
    this.drain();
  }

  syncEligibleVisible(): void {
    if (!this.snapshot || !this.callbacks.canDispatch()) {
      return;
    }

    for (const [key, file] of Array.from(this.visibilityQueue.entries())) {
      if (!this.visibleKeys.has(key) || !this.callbacks.isEligible(key, file, 'visibility')) {
        this.visibilityQueue.delete(key);
      }
    }

    for (const key of this.fileOrder) {
      if (
        !this.visibleKeys.has(key) ||
        this.inFlight.has(key) ||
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

  private takeNext(): { key: string; file: FileEntry; reason: FileFetchReason } | null {
    const nextPriority = this.priorityQueue.entries().next();
    if (!nextPriority.done) {
      const [key, file] = nextPriority.value;
      this.priorityQueue.delete(key);
      return { key, file, reason: 'priority' };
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
      if (!this.callbacks.isEligible(next.key, next.file, next.reason)) {
        continue;
      }
      const { key, file } = next;
      const capturedBatchId = this.batchId;
      this.inFlight.add(key);
      void this.callbacks
        .startFetch(snapshot, file, controller.signal)
        .finally(() => {
          if (this.batchId === capturedBatchId) {
            this.inFlight.delete(key);
            this.drain();
          }
        });
    }
  }
}
