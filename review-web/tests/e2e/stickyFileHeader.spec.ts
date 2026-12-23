// SPDX-License-Identifier: MIT OR Apache-2.0

// Scroll behaviour of the per-file header in the built UI. The API is answered in the browser, so
// this needs `pnpm build` but no harnx-review server.

import { expect, test, type Locator, type Page } from '@playwright/test';
import {
  answerNextViewedWrite,
  box,
  card,
  fileEntries,
  openMockReview,
  snapshot,
  type MockFile,
} from './mockReview.ts';

const FILES: MockFile[] = ['first.txt', 'second.txt', 'third.txt', 'fourth.txt'].map((name) => ({
  name,
  newText: Array.from({ length: 200 }, (_, index) => `${name} line ${index + 1}\n`).join(''),
}));
const [firstFile] = fileEntries(FILES);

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
  await openMockReview(page, FILES);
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
  answerNextViewedWrite(() => ({
    status: 429,
    json: { error: 'github_rate_limited', message: 'slow down', retry_after_seconds: 3 },
  }));
  await card(page, 'second.txt').getByLabel('Viewed').click();
  await expect(card(page, 'first.txt').getByLabel('Viewed')).toBeDisabled();

  await scrollIntoCard(page, 'first.txt', 1500);
  await card(page, 'first.txt').getByRole('button', { name: 'Collapse first.txt' }).click();
  await expect(card(page, 'third.txt').getByLabel('Viewed')).toBeDisabled();
  await expect(card(page, 'first.txt')).not.toHaveClass(/is-collapsed/);

  // Another device collapses first.txt; this page learns of it from a conflicting write.
  await scrollIntoCard(page, 'third.txt', 1500);
  await expect(card(page, 'third.txt').getByLabel('Viewed')).toBeEnabled({ timeout: 10_000 });
  answerNextViewedWrite((stored) => {
    stored.revision += 1;
    stored.viewed.files['first.txt'] = {
      base_sha: snapshot.base_sha,
      merge_base_sha: snapshot.merge_base_sha,
      path: 'first.txt',
      old_id: firstFile.old_id,
      new_id: firstFile.new_id,
      viewed: false,
      collapsed: true,
    };
    return { status: 409, json: { error: 'review_conflict', message: 'changed elsewhere' } };
  });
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
