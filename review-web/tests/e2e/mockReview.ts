// SPDX-License-Identifier: MIT OR Apache-2.0

// Opens the built UI with its API answered in the browser, for layout checks that need
// `pnpm build` but no harnx-review server.

import fs from 'node:fs';
import path from 'node:path';
import type { Locator, Page } from '@playwright/test';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
  ReviewComment,
  ReviewTarget,
  ReviewVersion,
  Snapshot,
  ViewedFile,
  ViewedVersion,
} from '../../src/types.ts';

const ORIGIN = 'http://localhost:5190';
const BASE = `${ORIGIN}/review/`;
const DIST = path.resolve(import.meta.dirname, '../../dist');
const HEAD_SHA = 'b'.repeat(40);
const GENERATION = 'd'.repeat(32);

const CONTENT_TYPES: Record<string, string> = {
  '.html': 'text/html',
  '.js': 'text/javascript',
  '.css': 'text/css',
};

const repo = { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' };
const target: ReviewTarget = { kind: 'commit', repo_id: repo.id, head_sha: HEAD_SHA };
export const snapshot: Snapshot = {
  repo,
  source: 'github',
  base_sha: 'a'.repeat(40),
  head_sha: HEAD_SHA,
  merge_base_sha: 'c'.repeat(40),
  worktree: null,
};
const review: ReviewVersion = {
  revision: 1,
  review: {
    repository: repo,
    target,
    generation: GENERATION,
    url: `${BASE}owner/repo/compare/main...feature`,
    comments: [],
    reviewers: {},
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
};

/** An added file, or a changed one when it has old text. */
export interface MockFile {
  name: string;
  oldText?: string;
  newText: string;
}

export function fileEntries(mockFiles: MockFile[]): FileEntry[] {
  return mockFiles.map(({ name, oldText, newText }, index) => ({
    status: oldText === undefined ? 'A' : 'M',
    old_path: oldText === undefined ? null : name,
    new_path: name,
    old_id: oldText === undefined ? null : String(index + 1).repeat(40),
    new_id: String.fromCharCode(97 + index).repeat(40),
    old_mode: oldText === undefined ? null : '100644',
    new_mode: '100644',
    additions: newText.split('\n').length - 1,
    deletions: oldText === undefined ? 0 : oldText.split('\n').length - 1,
    binary: false,
    large: false,
  }));
}

/** Answers the next viewed-state write instead of saving it, given the stored state. */
type ViewedWriteAnswer = (stored: ViewedVersion) => { status: number; json: unknown };
let nextViewedWrite: ViewedWriteAnswer | null = null;

export function answerNextViewedWrite(answer: ViewedWriteAnswer): void {
  nextViewedWrite = answer;
}

/** Opens a comparison of `mockFiles` in the built UI, answering its API requests here. */
export async function openMockReview(
  page: Page,
  mockFiles: MockFile[],
  options?: { comments?: ReviewComment[] },
): Promise<void> {
  const activeReview: ReviewVersion = options?.comments
    ? {
        ...review,
        review: {
          ...review.review,
          comments: options.comments,
        },
      }
    : review;
  const comparison: ComparisonWithReview = {
    snapshot,
    target,
    files: fileEntries(mockFiles),
    url: activeReview.review.url,
    branches: { base: 'main', head: 'feature', remote_head_matches_pin: true },
    pr: { pull_request: null, open_url: null, unavailable: false },
    review: activeReview,
  };
  nextViewedWrite = null;
  const viewed: ViewedVersion = {
    revision: 0,
    viewed: { generation: GENERATION, github_user_id: 7, files: {} },
  };

  await page.route(`${ORIGIN}/**`, async (route) => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const relative = pathname.replace(/^\/review\//, '');

    if (!relative.startsWith('api/')) {
      const asset = relative.startsWith('assets/') ? relative : 'index.html';
      let body = fs.readFileSync(path.join(DIST, asset), 'utf8');
      if (asset === 'index.html') {
        body = body.replace('<head>', '<head><base href="/review/">');
      }
      return route.fulfill({ contentType: CONTENT_TYPES[path.extname(asset)], body });
    }
    if (relative === 'api/config') {
      return route.fulfill({
        json: { public_base: BASE, api_base: `${BASE}api/`, auth_required: false },
      });
    }
    if (relative === 'api/auth/session') {
      return route.fulfill({
        json: {
          actor: { github_user_id: 7, login: 'alice' },
          csrf_token: 'csrf',
          expires_at: '2099-01-01T00:00:00Z',
        },
      });
    }
    if (relative.startsWith('api/compare')) {
      return route.fulfill({ json: comparison });
    }
    if (relative === 'api/file') {
      const wanted = (request.postDataJSON() as { file: FileEntry }).file;
      const mockFile = mockFiles.find(({ name }) => name === wanted.new_path);
      if (!mockFile) throw new Error(`no mock file ${wanted.new_path}`);
      const content: FileContent = {
        file: wanted,
        old_content: mockFile.oldText ?? null,
        new_content: mockFile.newText,
        patch: null,
        placeholder: null,
      };
      return route.fulfill({ json: content });
    }
    if (relative.endsWith('/viewed')) {
      if (request.method() === 'PUT') {
        if (nextViewedWrite) {
          const answer = nextViewedWrite(viewed);
          nextViewedWrite = null;
          return route.fulfill(answer);
        }
        const { file } = request.postDataJSON() as { file: ViewedFile };
        viewed.revision += 1;
        viewed.viewed.files[file.path] = file;
      }
      return route.fulfill({ json: viewed });
    }
    if (relative.endsWith('/events')) {
      return route.fulfill({ contentType: 'text/event-stream', body: 'retry: 3600000\n\n' });
    }
    return route.fulfill({ json: activeReview });
  });

  await page.goto(`${BASE}owner/repo/compare/main...feature`);
}

export function card(page: Page, name: string): Locator {
  return page.locator(`section.rv-file-card[data-file-path="${name}"]`);
}

export async function box(locator: Locator) {
  const result = await locator.boundingBox();
  if (!result) throw new Error('element is not rendered');
  return result;
}
