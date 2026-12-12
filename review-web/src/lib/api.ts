// SPDX-License-Identifier: MIT OR Apache-2.0

import type {
  ApiErrorBody,
  ComparisonWithReview,
  FileContent,
  FileEntry,
  LineSelection,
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

export class ReviewApiClient {
  private readonly apiBase: string;
  private readonly publicBase: string;
  private csrfToken: string | null = null;

  constructor(config: RuntimeConfig) {
    this.publicBase = config.public_base;
    this.apiBase = config.api_base;
  }

  setCsrfToken(token: string | null): void {
    this.csrfToken = token;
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
      this.csrfToken = null;
      return null;
    }
    if (!response.ok) {
      return parseErrorResponse(response);
    }
    const session = (await response.json()) as SessionInfo;
    this.csrfToken = session.csrf_token;
    return session;
  }

  async logout(): Promise<void> {
    const response = await this.send('POST', this.rootUrl('auth/logout'));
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
    this.csrfToken = null;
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
    return this.requestJson<ComparisonWithReview>('GET', url.toString(), undefined, signal);
  }

  async reopenSnapshot(
    snapshot: Snapshot,
    signal?: AbortSignal,
  ): Promise<{ snapshot: Snapshot; target: ReviewTarget; files: FileEntry[] }> {
    return this.requestJson('POST', this.apiUrl('snapshot'), snapshot, signal);
  }

  async openReview(snapshot: Snapshot, signal?: AbortSignal): Promise<ReviewVersion> {
    return this.requestJson('POST', this.apiUrl('reviews/open'), snapshot, signal);
  }

  async getFile(
    snapshot: Snapshot,
    file: FileEntry,
    signal?: AbortSignal,
  ): Promise<FileContent> {
    return this.requestJson('POST', this.apiUrl('file'), { snapshot, file }, signal);
  }

  async getReview(target: ReviewTarget, signal?: AbortSignal): Promise<ReviewVersion> {
    return this.requestJson('GET', this.reviewUrl(target), undefined, signal);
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
    signal?: AbortSignal,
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
      signal,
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
    signal?: AbortSignal,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'PATCH',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}`),
      payload,
      signal,
    );
  }

  async deleteComment(
    target: ReviewTarget,
    commentId: string,
    payload: {
      generation: string;
      content_version: number;
    },
    signal?: AbortSignal,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'DELETE',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}`),
      payload,
      signal,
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
    signal?: AbortSignal,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'POST',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}/replies`),
      payload,
      signal,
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
    signal?: AbortSignal,
  ): Promise<ReviewVersion> {
    return this.requestJson(
      'PUT',
      this.reviewUrl(target, `/comments/${encodeURIComponent(commentId)}/completed`),
      payload,
      signal,
    );
  }

  async submitReview(
    target: ReviewTarget,
    payload: {
      generation: string;
      expected_revision: number;
      selected: { id: string; content_version: number }[];
    },
    signal?: AbortSignal,
  ): Promise<ReviewVersion> {
    return this.requestJson('POST', this.reviewUrl(target, '/submit'), payload, signal);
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
      signal,
    );
  }

  async putViewed(
    target: ReviewTarget,
    payload: {
      generation: string;
      expected_revision: number;
      file: ViewedFile;
    },
    signal?: AbortSignal,
  ): Promise<ViewedVersion> {
    return this.requestJson('PUT', this.reviewUrl(target, '/viewed'), payload, signal);
  }

  eventsUrl(target: ReviewTarget, generation: string): string {
    return this.reviewUrl(target, '/events', { generation });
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
    signal?: AbortSignal,
  ): Promise<T> {
    const response = await this.send(method, url, body, signal);
    if (!response.ok || isRedirectResponse(response)) {
      return parseErrorResponse(response);
    }
    return (await response.json()) as T;
  }

  private async send(
    method: string,
    url: string,
    body?: unknown,
    signal?: AbortSignal,
  ): Promise<Response> {
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (method !== 'GET' && method !== 'HEAD') {
      if (this.csrfToken) {
        headers['X-CSRF-Token'] = this.csrfToken;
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
      signal,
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
