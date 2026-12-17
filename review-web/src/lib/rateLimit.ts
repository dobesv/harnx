// SPDX-License-Identifier: MIT OR Apache-2.0

export const MAX_TIMER_SLICE_MS = 2_147_483_647;
export const DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS = 60;
const MAX_FINITE_COOLDOWN_SECONDS = 3_153_600_000; // 100 years; bounds Date/number math without clamping retryAfterSeconds

export interface CooldownSchedule {
  retryAfterSeconds: number;
  untilMs: number;
}

export function parseOptionalRetryAfterSeconds(
  headerValue: string | null | undefined,
  bodyRetryAfterSeconds?: unknown,
): number | null {
  if (
    typeof bodyRetryAfterSeconds === 'number' &&
    Number.isFinite(bodyRetryAfterSeconds) &&
    bodyRetryAfterSeconds >= 0
  ) {
    return Math.max(1, Math.trunc(bodyRetryAfterSeconds));
  }

  const trimmed = headerValue?.trim() ?? '';
  if (/^\d{1,20}$/.test(trimmed)) {
    const parsed = Number(trimmed);
    if (Number.isFinite(parsed) && parsed >= 0) {
      return Math.max(1, Math.trunc(parsed));
    }
  }

  return null;
}

export function parseRetryAfterSeconds(
  headerValue: string | null | undefined,
  bodyRetryAfterSeconds?: unknown,
): number {
  return (
    parseOptionalRetryAfterSeconds(headerValue, bodyRetryAfterSeconds) ??
    DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS
  );
}

export function createCooldownSchedule(
  retryAfterSeconds: number,
  nowMs: number = Date.now(),
): CooldownSchedule {
  const normalizedSeconds =
    Number.isFinite(retryAfterSeconds) && retryAfterSeconds >= 0
      ? Math.max(1, Math.trunc(retryAfterSeconds))
      : DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS;

  if (normalizedSeconds > MAX_FINITE_COOLDOWN_SECONDS || !Number.isSafeInteger(normalizedSeconds)) {
    return {
      retryAfterSeconds: normalizedSeconds,
      untilMs: Number.POSITIVE_INFINITY,
    };
  }

  return {
    retryAfterSeconds: normalizedSeconds,
    untilMs: nowMs + normalizedSeconds * 1000,
  };
}

export function getRemainingCooldownMs(untilMs: number, nowMs: number = Date.now()): number {
  if (untilMs === Number.POSITIVE_INFINITY) {
    return Number.POSITIVE_INFINITY;
  }
  if (!Number.isFinite(untilMs)) {
    return 0;
  }
  return Math.max(0, untilMs - nowMs);
}

export function nextTimerSliceMs(remainingMs: number): number {
  if (remainingMs <= 0) {
    return 0;
  }
  if (!Number.isFinite(remainingMs)) {
    return MAX_TIMER_SLICE_MS;
  }
  return Math.min(remainingMs, MAX_TIMER_SLICE_MS);
}

export function scheduleCooldownExpiry(
  untilMs: number,
  onExpire: () => void,
): () => void {
  let cancelled = false;
  let timerId: number | null = null;

  const scheduleNext = () => {
    if (cancelled) {
      return;
    }
    const remaining = getRemainingCooldownMs(untilMs);
    if (remaining <= 0) {
      onExpire();
      return;
    }
    const slice = nextTimerSliceMs(remaining);
    timerId = window.setTimeout(() => {
      timerId = null;
      scheduleNext();
    }, slice);
  };

  scheduleNext();

  return () => {
    cancelled = true;
    if (timerId !== null) {
      window.clearTimeout(timerId);
      timerId = null;
    }
  };
}

export function formatCooldownDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) {
    return `${DEFAULT_RATE_LIMIT_RETRY_AFTER_SECONDS}s`;
  }
  const rounded = Math.max(1, Math.trunc(seconds));
  if (rounded < 60) {
    return `${rounded}s`;
  }
  if (rounded < 3600) {
    const mins = Math.floor(rounded / 60);
    const rem = rounded % 60;
    return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  }
  if (rounded < 86_400) {
    const hours = Math.floor(rounded / 3600);
    const mins = Math.floor((rounded % 3600) / 60);
    return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  }
  const days = Math.floor(rounded / 86_400);
  return `${days}d`;
}
