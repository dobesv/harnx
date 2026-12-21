// SPDX-License-Identifier: MIT OR Apache-2.0

// Local mode (`auth_required: false`): no sign-in or sign-out, the session waits out the
// server's startup `initializing` answer, and token failures get an actionable card.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App.tsx';

const session = {
  actor: { github_user_id: 99, login: 'service-owner' },
  csrf_token: 'csrf-local',
  expires_at: '2030-01-01T00:00:00Z',
};

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const initializing = () =>
  json({ error: 'initializing', message: 'checking the GitHub token; retry shortly' }, 503);
const tokenUnavailable = () =>
  json(
    {
      error: 'github_token_unavailable',
      message: 'GitHub token unavailable; point HARNX_REVIEW_GITHUB_TOKEN_FILE at a token file',
    },
    503,
  );

/** Serves local-mode config and answers session requests from `sessions` in order. */
function stubServer(sessions: (() => Response | Promise<Response>)[]): {
  sessionCalls: () => number;
} {
  let calls = 0;
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/api/config')) {
        return json({
          public_base: 'http://localhost/',
          api_base: 'http://localhost/api/',
          auth_required: false,
        });
      }
      if (url.endsWith('/api/auth/session')) {
        const next = sessions[Math.min(calls, sessions.length - 1)];
        calls += 1;
        return next();
      }
      return json({ error: 'unexpected', message: url }, 500);
    }),
  );
  return { sessionCalls: () => calls };
}

describe('local mode (auth_required: false)', () => {
  beforeEach(() => {
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(null, '', '/');
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('retries an initializing session and shows the token owner without sign-in or sign-out', async () => {
    const server = stubServer([initializing, () => json(session)]);
    render(<App />);
    expect(await screen.findByText('@service-owner', {}, { timeout: 3000 })).toBeInTheDocument();
    expect(server.sessionCalls()).toBe(2);
    expect(screen.queryByRole('button', { name: /Sign out/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: /Sign in with GitHub/i })).not.toBeInTheDocument();
    expect(screen.queryByText(/GitHub sign-in required/i)).not.toBeInTheDocument();
  });

  it('shows the token error with a retry action instead of a sign-in prompt', async () => {
    stubServer([tokenUnavailable, () => json(session)]);
    render(<App />);
    expect(
      await screen.findByRole('heading', { name: 'GitHub token check failed' }),
    ).toBeInTheDocument();
    expect(screen.getByText(/HARNX_REVIEW_GITHUB_TOKEN_FILE/)).toBeInTheDocument();
    expect(screen.getByText('github_token_unavailable:')).toBeInTheDocument();
    expect(screen.queryByText(/GitHub sign-in required/i)).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: /Sign in with GitHub/i })).not.toBeInTheDocument();
    // The error is shown once, in the card, not also as a dismissible banner.
    expect(screen.queryByRole('button', { name: 'Dismiss' })).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('@service-owner')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'GitHub token check failed' })).toBeNull();
    expect(screen.queryByRole('button', { name: /Sign out/i })).not.toBeInTheDocument();
  });

  it('disables Retry while the session check is in flight', async () => {
    let release: (response: Response) => void = () => {};
    const held = new Promise<Response>((resolve) => {
      release = resolve;
    });
    const server = stubServer([tokenUnavailable, () => held]);
    render(<App />);
    await userEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    const busy = await screen.findByRole('button', { name: 'Checking…' });
    expect(busy).toBeDisabled();
    await userEvent.click(busy);
    expect(server.sessionCalls()).toBe(2);
    release(json(session));
    expect(await screen.findByText('@service-owner')).toBeInTheDocument();
  });

  it('stops retrying the session after unmount', async () => {
    // Fake timers hold the 250 ms retry until the test advances past it after unmounting.
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const server = stubServer([initializing]);
      const { unmount } = render(<App />);
      // Let the config and first session fetches settle without letting any delay elapse.
      for (let i = 0; i < 100 && server.sessionCalls() === 0; i += 1) {
        await act(() => vi.advanceTimersByTimeAsync(0));
      }
      expect(server.sessionCalls()).toBe(1);
      unmount();
      await vi.advanceTimersByTimeAsync(20_000);
      expect(server.sessionCalls()).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
