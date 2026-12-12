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
