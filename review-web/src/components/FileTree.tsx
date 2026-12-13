// SPDX-License-Identifier: MIT OR Apache-2.0

import { useEffect, useMemo, useState } from 'react';
import type { FileEntry, Snapshot, ViewedState } from '../types.ts';
import { fileKey, filePath, matchViewedForFile } from '../lib/reviewState.ts';

interface FileTreeProps {
  files: FileEntry[];
  snapshot: Snapshot | null;
  viewedState: ViewedState | null;
  pendingViewed?: Record<string, { viewed: boolean; collapsed: boolean }>;
  commentCounts: Map<string, number>;
  activeFileKey: string | null;
  sidebarOpen: boolean;
  onSelectFile: (key: string) => void;
  onCloseMobile: () => void;
}

export function FileTree({
  files,
  snapshot,
  viewedState,
  pendingViewed = {},
  commentCounts,
  activeFileKey,
  sidebarOpen,
  onSelectFile,
  onCloseMobile,
}: FileTreeProps) {
  const [filter, setFilter] = useState('');
  const [onlyUnviewed, setOnlyUnviewed] = useState(false);

  useEffect(() => {
    if (!sidebarOpen) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        onCloseMobile();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [sidebarOpen, onCloseMobile]);

  const viewedCount = useMemo(() => {
    let count = 0;
    for (const file of files) {
      const pending = pendingViewed[fileKey(file)];
      const isViewed = pending
        ? pending.viewed
        : matchViewedForFile(viewedState, snapshot, file).viewed;
      if (isViewed) {
        count += 1;
      }
    }
    return count;
  }, [files, viewedState, pendingViewed, snapshot]);

  const filteredFiles = useMemo(() => {
    const query = filter.trim().toLowerCase();
    return files.filter((file) => {
      const pending = pendingViewed[fileKey(file)];
      const isViewed = pending
        ? pending.viewed
        : matchViewedForFile(viewedState, snapshot, file).viewed;
      if (onlyUnviewed && isViewed) {
        return false;
      }
      if (!query) {
        return true;
      }
      const path = filePath(file).toLowerCase();
      const oldPath = (file.old_path ?? '').toLowerCase();
      return path.includes(query) || oldPath.includes(query);
    });
  }, [files, filter, onlyUnviewed, viewedState, pendingViewed, snapshot]);

  return (
    <aside
      id="rv-file-tree-sidebar"
      className={sidebarOpen ? 'rv-sidebar is-open' : 'rv-sidebar'}
      aria-label="Changed files"
    >
      <div className="rv-sidebar-header">
        <div className="rv-sidebar-title-row">
          <h2 className="rv-sidebar-title">
            Files ({files.length})
          </h2>
          <span className="rv-viewed-counter" aria-label={`${viewedCount} of ${files.length} viewed`}>
            {viewedCount}/{files.length} viewed
          </span>
          <button
            type="button"
            className="rv-btn rv-btn-ghost rv-mobile-only"
            onClick={onCloseMobile}
            aria-label="Close changed files sidebar"
          >
            Close
          </button>
        </div>

        <label className="rv-sr-only" htmlFor="rv-file-filter">
          Filter changed files
        </label>
        <input
          id="rv-file-filter"
          type="search"
          className="rv-input rv-input-sm"
          placeholder="Filter files..."
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
        />

        <label className="rv-checkbox-row rv-filter-toggle">
          <input
            type="checkbox"
            checked={onlyUnviewed}
            onChange={(event) => setOnlyUnviewed(event.target.checked)}
          />
          <span>Hide viewed files</span>
        </label>
      </div>

      <nav className="rv-file-list" aria-label="Changed files navigation">
        {filteredFiles.length === 0 ? (
          <p className="rv-empty-note">No files match current filter.</p>
        ) : (
          <ul className="rv-tree-ul">
            {filteredFiles.map((file) => {
              const key = fileKey(file);
              const path = filePath(file);
              const pending = pendingViewed[key];
              const viewed = pending
                ? pending.viewed
                : matchViewedForFile(viewedState, snapshot, file).viewed;
              const count = commentCounts.get(key) ?? 0;
              const isSelected = activeFileKey === key;

              return (
                <li key={key}>
                  <button
                    type="button"
                    className={[
                      'rv-file-item',
                      isSelected ? 'is-selected' : '',
                      viewed ? 'is-viewed' : '',
                    ]
                      .filter(Boolean)
                      .join(' ')}
                    aria-current={isSelected ? 'location' : undefined}
                    onClick={() => {
                      onSelectFile(key);
                      onCloseMobile();
                    }}
                  >
                    <span className={`rv-status-badge rv-status-${statusKind(file.status)}`}>
                      {file.status.slice(0, 1)}
                    </span>
                    <span className="rv-file-item-path" title={path}>
                      {path}
                    </span>
                    <span className="rv-file-item-meta">
                      {count > 0 && (
                        <span className="rv-count-pill" aria-label={`${count} comments`}>
                          {count}
                        </span>
                      )}
                      {viewed && (
                        <span className="rv-viewed-dot" title="Viewed" aria-label="Viewed">
                          ✓
                        </span>
                      )}
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </nav>
    </aside>
  );
}

function statusKind(status: string): string {
  const ch = status.slice(0, 1).toUpperCase();
  if (ch === 'A') return 'added';
  if (ch === 'D') return 'deleted';
  if (ch === 'R' || ch === 'C') return 'renamed';
  return 'modified';
}
