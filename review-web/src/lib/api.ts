// SPDX-License-Identifier: MIT OR Apache-2.0

import type {
  ApiErrorBody,
  ComparisonWithReview,
  CreatedReviewVersion,
  FileContent,
  FileEntry,
  LineSelection,
  PlanLines,
  PlanReviewView,
  ReviewTarget,
  ReviewVersion,
  RuntimeConfig,
  SessionInfo,
  Snapshot,
  ViewedFile,
  ViewedVersion,
} from '../types.ts';
import type { CompareRouteParams } from './routes.ts';
import { parseRetryAfterSeconds } from './rateLimit.ts';

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly retryAfterSeconds: number | null;

  constructor(
    status: number,
    code: string,
    message: string,
    retryAfterSeconds: number | null = null,
  ) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

export function isApiError(value: unknown): value is ApiError {
  return value instanceof ApiError;
}

/**
 * Credentials for one non-GET request, taken from the session the caller has
 * accepted. The client keeps no shared CSRF state: a session response that the
 * caller discards (stale epoch, closed effect, different actor) must never
 * change which token a later write sends.
 */
export interface RequestScope {
  csrfToken: string | null;
  signal?: AbortSignal;
}

/**
 * A fresh key for one comment or reply draft. The server answers a repeat of the same key from
 * the same actor with the original result, so a retry after a lost response can't post twice.
 * Uses getRandomValues rather than randomUUID, which needs a secure context.
 */
export function newIdempotencyKey(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

/**
 * Waits between session retries while a local-mode server is still resolving its
 * GitHub identity (503 `initializing`). The server bounds that probe at about
 * ten seconds, so these delays cover it with margin before giving up.
 */
export const SESSION_INITIALIZING_DELAYS_MS: readonly number[] = [
  250, 500, 1000, 2000, 4000, 4000, 4000,
];

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(signal.reason);
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(signal?.reason);
    };
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

export class ReviewApiClient {
  private readonly apiBase: string;
  private readonly publicBase: string;

  constructor(config: RuntimeConfig) {
    this.publicBase = config.public_base;
    this.apiBase = config.api_base;
  }

  getPublicBase(): string {
    return this.publicBase;
  }

  getApiBase(): string {
    return this.apiBase;
  }

  static async loadConfig(): Promise<RuntimeConfig> {
    const url = new URL('api/config', document.baseURI);
    const response = await fetch(url.toString(), {
      credentials: 'same-origin',
      redirect: 'manual',
      headers: { Accept: 'application/json' },
    });
    if (!response.ok || isRedirectResponse(response)) {
      return parseErrorResponse(response);
    }
    return (await response.json()) as RuntimeConfig;
  }

  async getSession(signal?: AbortSignal): Promise<SessionInfo | null> {
    const response = await fetch(this.apiUrl('auth/session'), {
      credentials: 'same-origin',
      redirect: 'manual',
      headers: { Accept: 'application/json' },
      signal,
    });
    if (isRedirectResponse(response)) {
      return parseErrorResponse(response);
    }
    if (response.status === 401) {
      return null;
    }
    if (!response.ok) {
      return parseErrorResponse(response);
    }
    return (await response.json()) as SessionInfo;
  }

  /**
   * Like getSession, but retries with backoff while the server reports
   * `initializing`. Any other error, or `initializing` after the last delay,
   * is thrown unchanged.
   */
  async getSessionWhenReady(
    signal?: AbortSignal,
    delaysMs: readonly number[] = SESSION_INITIALIZING_DELAYS_MS,
  ): Promise<SessionInfo | null> {
    for (let attempt = 0; ; attempt += 1) {
      try {
        return await this.getSession(signal);
      } catch (error) {
        const delay = delaysMs[attempt];
        if (!isApiError(error) || error.code !== 'initializing' || delay === undefined) {
          throw error;
        }
        await sleep(delay, signal);
      }
    }
  }

  async logout(csrfToken: string | null): Promise<void> {
    const response = await this.send('POST', this.rootUrl('auth/logout'), undefined, {
      csrfToken,
    });
    if (isRedirectResponse(response)) {
      throw new ApiError(
        502,
        'logout_redirected',
        'Sign-out request was redirected before reaching the review service.',
      );
    }
    if (!response.ok) {
      return parseErrorResponse(response);
    }
  }

  loginUrl(returnTo: string): string {
    const url = new URL('auth/login', this.publicBase);
    url.searchParams.set('return_to', returnTo);
    return url.toString();
  }

  async compare(
    params: CompareRouteParams,
    signal?: AbortSignal,
  ): Promise<ComparisonWithReview> {
    const url = new URL(this.apiUrl('compare'));
    url.searchParams.set('owner', params.owner);
    url.searchParams.set('repo', params.repo);
    url.searchParams.set('head', params.head);
    if (params.base) {
      url.searchParams.set('base', params.base);
    }
    if (params.repo_id !== undefined) {
      url.searchParams.set('repo_id', String(params.repo_id));
    }
    if (params.merge_base_sha) {
      url.searchParams.set('merge_base_sha', params.merge_base_sha);
    }
    if (params.source) {
      url.searchParams.set('source', params.source);
    }
    if (params.base_label) {
      url.searchParams.set('base_label', params.base_label);
    }
    if (params.head_label) {
      url.searchParams.set('head_label', params.head_label);
    }
    return this.requestJson<ComparisonWithReview>('GET', url.toString(), undefined, { signal });
  }

  async reopenSnapshot(
    snapshot: Snapshot,
    scope: RequestScope,
  ): Promise<{ snapshot: Snapshot; target: ReviewTarget; files: FileEntry[] }> {
    return this.requestJson('POST', this.apiUrl('snapshot'), snapshot, scope);
  }

  async openReview(snapshot: Snapshot, scope: RequestScope): Promise<ReviewVersion> {
    return this.requestJson('POST', this.apiUrl('reviews/open'), snapshot, scope);
  }

  async getFile(
    snapshot: Snapshot,
    file: FileEntry,
    scope: RequestScope,
  ): Promise<FileContent> {
    return this.requestJson('POST', this.apiUrl('file'), { snapshot, file }, scope);
  }

  async getReview(target: ReviewTarget, signal?: AbortSignal): Promise<ReviewVersion> {
    return this.requestJson('GET', this.reviewUrl(target), undefined, { signal });
  }

  async createComment(
    target: ReviewTarget,
    payload: {
      generation: string;
      body: string;
      snapshot: Snapshot;
      file: FileEntry;
      lines: LineSelection | null;
    },
    scope: RequestScope,
    idempotencyKey?: string,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'POST',
      this.reviewUrl(target, '/comments'),
      {
        generation: payload.generation,
        body: payload.body,
        locator: {
          snapshot: payload.snapshot,
          file: payload.file,
        },
        lines: payload.lines,
      },
      scope,
      idempotencyKey,
    );
  }

  async editComment(
    target: ReviewTarget,
    commentId: string,
    payload: {
      generation: string;
      content_version: number;
      body: string;
    },
    scope: RequestScope,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'PATCH',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}`),
      payload,
      scope,
    );
  }

  async deleteComment(
    target: ReviewTarget,
    commentId: string,
    payload: {
      generation: string;
      content_version: number;
    },
    scope: RequestScope,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'DELETE',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}`),
      payload,
      scope,
    );
  }

  async replyComment(
    target: ReviewTarget,
    commentId: string,
    payload: {
      generation: string;
      version: number;
      body: string;
    },
    scope: RequestScope,
    idempotencyKey?: string,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'POST',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}/replies`),
      payload,
      scope,
      idempotencyKey,
    );
  }

  async setCompleted(
    target: ReviewTarget,
    commentId: string,
    payload: {
      generation: string;
      version: number;
      completed: boolean;
    },
    scope: RequestScope,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'PUT',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}/completed`),
      payload,
      scope,
    );
  }

  async submitReview(
    target: ReviewTarget,
    payload: {
      generation: string;
      expected_revision: number;
      selected: { id: string; content_version: number }[];
    },
    scope: RequestScope,
  ): Promise<ReviewVersion> {
    return this.requestJson('POST', this.reviewUrl(target, '/submit'), payload, scope);
  }

  async getViewed(
    target: ReviewTarget,
    generation: string,
    signal?: AbortSignal,
  ): Promise<ViewedVersion> {
    return this.requestJson(
      'GET',
      this.reviewUrl(target, '/viewed', { generation }),
      undefined,
      { signal },
    );
  }

  async putViewed(
    target: ReviewTarget,
    payload: {
      generation: string;
      expected_revision: number;
      file: ViewedFile;
    },
    scope: RequestScope,
  ): Promise<ViewedVersion> {
    return this.requestJson('PUT', this.reviewUrl(target, '/viewed'), payload, scope);
  }

  eventsUrl(target: ReviewTarget, generation: string): string {
    return this.reviewUrl(target, '/events', { generation });
  }

  planAttachmentUrl(planUrl: string, mediaUrl: string): string {
    const url = new URL(`${this.planApiBase(planUrl)}/attachment`);
    url.searchParams.set('url', mediaUrl);
    return url.toString();
  }

  async getPlanReview(planUrl: string, signal?: AbortSignal): Promise<PlanReviewView> {
    return this.requestJson('GET', this.planApiBase(planUrl), undefined, { signal });
  }

  async createPlanComment(
    planUrl: string,
    payload: {
      generation: string;
      body: string;
      item_url: string;
      revision?: number;
      lines?: PlanLines;
    },
    scope: RequestScope,
    idempotencyKey?: string,
  ): Promise<CreatedReviewVersion> {
    const bodyPayload: {
      generation: string;
      body: string;
      item_url: string;
      revision?: number;
      lines?: PlanLines;
    } = {
      generation: payload.generation,
      body: payload.body,
      item_url: payload.item_url,
    };
    if (payload.revision !== undefined) {
      bodyPayload.revision = payload.revision;
    }
    if (payload.lines !== undefined) {
      bodyPayload.lines = payload.lines;
    }
    return this.requestJson(
      'POST',
      `${this.planApiBase(planUrl)}/comments`,
      bodyPayload,
      scope,
      idempotencyKey,
    );
  }

  private planApiBase(planUrl: string): string {
    return this.apiUrl(`plans/${encodeURIComponent(planUrl)}`);
  }

  private apiUrl(path: string): string {
    return new URL(path.replace(/^\/+/, ''), this.apiBase).toString();
  }

  private rootUrl(path: string): string {
    return new URL(path.replace(/^\/+/, ''), this.publicBase).toString();
  }

  private reviewUrl(
    target: ReviewTarget,
    suffix = '',
    extraParams?: Record<string, string>,
  ): string {
    if (target.kind === 'plan') {
      return `${this.planApiBase(target.plan_url)}${suffix}`;
    }
    const url = new URL(
      this.apiUrl(`reviews/${target.repo_id}/${encodeURIComponent(target.head_sha)}${suffix}`),
    );
    if (target.kind === 'worktree') {
      url.searchParams.set('mapping', target.mapping);
      url.searchParams.set('fingerprint', target.fingerprint);
    } else if (target.kind === 'local_commit') {
      url.searchParams.set('source', 'local');
    }
    if (extraParams) {
      for (const [key, value] of Object.entries(extraParams)) {
        url.searchParams.set(key, value);
      }
    }
    return url.toString();
  }

  private async requestJson<T>(
    method: string,
    url: string,
    body?: unknown,
    scope?: Partial<RequestScope>,
    idempotencyKey?: string,
  ): Promise<T> {
    const response = await this.send(method, url, body, scope, idempotencyKey);
    if (!response.ok || isRedirectResponse(response)) {
      return parseErrorResponse(response);
    }
    return (await response.json()) as T;
  }

  private async send(
    method: string,
    url: string,
    body?: unknown,
    scope?: Partial<RequestScope>,
    idempotencyKey?: string,
  ): Promise<Response> {
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (method !== 'GET' && method !== 'HEAD') {
      if (scope?.csrfToken) {
        headers['X-CSRF-Token'] = scope.csrfToken;
      }
      if (idempotencyKey) {
        headers['Idempotency-Key'] = idempotencyKey;
      }
      if (body !== undefined) {
        headers['Content-Type'] = 'application/json';
      }
    }
    return fetch(url, {
      method,
      credentials: 'same-origin',
      redirect: 'manual',
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
      signal: scope?.signal,
    });
  }
}

function isRedirectResponse(response: Response): boolean {
  return response.type === 'opaqueredirect' || (response.status >= 300 && response.status < 400);
}

async function parseErrorResponse(response: Response): Promise<never> {
  if (isRedirectResponse(response)) {
    throw new ApiError(
      401,
      'authentication_required',
      'Authentication redirect encountered; sign in again without discarding editor text.',
    );
  }

  const retryAfterHeader = response.headers.get('retry-after');
  const contentType = response.headers.get('content-type') ?? '';
  if (contentType.includes('application/json')) {
    try {
      const data = (await response.json()) as Partial<ApiErrorBody>;
      if (typeof data.error === 'string' && typeof data.message === 'string') {
        const retryAfterSeconds =
          response.status === 429
            ? parseRetryAfterSeconds(retryAfterHeader, data.retry_after_seconds)
            : null;
        throw new ApiError(response.status, data.error, data.message, retryAfterSeconds);
      }
    } catch (error) {
      if (error instanceof ApiError) {
        throw error;
      }
    }
  }

  if (response.status === 429) {
    throw new ApiError(
      429,
      'github_rate_limited',
      'GitHub rate limit reached; wait before explicitly retrying',
      parseRetryAfterSeconds(retryAfterHeader),
    );
  }

  throw new ApiError(
    response.status || 500,
    response.status === 401 ? 'authentication_required' : 'request_failed',
    `Request failed with status ${response.status || 'network_error'}`,
  );
}
