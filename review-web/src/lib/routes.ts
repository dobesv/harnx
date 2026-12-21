// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Snapshot, Source } from '../types.ts';

export interface CompareRouteParams {
  owner: string;
  repo: string;
  base?: string;
  head: string;
  repo_id?: number;
  merge_base_sha?: string;
  source?: Source;
  base_label?: string;
  head_label?: string;
  snapshot?: Snapshot;
}

export type AppRoute =
  | { kind: 'home' }
  | { kind: 'compare'; params: CompareRouteParams }
  | { kind: 'plan'; planUrl: string; token: string | null }
  | { kind: 'invalid'; message: string };

export function basePathname(publicBase: string): string {
  try {
    const url = new URL(publicBase, window.location.origin);
    return url.pathname.endsWith('/') ? url.pathname : `${url.pathname}/`;
  } catch {
    return '/';
  }
}

export function stripBasePrefix(pathname: string, publicBase: string): string {
  const base = basePathname(publicBase);
  const trimmedBase = base.slice(0, -1);
  if (pathname === trimmedBase || pathname === base) {
    return '';
  }
  if (pathname.startsWith(base)) {
    return pathname.slice(base.length);
  }
  return pathname.replace(/^\/+/, '');
}

export function normalizeReturnTo(
  pathname: string,
  search: string,
  publicBase: string,
): string {
  const base = basePathname(publicBase);
  const trimmedBase = base.slice(0, -1);
  const normalizedPath =
    trimmedBase.length > 0 && pathname === trimmedBase ? base : pathname;
  return `${normalizedPath}${search}`;
}

export function parseCompareRoute(
  pathname: string,
  search: string,
  publicBase: string,
): AppRoute {
  const relative = stripBasePrefix(pathname, publicBase).replace(/\/+$/, '');
  if (!relative) {
    return { kind: 'home' };
  }

  const parts = relative.split('/');
  // Don't steal `/{owner}/{repo}/compare/...` when the GitHub owner is named `plans`.
  if (parts[0] === 'plans' && !(parts.length >= 4 && parts[2] === 'compare')) {
    if (parts.length !== 2 || !parts[1]) {
      return {
        kind: 'invalid',
        message: 'Plan URL route must be /plans/<encoded-plan-url>.',
      };
    }
    let decoded: string;
    try {
      decoded = decodeURIComponent(parts[1]);
    } catch {
      return {
        kind: 'invalid',
        message: 'Invalid percent-encoding in plan URL.',
      };
    }
    if (!isValidPlanIndexUrl(decoded)) {
      return {
        kind: 'invalid',
        message: `Invalid plan URL: ${decoded}`,
      };
    }
    // The token in the plan link opens this one plan; the API wants it back on every call.
    const token = new URLSearchParams(search).get('token') || null;
    return { kind: 'plan', planUrl: decoded, token };
  }

  if (parts.length < 4 || parts[2] !== 'compare') {
    return {
      kind: 'invalid',
      message: `Unknown review route: /${relative}`,
    };
  }

  const owner = safeDecode(parts[0]);
  const repo = safeDecode(parts[1]);
  const rawSpec = parts.slice(3).join('/');
  if (!owner || !repo || !rawSpec) {
    return {
      kind: 'invalid',
      message: 'Compare URL must include owner, repository, and comparison refs.',
    };
  }

  const specParts = rawSpec.split('...');
  if (specParts.length > 2) {
    return {
      kind: 'invalid',
      message: 'Compare specification may contain at most one "..." separator.',
    };
  }

  const base =
    specParts.length === 2 && specParts[0].length > 0
      ? safeDecode(specParts[0])
      : undefined;
  const head = safeDecode(specParts.length === 2 ? specParts[1] : specParts[0]);
  if (!head) {
    return {
      kind: 'invalid',
      message: 'Compare URL must specify a head branch, commit SHA, or WORKTREE.',
    };
  }

  const query = new URLSearchParams(search);
  const repoIdRaw = query.get('repo_id');
  const repoId = repoIdRaw && /^\d+$/.test(repoIdRaw) ? Number(repoIdRaw) : undefined;
  const mergeBaseSha = query.get('merge_base_sha') ?? undefined;
  const sourceParam = query.get('source');
  const source: Source | undefined =
    sourceParam === 'local' || sourceParam === 'github' ? sourceParam : undefined;
  const baseLabel = query.get('base_label') ?? undefined;
  const headLabel = query.get('head_label') ?? undefined;

  let snapshot: Snapshot | undefined;
  const snapshotRaw = query.get('snapshot');
  if (snapshotRaw) {
    try {
      const parsed: unknown = JSON.parse(snapshotRaw);
      if (parsed && typeof parsed === 'object') {
        snapshot = parsed as Snapshot;
      }
    } catch {
      return {
        kind: 'invalid',
        message: 'Invalid snapshot query payload in compare URL.',
      };
    }
  }

  return {
    kind: 'compare',
    params: {
      owner,
      repo,
      base,
      head,
      repo_id: repoId,
      merge_base_sha: mergeBaseSha,
      source,
      base_label: baseLabel,
      head_label: headLabel,
      snapshot,
    },
  };
}

export function buildCompareUrl(
  publicBase: string,
  options: {
    owner: string;
    repo: string;
    base?: string;
    head: string;
    source?: Source;
  },
): string {
  const url = new URL(basePathname(publicBase), window.location.origin);
  const spec = options.base
    ? `${encodeURIComponent(options.base)}...${encodeURIComponent(options.head)}`
    : encodeURIComponent(options.head);
  const cleanBase = url.pathname.endsWith('/') ? url.pathname : `${url.pathname}/`;
  url.pathname = `${cleanBase}${encodeURIComponent(options.owner)}/${encodeURIComponent(options.repo)}/compare/${spec}`;
  if (options.source === 'local') {
    url.searchParams.set('source', 'local');
  }
  return `${url.pathname}${url.search}`;
}

export function extractRelativeHref(targetUrl: string, publicBase: string): string {
  try {
    const parsed = new URL(targetUrl, window.location.origin);
    const baseUrl = new URL(publicBase, window.location.origin);
    if (parsed.origin === baseUrl.origin) {
      return `${parsed.pathname}${parsed.search}`;
    }
  } catch {
    // Fall through to returning targetUrl directly
  }
  return targetUrl;
}

export function buildPlanUrl(publicBase: string, planUrl: string): string {
  const url = new URL(basePathname(publicBase), window.location.origin);
  const cleanBase = url.pathname.endsWith('/') ? url.pathname : `${url.pathname}/`;
  url.pathname = `${cleanBase}plans/${encodeURIComponent(planUrl)}`;
  return url.pathname;
}

export function isValidPlanIndexUrl(value: string): boolean {
  if (!value.startsWith('cid:plan:')) {
    return false;
  }
  const rest = value.slice('cid:plan:'.length);
  const segments = rest.split('/');
  return segments.length === 3 && segments.every((segment) => segment.length > 0);
}

function safeDecode(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}
