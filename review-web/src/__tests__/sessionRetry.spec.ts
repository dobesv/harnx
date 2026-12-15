// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError, ReviewApiClient } from '../lib/api.ts';

const config = {
  public_base: 'http://127.0.0.1:8080/',
  api_base: 'http://127.0.0.1:8080/api/',
  auth_required: false,
};

const session = {
  actor: { github_user_id: 99, login: 'service-owner' },
  csrf_token: 'token',
  expires_at: '2030-01-01T00:00:00Z',
};

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

function initializing(): Response {
  return json(503, { error: 'initializing', message: 'Resolving the GitHub token owner.' });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('getSessionWhenReady', () => {
  it('retries while the server is initializing, then returns the session', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(initializing())
      .mockResolvedValueOnce(initializing())
      .mockResolvedValueOnce(json(200, session));
    vi.stubGlobal('fetch', fetchMock);

    const client = new ReviewApiClient(config);
    await expect(client.getSessionWhenReady(undefined, [1, 1, 1])).resolves.toEqual(session);
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });

  it('gives up with the initializing error once the delays run out', async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(initializing()));
    vi.stubGlobal('fetch', fetchMock);

    const client = new ReviewApiClient(config);
    const error = await client.getSessionWhenReady(undefined, [1, 1]).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).code).toBe('initializing');
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });

  it('does not retry other errors', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      json(503, {
        error: 'github_token_unavailable',
        message: 'Set HARNX_REVIEW_GITHUB_TOKEN_FILE and restart.',
      }),
    );
    vi.stubGlobal('fetch', fetchMock);

    const client = new ReviewApiClient(config);
    const error = await client.getSessionWhenReady(undefined, [1, 1]).catch((e: unknown) => e);
    expect((error as ApiError).code).toBe('github_token_unavailable');
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('stops waiting when aborted', async () => {
    vi.stubGlobal('fetch', vi.fn().mockImplementation(() => Promise.resolve(initializing())));
    const controller = new AbortController();
    const client = new ReviewApiClient(config);
    const pending = client.getSessionWhenReady(controller.signal, [60_000]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    controller.abort(new Error('closed'));
    await expect(pending).rejects.toThrow('closed');
  });
});
