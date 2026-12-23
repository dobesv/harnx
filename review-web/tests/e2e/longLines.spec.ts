// SPDX-License-Identifier: MIT OR Apache-2.0

// Reading lines wider than the diff in the built UI. The API is answered in the browser, so this
// needs `pnpm build` but no harnx-review server.

import { expect, test, type Locator, type Page } from '@playwright/test';
import { box, card, openMockReview, type MockFile } from './mockReview.ts';

// Playwright hides scroll bars in headless runs, and these tests use one.
test.use({ launchOptions: { ignoreDefaultArgs: ['--hide-scrollbars'] } });

const LONG_LINE = 3;
// Every fifth line differs by side, so no unchanged lines are folded and the diff is tall.
const fileText = (side: string, longLine: string): string =>
  Array.from({ length: 200 }, (_, index) => {
    const number = index + 1;
    if (number === LONG_LINE) return `${longLine}\n`;
    return number % 5 === LONG_LINE ? `${side} line ${number}\n` : `line ${number}\n`;
  }).join('');

// The old side's long line is shorter, so the two split panes have different scroll ranges.
const FILES: MockFile[] = [
  {
    name: 'long.txt',
    oldText: fileText('old', `${'old words '.repeat(30)}OLD_END`),
    newText: fileText('new', `${'new words '.repeat(80)}NEW_END`),
  },
  { name: 'added.txt', newText: fileText('new', `${'x'.repeat(900)}NEW_END`) },
  { name: 'short.txt', newText: 'short\n' },
];

const scrollbar = (page: Page, name: string): Locator =>
  card(page, name).locator('.rv-diff-scrollbar');

const newPane = (page: Page, name: string, view: 'Split' | 'Unified'): Locator =>
  card(page, name).locator(
    view === 'Split' && name === 'long.txt' ? '[data-code][data-additions]' : '[data-code]',
  );

const scrollLeft = (locator: Locator): Promise<number> => locator.evaluate((el) => el.scrollLeft);
const scrollRange = (locator: Locator): Promise<number> =>
  locator.evaluate((el) => el.scrollWidth - el.clientWidth);

async function showTopOf(page: Page, name: string, view: 'Split' | 'Unified'): Promise<void> {
  await page.getByRole('button', { name: view, exact: true }).click();
  await page.locator('#rv-file-tree-sidebar').getByText(name).click();
  await expect(card(page, name).locator('.rv-file-header')).toBeInViewport({ ratio: 1 });
  await expect(card(page, name).getByText('NEW_END')).toBeAttached();
}

/** Whether the end of the long new line is within the diff's left and right edges. */
function endOfLongLineIsShown(page: Page, name: string, view: 'Split' | 'Unified') {
  return newPane(page, name, view).evaluate((pane) => {
    const walker = document.createTreeWalker(pane, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
      const text = walker.currentNode as Text;
      const start = text.data.indexOf('NEW_END');
      if (start >= 0) {
        const range = document.createRange();
        range.setStart(text, start);
        range.setEnd(text, start + 'NEW_END'.length);
        const end = range.getBoundingClientRect();
        const host = (pane.getRootNode() as ShadowRoot).host.getBoundingClientRect();
        return end.left >= host.left && end.right <= host.right + 1;
      }
    }
    return false;
  });
}

test.beforeEach(async ({ page }) => {
  await openMockReview(page, FILES);
});

for (const view of ['Split', 'Unified'] as const) {
  for (const name of ['long.txt', 'added.txt']) {
    test(`the scroll bar for ${name} is on screen at the top of the file (${view})`, async ({
      page,
    }) => {
      await showTopOf(page, name, view);
      const bar = scrollbar(page, name);
      await expect(bar).toBeInViewport({ ratio: 1 });
      const viewport = page.viewportSize()!;
      const cardBox = await box(card(page, name));
      expect(cardBox.y + cardBox.height).toBeGreaterThan(viewport.height * 2);
      expect(await endOfLongLineIsShown(page, name, view)).toBe(false);

      // Drag the thumb from its left end to the right.
      const barBox = await box(bar);
      const y = barBox.y + barBox.height / 2;
      await page.mouse.move(barBox.x + 20, y);
      await page.mouse.down();
      await page.mouse.move(barBox.x + barBox.width, y, { steps: 5 });
      await page.mouse.up();
      await expect.poll(() => endOfLongLineIsShown(page, name, view)).toBe(true);
      const pane = newPane(page, name, view);
      expect(Math.abs((await scrollLeft(pane)) - (await scrollRange(pane)))).toBeLessThan(2);
    });
  }

  test(`wrapping shows long lines whole, with no sideways scrolling (${view})`, async ({
    page,
  }) => {
    await showTopOf(page, 'long.txt', view);
    const wrap = page.getByRole('button', { name: 'Wrap lines' });
    await expect(wrap).toHaveAttribute('aria-pressed', 'false');
    await wrap.click();
    await expect(wrap).toHaveAttribute('aria-pressed', 'true');

    for (const name of ['long.txt', 'added.txt']) {
      await expect(scrollbar(page, name)).toBeHidden();
      await expect.poll(() => endOfLongLineIsShown(page, name, view)).toBe(true);
      const overflow = await card(page, name).evaluate((section) => {
        const root = section.querySelector('diffs-container')!.shadowRoot!;
        const scrollers = [
          section.querySelector('.rv-pierre-host')!,
          ...root.querySelectorAll('pre, [data-code]'),
        ];
        return Math.max(...scrollers.map((el) => el.scrollWidth - el.clientWidth));
      });
      expect(overflow).toBeLessThanOrEqual(0);
    }

    // Each line number stays beside its line, though the long line is now several rows tall.
    const pane = newPane(page, 'long.txt', view);
    for (const number of [LONG_LINE, LONG_LINE + 1]) {
      const type = number === LONG_LINE ? '[data-line-type="change-addition"]' : '';
      const line = await box(pane.locator(`[data-line="${number}"]${type}`));
      const gutter = await box(pane.locator(`[data-column-number="${number}"]${type}`));
      expect(Math.abs(line.y - gutter.y)).toBeLessThan(1);
      expect(Math.abs(line.height - gutter.height)).toBeLessThan(1);
    }

    // A comment is opened from, and anchored to, the wrapped line.
    const longLine = pane.locator(`[data-line="${LONG_LINE}"][data-line-type="change-addition"]`);
    await pane
      .locator(`[data-column-number="${LONG_LINE}"][data-line-type="change-addition"]`)
      .click();
    const editor = card(page, 'long.txt').getByLabel(`Comment on New L${LONG_LINE}`);
    await expect(editor).toBeVisible();
    const lineBox = await box(longLine);
    const nextLine = await box(pane.locator(`[data-line="${LONG_LINE + 1}"]`));
    const editorBox = await box(editor);
    expect(editorBox.y).toBeGreaterThanOrEqual(lineBox.y + lineBox.height);
    expect(editorBox.y + editorBox.height).toBeLessThanOrEqual(nextLine.y);

    await wrap.click();
    await expect(scrollbar(page, 'long.txt')).toBeInViewport();
  });
}

test('the scroll bar, the panes and the keyboard stay in step', async ({ page }) => {
  await showTopOf(page, 'long.txt', 'Split');
  const bar = page.getByRole('group', { name: 'Scroll long.txt horizontally' });
  const additions = newPane(page, 'long.txt', 'Split');
  const deletions = card(page, 'long.txt').locator('[data-code][data-deletions]');

  await bar.focus();
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowRight');
  await expect.poll(() => scrollLeft(additions)).toBeGreaterThan(40);
  await expect
    .poll(async () => Math.abs((await scrollLeft(additions)) - (await scrollLeft(bar))))
    .toBeLessThan(2);

  // Scrolling the panes themselves, as a trackpad does, moves the bar.
  const before = await scrollLeft(bar);
  const paneBox = await box(additions);
  await page.mouse.move(paneBox.x + 100, 300);
  await page.mouse.wheel(400, 0);
  await expect.poll(() => scrollLeft(bar)).toBeGreaterThan(before + 300);

  // The shorter side stops at its own end without pulling the longer one back.
  await bar.evaluate((el) => el.scrollTo({ left: el.scrollWidth, behavior: 'instant' }));
  await expect
    .poll(async () => (await scrollRange(additions)) - (await scrollLeft(additions)))
    .toBeLessThan(2);
  await expect
    .poll(async () => (await scrollRange(deletions)) - (await scrollLeft(deletions)))
    .toBeLessThan(2);
  expect(await scrollRange(deletions)).toBeLessThan(await scrollRange(additions));
});

test('a file whose lines fit has no scroll bar', async ({ page }) => {
  await page.locator('#rv-file-tree-sidebar').getByText('short.txt').click();
  await expect(card(page, 'short.txt').getByText('short', { exact: true })).toBeVisible();
  await expect(scrollbar(page, 'short.txt')).toBeHidden();
});
