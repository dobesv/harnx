// SPDX-License-Identifier: MIT OR Apache-2.0

import { useLayoutEffect, useRef, useState, type Ref } from 'react';
import type {
  BrowserActor,
  Comparison,
  ReviewTarget,
} from '../types.ts';
import { shortSha } from '../lib/reviewState.ts';

export type LiveConnectionState = 'connecting' | 'live' | 'reconnecting' | 'offline';

interface HeaderBarProps {
  actor: BrowserActor | null;
  comparison: Comparison | null;
  target: ReviewTarget | null;
  diffStyle: 'split' | 'unified';
  onDiffStyleChange: (style: 'split' | 'unified') => void;
  wrapLines: boolean;
  onWrapLinesChange: (wrap: boolean) => void;
  liveState: LiveConnectionState;
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  onNavigateHome: () => void;
  /** Omitted when the server has no sign-in (local mode), which hides Sign out. */
  onLogout?: () => void;
  logoutBusy?: boolean;
  loginHref: string | null;
  openLoginInNewTab?: boolean;
  onCopyPermalink: (() => void) | null;
  planUrl?: string | null;
  planTitle?: string | null;
  planHasSidebar?: boolean;
  planItemsButtonRef?: Ref<HTMLButtonElement>;
  onRefreshPlan?: (() => void) | null;
  planRefreshBusy?: boolean;
  planRefreshDisabled?: boolean;
}

export function HeaderBar({
  actor,
  comparison,
  target,
  diffStyle,
  onDiffStyleChange,
  wrapLines,
  onWrapLinesChange,
  liveState,
  sidebarOpen,
  onToggleSidebar,
  onNavigateHome,
  onLogout,
  logoutBusy = false,
  loginHref,
  openLoginInNewTab = false,
  onCopyPermalink,
  planUrl = null,
  planTitle = null,
  planHasSidebar = false,
  planItemsButtonRef,
  onRefreshPlan = null,
  planRefreshBusy = false,
  planRefreshDisabled = false,
}: HeaderBarProps) {
  const [copied, setCopied] = useState(false);
  const headerRef = useRef<HTMLElement | null>(null);

  // Elements that stick below this header need its height, which changes as it wraps.
  useLayoutEffect(() => {
    const header = headerRef.current;
    if (!header) {
      return;
    }
    const root = document.documentElement;
    const observer = new ResizeObserver(() => {
      root.style.setProperty('--rv-header-height', `${header.getBoundingClientRect().height}px`);
    });
    observer.observe(header);
    return () => {
      observer.disconnect();
      root.style.removeProperty('--rv-header-height');
    };
  }, []);

  const handleCopy = () => {
    if (!onCopyPermalink) {
      return;
    }
    onCopyPermalink();
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1800);
  };

  return (
    <header ref={headerRef} className="rv-header">
      <div className="rv-header-left">
        {comparison && (
          <button
            type="button"
            className="rv-btn rv-btn-ghost rv-mobile-only"
            aria-expanded={sidebarOpen}
            aria-controls="rv-file-tree-sidebar"
            aria-label={sidebarOpen ? 'Hide changed files sidebar' : 'Show changed files sidebar'}
            onClick={onToggleSidebar}
          >
            Files
          </button>
        )}
        {!comparison && planUrl && planHasSidebar && (
          <button
            ref={planItemsButtonRef}
            type="button"
            className="rv-btn rv-btn-ghost rv-mobile-only"
            aria-expanded={sidebarOpen}
            aria-controls="rv-plan-sidebar"
            aria-label={sidebarOpen ? 'Hide plan items sidebar' : 'Show plan items sidebar'}
            onClick={onToggleSidebar}
          >
            Items
          </button>
        )}
        <button
          type="button"
          className="rv-brand"
          onClick={onNavigateHome}
          aria-label="Harnx Review home"
        >
          <span className="rv-brand-mark" aria-hidden="true">
            {'</>'}
          </span>
          <span className="rv-brand-text">harnx review</span>
        </button>

        {comparison && (
          <div className="rv-compare-summary" aria-label="Comparison context">
            <span className="rv-repo-name">{`${comparison.snapshot.repo.name.owner}/${comparison.snapshot.repo.name.name}`}</span>
            <span className="rv-ref-pill">
              <span className="rv-ref-label">
                {comparison.branches.base ?? shortSha(comparison.snapshot.base_sha)}
              </span>
              <span className="rv-ref-sep" aria-hidden="true">
                ...
              </span>
              <span className="rv-ref-label">
                {target?.kind === 'worktree'
                  ? 'WORKTREE'
                  : (comparison.branches.head ?? shortSha(comparison.snapshot.head_sha))}
              </span>
            </span>
            <span className="rv-sha-meta" title={`Merge base ${comparison.snapshot.merge_base_sha}`}>
              head {shortSha(comparison.snapshot.head_sha)}
            </span>
            {target?.kind === 'worktree' && (
              <span className="rv-badge rv-badge-warn" title={`Local mapping ${target.mapping}`}>
                Local Worktree
              </span>
            )}
            {target?.kind === 'local_commit' && (
              <span
                className="rv-badge rv-badge-warn"
                title="Local committed snapshot (isolated from pushed GitHub commits)"
              >
                Local Commit
              </span>
            )}
          </div>
        )}

        {!comparison && planUrl && (
          <div className="rv-compare-summary" aria-label="Plan review context">
            <span className="rv-repo-name">{planTitle || 'Plan review'}</span>
            <span className="rv-sha-meta rv-plan-url-meta" title={planUrl}>
              {planUrl}
            </span>
          </div>
        )}
      </div>

      <div className="rv-header-right">
        {!comparison && planUrl && onRefreshPlan && (
          <button
            type="button"
            className="rv-btn rv-btn-secondary"
            disabled={planRefreshBusy || planRefreshDisabled}
            onClick={onRefreshPlan}
          >
            {planRefreshBusy ? 'Refreshing…' : 'Refresh'}
          </button>
        )}
        {comparison && (
          <>
            <PrActionLink comparison={comparison} />

            {onCopyPermalink && (
              <button
                type="button"
                className="rv-btn rv-btn-secondary"
                onClick={handleCopy}
              >
                {copied ? 'Copied URL' : 'Copy pinned URL'}
              </button>
            )}

            <div className="rv-segmented" role="group" aria-label="Diff view mode">
              <button
                type="button"
                className={diffStyle === 'split' ? 'rv-seg-btn is-active' : 'rv-seg-btn'}
                aria-pressed={diffStyle === 'split'}
                onClick={() => onDiffStyleChange('split')}
              >
                Split
              </button>
              <button
                type="button"
                className={diffStyle === 'unified' ? 'rv-seg-btn is-active' : 'rv-seg-btn'}
                aria-pressed={diffStyle === 'unified'}
                onClick={() => onDiffStyleChange('unified')}
              >
                Unified
              </button>
            </div>

            <div className="rv-segmented">
              <button
                type="button"
                className={wrapLines ? 'rv-seg-btn is-active' : 'rv-seg-btn'}
                aria-pressed={wrapLines}
                onClick={() => onWrapLinesChange(!wrapLines)}
              >
                Wrap lines
              </button>
            </div>

            <span
              className={`rv-live-pill rv-live-${liveState}`}
              aria-live="polite"
              title="Live update stream status"
            >
              <span className="rv-live-dot" aria-hidden="true" />
              {liveLabel(liveState)}
            </span>
          </>
        )}

        {actor ? (
          <div className="rv-user-menu">
            <span className="rv-user-login">@{actor.login}</span>
            {onLogout && (
              <button
                type="button"
                className="rv-btn rv-btn-ghost"
                disabled={logoutBusy}
                onClick={onLogout}
              >
                {logoutBusy ? 'Signing out…' : 'Sign out'}
              </button>
            )}
          </div>
        ) : (
          loginHref && (
            <a
              className="rv-btn rv-btn-primary"
              href={loginHref}
              target={openLoginInNewTab ? '_blank' : undefined}
              rel={openLoginInNewTab ? 'noopener noreferrer' : undefined}
            >
              Sign in with GitHub
            </a>
          )
        )}
      </div>
    </header>
  );
}

function PrActionLink({ comparison }: { comparison: Comparison }) {
  const { pr, target } = comparison;
  if (pr.pull_request) {
    return (
      <a
        className="rv-btn rv-btn-secondary"
        href={pr.pull_request.url}
        target="_blank"
        rel="noopener noreferrer"
      >
        {`PR #${pr.pull_request.number} (${pr.pull_request.state})`}
      </a>
    );
  }
  if (pr.open_url) {
    return (
      <a
        className="rv-btn rv-btn-secondary"
        href={pr.open_url}
        target="_blank"
        rel="noopener noreferrer"
      >
        Open PR
      </a>
    );
  }
  if (pr.unavailable) {
    return (
      <span className="rv-badge rv-badge-muted" title="GitHub PR lookup failed">
        PR status unavailable
      </span>
    );
  }
  if (target.kind === 'worktree' || target.kind === 'local_commit') {
    return null;
  }
  if (comparison.branches.head && !comparison.branches.remote_head_matches_pin) {
    return (
      <span
        className="rv-badge rv-badge-muted"
        title="Remote branch moved past this pinned commit"
      >
        Branch moved past pin
      </span>
    );
  }
  return null;
}

function liveLabel(state: LiveConnectionState): string {
  switch (state) {
    case 'live':
      return 'Live';
    case 'connecting':
      return 'Connecting';
    case 'reconnecting':
      return 'Reconnecting';
    case 'offline':
      return 'Disconnected';
  }
}
