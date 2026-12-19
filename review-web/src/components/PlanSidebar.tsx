// SPDX-License-Identifier: MIT OR Apache-2.0

import { useEffect, useMemo, useState } from 'react';
import type { AttachmentView, PlanItemView } from '../types.ts';
import { formatByteSize, shortCidLabel } from '../lib/planUtils.ts';

interface PlanSidebarProps {
  items: PlanItemView[];
  attachments: AttachmentView[];
  htmlAttachmentUrls?: ReadonlyMap<string, string>;
  commentCounts: Map<string, number>;
  selectedUrl: string | null;
  sidebarOpen: boolean;
  onSelectTarget: (url: string, options?: { focusCard?: boolean }) => void;
  onCloseMobile: (options?: { restoreFocus?: boolean }) => void;
}

export function PlanSidebar({
  items,
  attachments,
  htmlAttachmentUrls,
  commentCounts,
  selectedUrl,
  sidebarOpen,
  onSelectTarget,
  onCloseMobile,
}: PlanSidebarProps) {
  const [filter, setFilter] = useState('');

  useEffect(() => {
    if (!sidebarOpen) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        onCloseMobile({ restoreFocus: true });
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [sidebarOpen, onCloseMobile]);

  const query = filter.trim().toLowerCase();

  const { planItems, taskItems, noteItems, filteredAttachments } = useMemo(() => {
    const matchesItem = (item: PlanItemView) => {
      if (!query) return true;
      return (
        item.title.toLowerCase().includes(query) || item.url.toLowerCase().includes(query)
      );
    };
    const matchesAttachment = (att: AttachmentView) => {
      if (!query) return true;
      return (
        att.url.toLowerCase().includes(query) ||
        (att.mime_type ?? '').toLowerCase().includes(query) ||
        shortCidLabel(att.url).toLowerCase().includes(query)
      );
    };
    return {
      planItems: items.filter((item) => item.kind === 'index' && matchesItem(item)),
      taskItems: items.filter((item) => item.kind === 'task' && matchesItem(item)),
      noteItems: items.filter((item) => item.kind === 'note' && matchesItem(item)),
      filteredAttachments: attachments.filter(matchesAttachment),
    };
  }, [items, attachments, query]);

  const totalCount = items.length + attachments.length;
  const visibleCount =
    planItems.length + taskItems.length + noteItems.length + filteredAttachments.length;

  const renderItemGroup = (heading: string, groupItems: PlanItemView[]) => {
    if (groupItems.length === 0) return null;
    return (
      <section className="rv-plan-sidebar-group" aria-label={heading}>
        <h3 className="rv-plan-sidebar-heading">{heading}</h3>
        <ul className="rv-tree-ul">
          {groupItems.map((item) => {
            const count = commentCounts.get(item.url) ?? 0;
            const isSelected = selectedUrl === item.url;
            return (
              <li key={item.url}>
                <button
                  type="button"
                  className={isSelected ? 'rv-file-item is-selected' : 'rv-file-item'}
                  aria-current={isSelected ? 'location' : undefined}
                  onClick={() => {
                    onSelectTarget(item.url, { focusCard: sidebarOpen });
                    if (sidebarOpen) {
                      onCloseMobile({ restoreFocus: false });
                    }
                  }}
                >
                  <span className="rv-file-item-path" title={item.url}>
                    {item.title || shortCidLabel(item.url)}
                  </span>
                  <span className="rv-file-item-meta">
                    {count > 0 && (
                      <span className="rv-count-pill">
                        {count}
                        <span className="rv-sr-only">
                          {count === 1 ? ' comment' : ' comments'}
                        </span>
                      </span>
                    )}
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      </section>
    );
  };

  return (
    <aside
      id="rv-plan-sidebar"
      className={sidebarOpen ? 'rv-sidebar is-open' : 'rv-sidebar'}
      aria-label="Plan contents"
    >
      <div className="rv-sidebar-header">
        <div className="rv-sidebar-title-row">
          <h2 className="rv-sidebar-title">Contents ({totalCount})</h2>
          <button
            type="button"
            className="rv-btn rv-btn-ghost rv-mobile-only"
            onClick={() => onCloseMobile({ restoreFocus: true })}
            aria-label="Close plan items sidebar"
          >
            Close
          </button>
        </div>

        <label className="rv-sr-only" htmlFor="rv-plan-filter">
          Filter plan items
        </label>
        <input
          id="rv-plan-filter"
          type="search"
          className="rv-input rv-input-sm"
          placeholder="Filter items..."
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
        />
      </div>

      <nav className="rv-file-list" aria-label="Plan items navigation">
        {visibleCount === 0 ? (
          <p className="rv-empty-note">No items match current filter.</p>
        ) : (
          <>
            {renderItemGroup('Plan', planItems)}
            {renderItemGroup('Tasks', taskItems)}
            {renderItemGroup('Notes', noteItems)}
            {filteredAttachments.length > 0 && (
              <section className="rv-plan-sidebar-group" aria-label="Attachments">
                <h3 className="rv-plan-sidebar-heading">Attachments</h3>
                <ul className="rv-tree-ul">
                  {filteredAttachments.map((att) => {
                    const count = commentCounts.get(att.url) ?? 0;
                    const isSelected = selectedUrl === att.url;
                    const label = shortCidLabel(att.url);
                    const htmlHref = htmlAttachmentUrls?.get(att.url);
                    const titleText = `${att.url} (${att.mime_type ?? 'unknown'}, ${formatByteSize(att.size)})`;
                    const content = (
                      <>
                        <span className="rv-file-item-path" title={titleText}>
                          {label}
                        </span>
                        <span className="rv-file-item-meta">
                          {htmlHref && <span className="rv-sr-only"> (opens in new tab)</span>}
                          {count > 0 && (
                            <span className="rv-count-pill">
                              {count}
                              <span className="rv-sr-only">
                                {count === 1 ? ' comment' : ' comments'}
                              </span>
                            </span>
                          )}
                        </span>
                      </>
                    );
                    return (
                      <li key={att.url}>
                        {htmlHref ? (
                          <a
                            href={htmlHref}
                            target="_blank"
                            rel="noopener noreferrer"
                            className={isSelected ? 'rv-file-item is-selected' : 'rv-file-item'}
                            aria-current={isSelected ? 'location' : undefined}
                            onClick={() => {
                              if (sidebarOpen) {
                                onCloseMobile({ restoreFocus: false });
                              }
                            }}
                          >
                            {content}
                          </a>
                        ) : (
                          <button
                            type="button"
                            className={isSelected ? 'rv-file-item is-selected' : 'rv-file-item'}
                            aria-current={isSelected ? 'location' : undefined}
                            onClick={() => {
                              onSelectTarget(att.url, { focusCard: sidebarOpen });
                              if (sidebarOpen) {
                                onCloseMobile({ restoreFocus: false });
                              }
                            }}
                          >
                            {content}
                          </button>
                        )}
                      </li>
                    );
                  })}
                </ul>
              </section>
            )}
          </>
        )}
      </nav>
    </aside>
  );
}
