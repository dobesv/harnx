// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Comparison } from '../types.ts';
import { resolvePrAction } from '../lib/prAction.ts';

export type PrActionPlacement = 'header' | 'submit';

export interface PrActionProps {
  comparison: Comparison;
  placement: PrActionPlacement;
}

export function PrAction({ comparison, placement }: PrActionProps) {
  const action = resolvePrAction(comparison);
  if (!action) {
    return null;
  }
  switch (action.kind) {
    case 'pull_request':
      return (
        <a
          className="rv-btn rv-btn-secondary"
          href={action.url}
          target="_blank"
          rel="noopener noreferrer"
        >
          {`PR #${action.number} (${action.state})`}
        </a>
      );
    case 'open':
      return (
        <a
          className={
            placement === 'submit'
              ? 'rv-btn rv-btn-primary'
              : 'rv-btn rv-btn-secondary'
          }
          href={action.url}
          target="_blank"
          rel="noopener noreferrer"
        >
          {placement === 'submit' ? 'Open pull request' : 'Open PR'}
        </a>
      );
    case 'unavailable':
      if (placement === 'submit') {
        return null;
      }
      return (
        <span className="rv-badge rv-badge-muted" title="GitHub PR lookup failed">
          PR status unavailable
        </span>
      );
    case 'branch_moved':
      return (
        <span
          className="rv-badge rv-badge-muted"
          title="Remote branch moved past this pinned commit"
        >
          Branch moved past pin
        </span>
      );
  }
}
