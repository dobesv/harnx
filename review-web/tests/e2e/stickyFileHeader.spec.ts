// SPDX-License-Identifier: MIT OR Apache-2.0

// Scroll behaviour of the per-file header in the built UI. The API is answered in the browser, so
// this needs `pnpm build` but no harnx-review server.

import fs from 'node:fs';
import path from 'node:path';
import { expect, test, type Locator, type Page } from '@playwright/test';
import type {
  ComparisonWithReview,
  FileContent,
  FileEntry,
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
const LINES_PER_FILE = 200;
const FILES = ['first.txt', 'second.txt', 'third.txt', 'fourth.txt'];

const CONTENT_TYPES: Record<string, string> = {
  '.html': 'text/html',
  '.js': 'text/javascript',
  '.css': 'text/css',
};

const repo = { id: 42, name: { owner: 'owner', name: 'repo' }, default_branch: 'main' };
const target: ReviewTarget = { kind: 'commit', repo_id: repo.id, head_sha: HEAD_SHA };
const snapshot: Snapshot = {
  repo,
  source: 'github',
  base_sha: 'a'.repeat(40),
  head_sha: HEAD_SHA,
  merge_base_sha: 'c'.repeat(40),
  worktree: null,
};
const files: FileEntry[] = FILES.map((name, index) => ({
  status: 'A',
  old_path: null,
  new_path: name,
  old_id: null,
  new_id: String(index + 1).repeat(40),
  old_mode: null,
  new_mode: '100644',
  additions: LINES_PER_FILE,
  deletions: 0,
  binary: false,
  large: false,
}));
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
const comparison: ComparisonWithReview = {
  snapshot,
  target,
  files,
  url: review.review.url,
  branches: { base: 'main', head: 'feature', remote_head_matches_pin: true },
  pr: { pull_request: null, open_url: null, unavailable: false },
  review,
};

/** Answers the next viewed-state write instead of saving it, given the stored state. */
type ViewedWriteAnswer = (stored: ViewedVersion) => { status: number; json: unknown };
let nextViewedWrite: ViewedWriteAnswer | null = null;

async function openReview(page: Page): Promise<void> {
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
      const text = Array.from(
        { length: LINES_PER_FILE },
        (_, index) => `${wanted.new_path} line ${index + 1}\n`,
      ).join('');
      const content: FileContent = {
        file: wanted,
        old_content: null,
        new_content: text,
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
    return route.fulfill({ json: review });
  });

  await page.goto(`${BASE}owner/repo/compare/main...feature`);
}

function card(page: Page, name: string): Locator {
  return page.locator(`section.rv-file-card[data-file-path="${name}"]`);
}

async function box(locator: Locator) {
  const result = await locator.boundingBox();
  if (!result) throw new Error('element is not rendered');
  return result;
}

/** Scrolls until `offset` pixels of the card have passed the bottom of the page header. */
async function scrollIntoCard(page: Page, name: string, offset: number): Promise<void> {
  const diff = card(page, name).locator('diffs-container');
  await card(page, name).scrollIntoViewIfNeeded();
  await expect.poll(async () => (await diff.count()) && (await box(diff)).height).toBeGreaterThan(2000);
  await expect(async () => {
    const pageHeader = await box(page.locator('.rv-header'));
    const top = (await box(card(page, name))).y - pageHeader.height;
    await page.evaluate((delta) => window.scrollBy(0, delta), top + offset);
    expect(Math.abs((await box(card(page, name))).y - pageHeader.height + offset)).toBeLessThan(2);
  }).toPass();
}

async function expectPinned(page: Page, name: string): Promise<void> {
  const header = card(page, name).locator('.rv-file-header');
  await expect
    .poll(async () => {
      const pageHeader = await box(page.locator('.rv-header'));
      return Math.abs((await box(header)).y - (pageHeader.y + pageHeader.height));
    })
    .toBeLessThan(2);
  // Nothing in the diff paints over the header.
  const onTop = await header.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    return [0.02, 0.25, 0.5, 0.75, 0.98].every((fraction) =>
      el.contains(
        document.elementFromPoint(rect.left + rect.width * fraction, rect.top + rect.height / 2),
      ),
    );
  });
  expect(onTop).toBe(true);
}

test.beforeEach(async ({ page }) => {
  await openReview(page);
});

test('the header of the file being read stays below the page header until the next file replaces it', async ({
  page,
}) => {
  await scrollIntoCard(page, 'first.txt', 1500);
  await expectPinned(page, 'first.txt');

  // At the end of the file its header leaves with the card.
  const firstHeight = (await box(card(page, 'first.txt'))).height;
  await scrollIntoCard(page, 'first.txt', firstHeight - 10);
  const pageHeader = await box(page.locator('.rv-header'));
  const firstHeader = await box(card(page, 'first.txt').locator('.rv-file-header'));
  expect(firstHeader.y + firstHeader.height).toBeLessThanOrEqual(pageHeader.height + 11);

  await scrollIntoCard(page, 'second.txt', 1500);
  await expectPinned(page, 'second.txt');
});

test('the file header follows the page header when it wraps to more rows', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const oneRow = (await box(page.locator('.rv-header'))).height;
  await page.setViewportSize({ width: 420, height: 800 });
  await expect.poll(async () => (await box(page.locator('.rv-header'))).height).toBeGreaterThan(oneRow);

  await scrollIntoCard(page, 'first.txt', 1500);
  await expectPinned(page, 'first.txt');
});

test('collapsing or marking a file viewed from its pinned header keeps the reader at that file', async ({
  page,
}) => {
  await scrollIntoCard(page, 'first.txt', 2500);
  await card(page, 'first.txt').getByRole('button', { name: 'Collapse first.txt' }).click();
  await expect(card(page, 'first.txt')).toHaveClass(/is-collapsed/);
  await expect(card(page, 'first.txt').locator('.rv-file-header')).toBeInViewport({ ratio: 1 });
  await expectBelowPageHeader(page, 'first.txt');

  await scrollIntoCard(page, 'second.txt', 2500);
  await card(page, 'second.txt').getByLabel('Viewed').click();
  await expect(card(page, 'second.txt')).toHaveClass(/is-collapsed/);
  await expectBelowPageHeader(page, 'second.txt');
});

test('a collapse refused during a rate-limit cooldown does not move the reader later', async ({
  page,
}) => {
  await scrollIntoCard(page, 'second.txt', 500);
  nextViewedWrite = () => ({
    status: 429,
    json: { error: 'github_rate_limited', message: 'slow down', retry_after_seconds: 3 },
  });
  await card(page, 'second.txt').getByLabel('Viewed').click();
  await expect(card(page, 'first.txt').getByLabel('Viewed')).toBeDisabled();

  await scrollIntoCard(page, 'first.txt', 1500);
  await card(page, 'first.txt').getByRole('button', { name: 'Collapse first.txt' }).click();
  await expect(card(page, 'third.txt').getByLabel('Viewed')).toBeDisabled();
  await expect(card(page, 'first.txt')).not.toHaveClass(/is-collapsed/);

  // Another device collapses first.txt; this page learns of it from a conflicting write.
  await scrollIntoCard(page, 'third.txt', 1500);
  await expect(card(page, 'third.txt').getByLabel('Viewed')).toBeEnabled({ timeout: 10_000 });
  nextViewedWrite = (stored) => {
    stored.revision += 1;
    stored.viewed.files['first.txt'] = {
      base_sha: snapshot.base_sha,
      merge_base_sha: snapshot.merge_base_sha,
      path: 'first.txt',
      old_id: files[0].old_id,
      new_id: files[0].new_id,
      viewed: false,
      collapsed: true,
    };
    return { status: 409, json: { error: 'review_conflict', message: 'changed elsewhere' } };
  };
  await card(page, 'third.txt').getByLabel('Viewed').click();
  await expect(card(page, 'first.txt')).toHaveClass(/is-collapsed/);
  await expect(card(page, 'first.txt')).not.toBeInViewport();
});

test('commenting on a file from its pinned header shows the editor below both headers', async ({
  page,
}) => {
  await scrollIntoCard(page, 'second.txt', 1500);
  const openEditor = card(page, 'second.txt').getByRole('button', { name: 'Comment on file' });
  const editor = card(page, 'second.txt').getByLabel('File comment on second.txt');
  await openEditor.click();
  await expectEditorReachable(page, 'second.txt', editor);

  // Pressing it again from further down returns to the editor that is already open.
  await editor.fill('draft');
  await scrollIntoCard(page, 'second.txt', 2500);
  await openEditor.click();
  await expectEditorReachable(page, 'second.txt', editor);
  await expect(editor).toHaveValue('draft');
});

test('choosing a file in the tree shows its first line below both headers', async ({ page }) => {
  await scrollIntoCard(page, 'first.txt', 100);
  await page.locator('#rv-file-tree-sidebar').getByText('second.txt').click();
  await expectBelowPageHeader(page, 'second.txt');
  const header = await box(card(page, 'second.txt').locator('.rv-file-header'));
  const body = await box(card(page, 'second.txt').locator('.rv-file-body'));
  expect(body.y).toBeGreaterThanOrEqual(header.y + header.height - 1);
});

/** The card's own top edge is just below the page header, so its start isn't hidden. */
async function expectBelowPageHeader(page: Page, name: string): Promise<void> {
  await expect
    .poll(async () => {
      const pageHeader = await box(page.locator('.rv-header'));
      const gap = (await box(card(page, name))).y - (pageHeader.y + pageHeader.height);
      return gap >= 0 && gap <= 40;
    })
    .toBe(true);
}

async function expectEditorReachable(page: Page, name: string, editor: Locator): Promise<void> {
  await expect(editor).toBeInViewport({ ratio: 1 });
  await expectBelowPageHeader(page, name);
  const header = await box(card(page, name).locator('.rv-file-header'));
  expect((await box(editor)).y).toBeGreaterThanOrEqual(header.y + header.height);
}
