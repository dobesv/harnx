// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Comparison } from '../types.ts';

export type PrActionState =
  | { kind: 'pull_request'; number: number; state: string; url: string }
  | { kind: 'open'; url: string }
  | { kind: 'unavailable' }
  | { kind: 'branch_moved' };

export function resolvePrAction(comparison: Comparison): PrActionState | null {
  const { pr, target, branches } = comparison;
  if (pr.pull_request) {
    return {
      kind: 'pull_request',
      number: pr.pull_request.number,
      state: pr.pull_request.state,
      url: pr.pull_request.url,
    };
  }
  if (pr.open_url) {
    return { kind: 'open', url: pr.open_url };
  }
  if (pr.unavailable) {
    return { kind: 'unavailable' };
  }
  if (target.kind === 'worktree' || target.kind === 'local_commit') {
    return null;
  }
  if (branches.head && !branches.remote_head_matches_pin) {
    return { kind: 'branch_moved' };
  }
  return null;
}
