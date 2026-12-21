// SPDX-License-Identifier: MIT OR Apache-2.0

import '@testing-library/jest-dom/vitest';
import { afterEach, beforeEach } from 'vitest';

if (typeof globalThis.ResizeObserver === 'undefined') {
  class JsdomResizeObserver implements ResizeObserver {
    constructor(callback: ResizeObserverCallback) {
      void callback;
    }

    observe(_target: Element, _options?: ResizeObserverOptions): void {}

    unobserve(_target: Element): void {}

    disconnect(): void {}
  }

  globalThis.ResizeObserver = JsdomResizeObserver;
  if (typeof window !== 'undefined') {
    window.ResizeObserver = JsdomResizeObserver;
  }
}

if (typeof globalThis.IntersectionObserver === 'undefined') {
  const emptyRect = {
    top: 0,
    left: 0,
    right: 0,
    bottom: 0,
    width: 0,
    height: 0,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  } as DOMRectReadOnly;

  class JsdomIntersectionObserver implements IntersectionObserver {
    readonly root: Element | Document | null;
    readonly rootMargin: string;
    readonly scrollMargin = '0px';
    readonly thresholds: ReadonlyArray<number>;
    private readonly callback: IntersectionObserverCallback;
    private readonly observed = new Set<Element>();
    private readonly pending = new Set<Element>();
    private flushScheduled = false;
    private disconnected = false;

    constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
      this.callback = callback;
      this.root = options?.root ?? null;
      this.rootMargin = options?.rootMargin ?? '0px';
      const threshold = options?.threshold ?? 0;
      this.thresholds = Array.isArray(threshold) ? threshold : [threshold];
    }

    observe(target: Element): void {
      if (this.disconnected) return;
      this.observed.add(target);
      this.pending.add(target);
      if (!this.flushScheduled) {
        this.flushScheduled = true;
        queueMicrotask(() => {
          this.flushScheduled = false;
          if (this.disconnected || this.pending.size === 0) {
            this.pending.clear();
            return;
          }
          const targets = Array.from(this.pending);
          this.pending.clear();
          const entries: IntersectionObserverEntry[] = targets
            .filter((el) => this.observed.has(el))
            .map((targetEl) => ({
              time: 0,
              target: targetEl,
              isIntersecting: true,
              intersectionRatio: 1,
              boundingClientRect: emptyRect,
              intersectionRect: emptyRect,
              rootBounds: emptyRect,
            }));
          if (entries.length > 0) {
            this.callback(entries, this);
          }
        });
      }
    }

    unobserve(target: Element): void {
      this.observed.delete(target);
      this.pending.delete(target);
    }

    disconnect(): void {
      this.disconnected = true;
      this.observed.clear();
      this.pending.clear();
    }

    takeRecords(): IntersectionObserverEntry[] {
      return [];
    }
  }

  globalThis.IntersectionObserver = JsdomIntersectionObserver;
  if (typeof window !== 'undefined') {
    window.IntersectionObserver = JsdomIntersectionObserver;
  }
}

let capturedRuntimeErrors: string[] = [];
let restoreErrorCapture: (() => void) | null = null;

function formatConsoleArg(arg: unknown): string {
  if (arg instanceof Error) {
    return `${arg.name}: ${arg.message}`;
  }
  if (typeof arg === 'string') {
    return arg;
  }
  try {
    return JSON.stringify(arg);
  } catch {
    return String(arg);
  }
}

beforeEach(() => {
  capturedRuntimeErrors = [];
  const originalConsoleError = console.error;
  console.error = (...args: unknown[]) => {
    capturedRuntimeErrors.push(`console.error: ${args.map(formatConsoleArg).join(' ')}`);
    originalConsoleError(...args);
  };

  const onWindowError = (event: ErrorEvent) => {
    const detail =
      event.error instanceof Error
        ? `${event.error.name}: ${event.error.message}`
        : event.message || 'Unknown window error';
    capturedRuntimeErrors.push(`window.error: ${detail}`);
  };

  const onUnhandledRejection = (event: PromiseRejectionEvent) => {
    capturedRuntimeErrors.push(`unhandledrejection: ${formatConsoleArg(event.reason)}`);
  };

  if (typeof window !== 'undefined') {
    window.addEventListener('error', onWindowError);
    window.addEventListener('unhandledrejection', onUnhandledRejection);
  }

  restoreErrorCapture = () => {
    console.error = originalConsoleError;
    if (typeof window !== 'undefined') {
      window.removeEventListener('error', onWindowError);
      window.removeEventListener('unhandledrejection', onUnhandledRejection);
    }
  };
});

afterEach(() => {
  restoreErrorCapture?.();
  restoreErrorCapture = null;
  if (capturedRuntimeErrors.length > 0) {
    const summary = capturedRuntimeErrors.join('\n');
    capturedRuntimeErrors = [];
    throw new Error(`Unexpected runtime error(s) during test:\n${summary}`);
  }
});
