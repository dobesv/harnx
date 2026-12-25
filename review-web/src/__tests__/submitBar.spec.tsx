// SPDX-License-Identifier: MIT OR Apache-2.0

import { cleanup, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PrAction } from '../components/PrAction.tsx';
import { SubmitBar } from '../components/SubmitBar.tsx';
import type {
  BrowserActor,
  Comparison,
  ReviewDoc,
  ReviewTarget,
} from '../types.ts';

const baseSha = 'a'.repeat(40);
const headSha = 'b'.repeat(40);
const mergeBaseSha = 'c'.repeat(40);
const generation = 'd'.repeat(32);

const actor: BrowserActor = {
  github_user_id: 7,
  login: 'alice',
};

const openUrl = 'https://github.com/owner/repo/compare/main...feature%2Fname?expand=1';
const prUrl = 'https://github.com/owner/repo/pull/3712';

function makeComparison(overrides: Partial<Comparison> = {}): Comparison {
  const target: ReviewTarget = overrides.target ?? {
    kind: 'commit',
    repo_id: 42,
    head_sha: headSha,
  };
  return {
    snapshot: {
      repo: {
        id: 42,
        name: { owner: 'owner', name: 'repo' },
        default_branch: 'main',
      },
      source: target.kind === 'commit' ? 'github' : 'local',
      base_sha: baseSha,
      head_sha: headSha,
      merge_base_sha: mergeBaseSha,
      worktree:
        target.kind === 'worktree'
          ? { mapping: target.mapping, fingerprint: target.fingerprint }
          : null,
    },
    target,
    files: [],
    url: `http://localhost/review/owner/repo/compare/${baseSha}...${headSha}?repo_id=42`,
    branches: {
      base: 'main',
      head: 'feature/name',
      remote_head_matches_pin: true,
    },
    pr: {
      pull_request: null,
      open_url: openUrl,
      unavailable: false,
    },
    ...overrides,
  };
}

function makeReview(options: {
  approved?: boolean;
  selected?: { id: string; content_version: number }[];
  target?: ReviewTarget;
  withComment?: boolean;
} = {}): ReviewDoc {
  const target: ReviewTarget = options.target ?? {
    kind: 'commit',
    repo_id: 42,
    head_sha: headSha,
  };
  const comments: ReviewDoc['comments'] = options.withComment
    ? [
        {
          id: '1'.repeat(32),
          author: { kind: 'github', github_user_id: 7, login: 'alice' },
          content_version: 1,
          version: 1,
          body: 'Saved note',
          anchor: { url: 'http://localhost/review/owner/repo/compare/a...b' },
          replies: [],
          completed: false,
          created_at: '2026-12-11T00:00:00Z',
          updated_at: '2026-12-11T00:00:00Z',
        },
      ]
    : [];
  const reviewers: ReviewDoc['reviewers'] =
    options.approved || options.selected
      ? {
          '7': {
            author: { kind: 'github', github_user_id: 7, login: 'alice' },
            selected: options.selected ?? [],
          },
        }
      : {};
  return {
    repository:
      target.kind === 'plan'
        ? null
        : {
            id: 42,
            name: { owner: 'owner', name: 'repo' },
            default_branch: 'main',
          },
    target,
    generation,
    url: 'http://localhost/review/owner/repo/compare/a...b',
    comments,
    reviewers,
    created_at: '2026-12-11T00:00:00Z',
    updated_at: '2026-12-11T00:00:00Z',
  };
}

function renderSubmitBar({
  review,
  target,
  comparison,
  selectedIds = new Set<string>(),
}: {
  review: ReviewDoc;
  target: ReviewTarget | null;
  comparison?: Comparison | null;
  selectedIds?: Set<string>;
}) {
  render(
    <SubmitBar
      review={review}
      reviewRevision={2}
      target={target}
      comparison={comparison}
      actor={actor}
      selectedIds={selectedIds}
      onSelectAllMine={vi.fn()}
      onClearSelection={vi.fn()}
      onSubmit={vi.fn(async () => {})}
      submitBusy={false}
      submitError={null}
      submitConflict={null}
      onDismissConflict={vi.fn()}
    />,
  );
  return screen.getByRole('region', { name: 'Review submission and readiness' });
}

describe('SubmitBar PR action', () => {
  afterEach(() => {
    cleanup();
  });

  it('case 1: shows primary "Open pull request" after a secondary, clickable "Already ready (0)" button', () => {
    const comp = makeComparison();
    const region = renderSubmitBar({
      review: makeReview({ approved: true }),
      target: comp.target,
      comparison: comp,
    });

    const link = within(region).getByRole('link', { name: 'Open pull request' });
    expect(link).toHaveAttribute('href', openUrl);
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(link).toHaveClass('rv-btn', 'rv-btn-primary');

    const controls = region.querySelector('.rv-submit-controls')!;
    const submitBtn = within(region).getByRole('button', { name: 'Already ready (0)' });
    expect(submitBtn).toHaveClass('rv-btn', 'rv-btn-secondary');
    expect(submitBtn).toBeEnabled();
    expect(controls).toContainElement(submitBtn);
    expect(controls).toContainElement(link);
    expect(submitBtn.compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('case 1b: keeps submit button primary when approved locally differs from saved empty approval', () => {
    const comp = makeComparison();
    const region = renderSubmitBar({
      review: makeReview({ approved: true, withComment: true }),
      target: comp.target,
      comparison: comp,
      selectedIds: new Set(['1'.repeat(32)]),
    });

    expect(within(region).getByRole('link', { name: 'Open pull request' })).toBeInTheDocument();
    expect(within(region).getByRole('button', { name: 'Submit feedback (1)' })).toHaveClass(
      'rv-btn',
      'rv-btn-primary',
    );
  });

  it('case 2: hides PR actions when reviewer is not yet ready', () => {
    const comp = makeComparison();
    const region = renderSubmitBar({
      review: makeReview({ approved: false }),
      target: comp.target,
      comparison: comp,
    });

    expect(within(region).queryByRole('link')).not.toBeInTheDocument();
    expect(within(region).queryByText('Branch moved past pin')).not.toBeInTheDocument();
    expect(within(region).queryByText('PR status unavailable')).not.toBeInTheDocument();
  });

  it('case 3: hides PR actions when reviewer is ready with selected comments even if local selection is empty', () => {
    const comp = makeComparison();
    const region = renderSubmitBar({
      review: makeReview({
        withComment: true,
        selected: [{ id: '1'.repeat(32), content_version: 1 }],
      }),
      target: comp.target,
      comparison: comp,
      selectedIds: new Set<string>(),
    });

    expect(within(region).getByText('Ready (1 selected)')).toBeInTheDocument();
    expect(within(region).queryByRole('link')).not.toBeInTheDocument();
    expect(within(region).queryByText('Branch moved past pin')).not.toBeInTheDocument();
  });

  it('case 4: shows secondary "PR #n (state)" link when pull_request is present even if open_url is set', () => {
    const comp = makeComparison({
      pr: {
        pull_request: { number: 3712, state: 'open', url: prUrl },
        open_url: openUrl,
        unavailable: false,
      },
    });
    const region = renderSubmitBar({
      review: makeReview({ approved: true }),
      target: comp.target,
      comparison: comp,
    });

    const link = within(region).getByRole('link', { name: 'PR #3712 (open)' });
    expect(link).toHaveAttribute('href', prUrl);
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(link).toHaveClass('rv-btn', 'rv-btn-secondary');
    expect(within(region).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-secondary',
    );
    expect(within(region).queryByRole('link', { name: 'Open pull request' })).not.toBeInTheDocument();
  });

  it('case 5: shows no link and keeps primary button for plan targets with or without comparison', () => {
    const planTarget: ReviewTarget = {
      kind: 'plan',
      plan_url: 'cid:plan:owner%2Frepo/abc/my-plan',
    };
    const regionNoComp = renderSubmitBar({
      review: makeReview({ approved: true, target: planTarget }),
      target: planTarget,
    });
    expect(within(regionNoComp).queryByRole('link')).not.toBeInTheDocument();
    expect(within(regionNoComp).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-primary',
    );
    cleanup();

    const regionWithComp = renderSubmitBar({
      review: makeReview({ approved: true, target: planTarget }),
      target: planTarget,
      comparison: makeComparison(),
    });
    expect(within(regionWithComp).queryByRole('link')).not.toBeInTheDocument();
    expect(within(regionWithComp).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-primary',
    );
  });

  it('case 6: shows muted "Branch moved past pin" badge when open_url is null and remote head moved', () => {
    const comp = makeComparison({
      branches: {
        base: 'main',
        head: 'feature/name',
        remote_head_matches_pin: false,
      },
      pr: {
        pull_request: null,
        open_url: null,
        unavailable: false,
      },
    });
    const region = renderSubmitBar({
      review: makeReview({ approved: true }),
      target: comp.target,
      comparison: comp,
    });

    const badge = within(region).getByText('Branch moved past pin');
    expect(badge).toHaveClass('rv-badge', 'rv-badge-muted');
    expect(within(region).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-secondary',
    );
    expect(within(region).queryByRole('link')).not.toBeInTheDocument();
  });

  it('case 7a: hides everything and keeps primary button when pr.unavailable is true even if branch moved', () => {
    const comp = makeComparison({
      branches: {
        base: 'main',
        head: 'feature/name',
        remote_head_matches_pin: false,
      },
      pr: {
        pull_request: null,
        open_url: null,
        unavailable: true,
      },
    });
    const region = renderSubmitBar({
      review: makeReview({ approved: true }),
      target: comp.target,
      comparison: comp,
    });

    expect(within(region).queryByText('PR status unavailable')).not.toBeInTheDocument();
    expect(within(region).queryByText('Branch moved past pin')).not.toBeInTheDocument();
    expect(within(region).queryByRole('link')).not.toBeInTheDocument();
    expect(within(region).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-primary',
    );
  });

  it('case 7b: hides everything in submit bar for worktree target even with open_url, pull_request, or unavailable', () => {
    const worktreeTarget: ReviewTarget = {
      kind: 'worktree',
      repo_id: 42,
      mapping: 'local-map',
      head_sha: headSha,
      fingerprint: 'f'.repeat(64),
    };
    const cases: Comparison['pr'][] = [
      { pull_request: null, open_url: openUrl, unavailable: false },
      {
        pull_request: { number: 3712, state: 'open', url: prUrl },
        open_url: null,
        unavailable: false,
      },
      { pull_request: null, open_url: null, unavailable: true },
    ];
    for (const pr of cases) {
      const comp = makeComparison({
        target: worktreeTarget,
        branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: false },
        pr,
      });
      const region = renderSubmitBar({
        review: makeReview({ approved: true, target: worktreeTarget }),
        target: worktreeTarget,
        comparison: comp,
      });

      expect(within(region).queryByRole('link')).not.toBeInTheDocument();
      expect(within(region).queryByText('PR status unavailable')).not.toBeInTheDocument();
      expect(within(region).queryByText('Branch moved past pin')).not.toBeInTheDocument();
      expect(within(region).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
        'rv-btn',
        'rv-btn-primary',
      );
      cleanup();
    }
  });

  it('case 7c: shows "Open pull request" for local_commit with open_url, but no badge when branch moved', () => {
    const localTarget: ReviewTarget = {
      kind: 'local_commit',
      repo_id: 42,
      head_sha: headSha,
    };
    const openComp = makeComparison({
      target: localTarget,
      pr: {
        pull_request: null,
        open_url: openUrl,
        unavailable: false,
      },
    });
    const regionOpen = renderSubmitBar({
      review: makeReview({ approved: true, target: localTarget }),
      target: localTarget,
      comparison: openComp,
    });
    const link = within(regionOpen).getByRole('link', { name: 'Open pull request' });
    expect(link).toHaveAttribute('href', openUrl);
    expect(within(regionOpen).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-secondary',
    );
    cleanup();

    const movedComp = makeComparison({
      target: localTarget,
      branches: {
        base: 'main',
        head: 'feature/name',
        remote_head_matches_pin: false,
      },
      pr: {
        pull_request: null,
        open_url: null,
        unavailable: false,
      },
    });
    const regionMoved = renderSubmitBar({
      review: makeReview({ approved: true, target: localTarget }),
      target: localTarget,
      comparison: movedComp,
    });
    expect(within(regionMoved).queryByRole('link')).not.toBeInTheDocument();
    expect(within(regionMoved).queryByText('Branch moved past pin')).not.toBeInTheDocument();
    expect(within(regionMoved).getByRole('button', { name: 'Already ready (0)' })).toHaveClass(
      'rv-btn',
      'rv-btn-primary',
    );
  });

  it('case 8: keeps header PrAction identical, including labelled worktree PR data and unavailable badge', () => {
    const worktreeTarget: ReviewTarget = {
      kind: 'worktree',
      repo_id: 42,
      mapping: 'local-map',
      head_sha: headSha,
      fingerprint: 'f'.repeat(64),
    };

    const { rerender } = render(
      <PrAction comparison={makeComparison()} placement="header" />,
    );
    const openLink = screen.getByRole('link', { name: 'Open PR' });
    expect(openLink).toHaveClass('rv-btn', 'rv-btn-secondary');
    expect(openLink).toHaveAttribute('href', openUrl);
    expect(openLink).toHaveAttribute('target', '_blank');
    expect(openLink).toHaveAttribute('rel', 'noopener noreferrer');

    rerender(
      <PrAction
        comparison={makeComparison({
          target: worktreeTarget,
          branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: false },
          pr: {
            pull_request: { number: 3712, state: 'open', url: prUrl },
            open_url: null,
            unavailable: false,
          },
        })}
        placement="header"
      />,
    );
    const wtPrLink = screen.getByRole('link', { name: 'PR #3712 (open)' });
    expect(wtPrLink).toHaveClass('rv-btn', 'rv-btn-secondary');
    expect(wtPrLink).toHaveAttribute('href', prUrl);
    expect(wtPrLink).toHaveAttribute('target', '_blank');
    expect(wtPrLink).toHaveAttribute('rel', 'noopener noreferrer');

    rerender(
      <PrAction
        comparison={makeComparison({
          target: worktreeTarget,
          branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: false },
          pr: { pull_request: null, open_url: null, unavailable: true },
        })}
        placement="header"
      />,
    );
    expect(screen.getByText('PR status unavailable')).toHaveClass('rv-badge', 'rv-badge-muted');

    rerender(
      <PrAction
        comparison={makeComparison({
          target: worktreeTarget,
          branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: false },
          pr: { pull_request: null, open_url: null, unavailable: false },
        })}
        placement="header"
      />,
    );
    expect(screen.queryByText('Branch moved past pin')).not.toBeInTheDocument();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();

    rerender(
      <PrAction
        comparison={makeComparison({
          branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: false },
          pr: { pull_request: null, open_url: null, unavailable: true },
        })}
        placement="header"
      />,
    );
    expect(screen.getByText('PR status unavailable')).toHaveClass('rv-badge', 'rv-badge-muted');

    rerender(
      <PrAction
        comparison={makeComparison({
          branches: { base: 'main', head: 'feature/name', remote_head_matches_pin: false },
          pr: { pull_request: null, open_url: null, unavailable: false },
        })}
        placement="header"
      />,
    );
    expect(screen.getByText('Branch moved past pin')).toHaveClass('rv-badge', 'rv-badge-muted');
  });
});
