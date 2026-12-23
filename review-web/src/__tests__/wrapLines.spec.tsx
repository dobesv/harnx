// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import type { FileDiffOptions } from '@pierre/diffs';

vi.mock('@pierre/diffs/react', () => ({
  WorkerPoolContextProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  FileDiff: ({ options }: { options: FileDiffOptions<unknown, unknown> }) => (
    <div data-testid="diff" data-overflow={options.overflow} data-style={options.diffStyle} />
  ),
}));

import App from '../App.tsx';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  ReviewVersion,
  Snapshot,
} from '../types.ts';

const generation = 'd'.repeat(32);
const headSha = 'b'.repeat(40);
const repo = { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' };
const target = { kind: 'commit', repo_id: 42, head_sha: headSha } as const;
const snapshot: Snapshot = {
  repo,
  source: 'github',
  base_sha: 'a'.repeat(40),
  head_sha: headSha,
  merge_base_sha: 'c'.repeat(40),
  worktree: null,
};
const files: FileEntry[] = ['one.txt', 'two.txt'].map((name, index) => ({
  status: 'A',
  old_path: null,
  new_path: name,
  old_id: null,
  new_id: String(index + 1).repeat(40),
  old_mode: null,
  new_mode: '100644',
  additions: 1,
  deletions: 0,
  binary: false,
  large: false,
}));
const review: ReviewVersion = {
  revision: 1,
  review: {
    repository: repo,
    target,
    generation,
    url: 'http://localhost/review/owner/repo/compare/main...feature',
    comments: [],
    reviewers: {},
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
  },
};
const comparison: ComparisonWithReview = {
  snapshot,
  target,
  files,
  url: review.review.url,
  branches: { base: 'main', head: 'feature', remote_head_matches_pin: true },
  pr: { pull_request: null, open_url: null, unavailable: false },
  review,
};

function answer(url: string, init?: RequestInit): unknown {
  if (url.endsWith('/api/config')) {
    return {
      public_base: 'http://localhost/review/',
      api_base: 'http://localhost/review/api/',
      auth_required: true,
    };
  }
  if (url.endsWith('/api/auth/session')) {
    return {
      actor: { github_user_id: 7, login: 'alice' },
      csrf_token: 'csrf',
      expires_at: '2099-01-01T00:00:00Z',
    };
  }
  if (url.includes('/api/compare')) {
    return comparison;
  }
  if (url.endsWith('/api/file')) {
    const { file } = JSON.parse(String(init?.body)) as { file: FileEntry };
    const content: FileContent = {
      file,
      old_content: null,
      new_content: 'text\n',
      patch: null,
      placeholder: null,
    };
    return content;
  }
  if (url.includes('/viewed')) {
    return { revision: 0, viewed: { generation, github_user_id: 7, files: {} } };
  }
  return review;
}

describe('Wrap lines', () => {
  beforeEach(() => {
    vi.stubGlobal(
      'EventSource',
      class {
        addEventListener(): void {}
        close(): void {}
      },
    );
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) =>
        Response.json(answer(String(input), init)),
      ),
    );
    const base = document.querySelector('base') ?? document.createElement('base');
    base.href = 'http://localhost/review/';
    if (!base.parentNode) {
      document.head.appendChild(base);
    }
    window.history.replaceState(null, '', '/review/owner/repo/compare/main...feature');
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it('switches every diff between scrolling and wrapping, and keeps the choice as the view changes', async () => {
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findAllByTestId('diff')).toHaveLength(2);
    const overflows = () => screen.getAllByTestId('diff').map((diff) => diff.dataset.overflow);
    const wrap = screen.getByRole('button', { name: 'Wrap lines', pressed: false });
    expect(overflows()).toEqual(['scroll', 'scroll']);

    wrap.focus();
    await user.keyboard(' ');
    expect(wrap).toHaveAttribute('aria-pressed', 'true');
    expect(overflows()).toEqual(['wrap', 'wrap']);

    await user.click(screen.getByRole('button', { name: 'Unified' }));
    expect(screen.getAllByTestId('diff')[0]).toHaveAttribute('data-style', 'unified');
    expect(overflows()).toEqual(['wrap', 'wrap']);

    await user.click(wrap);
    expect(wrap).toHaveAttribute('aria-pressed', 'false');
    expect(overflows()).toEqual(['scroll', 'scroll']);
  });
});
