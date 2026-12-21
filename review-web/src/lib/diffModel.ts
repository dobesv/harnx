// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  parseDiffFromFile,
  processFile,
  type FileContents,
  type FileDiffMetadata,
  type ParseDiffOptions,
} from '@pierre/diffs';
import type { FileContent, FileEntry, Quote } from '../types.ts';
import { filePath } from './reviewState.ts';

const BROWSER_DIFF_TIMEOUT_MS = 100;
const BROWSER_DIFF_MAX_EDIT_LENGTH = 20_000;
const BROWSER_DIFF_MAX_FALLBACK_BYTES = 262_144;

export interface BuiltFileDiff {
  fileDiff: FileDiffMetadata | null;
  diffError: string | null;
}

function buildCacheKey(oldFile: FileContents | null, newFile: FileContents | null): string | undefined {
  const oldKey = oldFile?.cacheKey;
  const newKey = newFile?.cacheKey;
  if (oldKey && newKey) {
    return `diff:${oldKey}:${newKey}`;
  }
  return newKey ?? oldKey ?? undefined;
}

function finalizeParsedDiff(
  parsed: FileDiffMetadata,
  oldFile: FileContents | null,
  newFile: FileContents | null,
  fallbackName: string,
): FileDiffMetadata {
  if (!parsed.name || parsed.name === '/dev/null') {
    parsed.name = fallbackName;
  }
  if (oldFile === null) {
    parsed.type = 'new';
    parsed.prevName = undefined;
  } else if (newFile === null) {
    parsed.type = 'deleted';
    parsed.prevName = undefined;
  }
  return parsed;
}

export function buildFileDiffMetadata(
  file: FileEntry,
  content: FileContent | undefined,
): BuiltFileDiff {
  if (!content || content.placeholder) {
    return { fileDiff: null, diffError: null };
  }
  if (content.old_content === null && content.new_content === null) {
    return { fileDiff: null, diffError: null };
  }

  const path = filePath(file);
  const oldFile: FileContents | null =
    content.old_content !== null
      ? {
          name: file.old_path ?? path,
          contents: content.old_content,
          cacheKey: file.old_id ? `${file.old_id}:${file.old_path ?? ''}` : undefined,
        }
      : null;
  const newFile: FileContents | null =
    content.new_content !== null
      ? {
          name: file.new_path ?? path,
          contents: content.new_content,
          cacheKey: file.new_id ? `${file.new_id}:${file.new_path ?? ''}` : undefined,
        }
      : null;

  const resolvedOld: FileContents = oldFile ?? { name: '/dev/null', contents: '' };
  const resolvedNew: FileContents = newFile ?? { name: '/dev/null', contents: '' };
  const cacheKey = buildCacheKey(oldFile, newFile);

  try {
    if (content.patch !== null && content.patch.trim().length > 0) {
      const parsed = processFile(content.patch, {
        oldFile: resolvedOld,
        newFile: resolvedNew,
        cacheKey,
        isGitDiff: false,
      });
      if (parsed) {
        return {
          fileDiff: finalizeParsedDiff(parsed, oldFile, newFile, path),
          diffError: null,
        };
      }
    }

    // Pure-identical content (e.g., rename-pure or mode-only change) needs no Myers diffing.
    if ((content.old_content ?? '') === (content.new_content ?? '')) {
      const headerPatch = `--- ${resolvedOld.name}\n+++ ${resolvedNew.name}\n`;
      const parsed = processFile(headerPatch, {
        oldFile: resolvedOld,
        newFile: resolvedNew,
        cacheKey,
        isGitDiff: false,
      });
      if (parsed) {
        return {
          fileDiff: finalizeParsedDiff(parsed, oldFile, newFile, path),
          diffError: null,
        };
      }
    }

    const totalBytes =
      (content.old_content?.length ?? 0) + (content.new_content?.length ?? 0);
    if (totalBytes > BROWSER_DIFF_MAX_FALLBACK_BYTES) {
      return {
        fileDiff: null,
        diffError:
          'Diff preview skipped because this file exceeded the browser diff size budget; file comments remain available above.',
      };
    }

    const budgetedOptions = {
      timeout: BROWSER_DIFF_TIMEOUT_MS,
      maxEditLength: BROWSER_DIFF_MAX_EDIT_LENGTH,
    } as ParseDiffOptions;

    return {
      fileDiff: parseDiffFromFile(oldFile, newFile, budgetedOptions, true),
      diffError: null,
    };
  } catch {
    return {
      fileDiff: null,
      diffError:
        'Diff preview exceeded the browser diff budget or could not be parsed; file comments remain available above.',
    };
  }
}

export function isQuoteInVisibleHunks(
  fileDiff: FileDiffMetadata | null,
  quote: Quote | null,
): boolean {
  if (!fileDiff || !quote) {
    return false;
  }
  for (const hunk of fileDiff.hunks) {
    if (quote.side === 'old') {
      if (
        hunk.deletionCount > 0 &&
        quote.end >= hunk.deletionStart &&
        quote.end < hunk.deletionStart + hunk.deletionCount
      ) {
        return true;
      }
    } else if (
      hunk.additionCount > 0 &&
      quote.end >= hunk.additionStart &&
      quote.end < hunk.additionStart + hunk.additionCount
    ) {
      return true;
    }
  }
  return false;
}
