// SPDX-License-Identifier: MIT OR Apache-2.0

import { defaultUrlTransform } from 'react-markdown';

/**
 * Splits stored plan item content into 1-based lines matching Rust's
 * `content.split_inclusive('\n')` used by `plan_quote`.
 */
export function splitPlanLines(content: string): string[] {
  if (content.length === 0) {
    return [];
  }
  const lines = content.split('\n');
  if (content.endsWith('\n')) {
    lines.pop();
  }
  return lines;
}

/**
 * Strips leading YAML front matter (`---\n...\n---`) for Rendered Markdown view,
 * leaving content unchanged if no valid front matter block is present.
 */
export function stripFrontMatter(content: string): string {
  const normalized = content.replace(/^\uFEFF/, '');
  const match = normalized.match(/^---\r?\n[\s\S]*?\r?\n---(?:\r?\n|$)/);
  if (match) {
    return normalized.slice(match[0].length);
  }
  if (/^---\r?\n---(?:\r?\n|$)/.test(normalized)) {
    return normalized.replace(/^---\r?\n---(?:\r?\n|$)/, '');
  }
  return content;
}

/**
 * Allows safe `cid:plan:` and `cid:media:` links alongside default safe URL schemes.
 */
export function markdownUrlTransform(value: string): string {
  return /^cid:(?:plan|media):/.test(value) ? value : defaultUrlTransform(value);
}

/**
 * Short display label for a `cid:media:` or `cid:plan:` URL.
 */
export function shortCidLabel(url: string): string {
  if (url.startsWith('cid:media:')) {
    const tail = url.split('/').pop() ?? url;
    if (tail.length > 16) {
      return `cid:media:…/${tail.slice(0, 8)}…${tail.slice(-6)}`;
    }
  }
  if (url.startsWith('cid:plan:')) {
    const parts = url.slice('cid:plan:'.length).split('/');
    if (parts.length === 3) {
      return 'index';
    }
    if (parts.length >= 5) {
      return `${parts[3]}/${parts.slice(4).join('/')}`;
    }
  }
  return url;
}

export function formatByteSize(bytes: number | null): string {
  if (bytes === null) {
    return 'unknown size';
  }
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KiB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}
