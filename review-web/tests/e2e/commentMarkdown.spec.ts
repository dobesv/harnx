// SPDX-License-Identifier: MIT OR Apache-2.0

// Layout and safety checks for Markdown comments and replies in the built diff UI.
// The API is answered in the browser, so this needs `pnpm build` but no harnx-review server.

import { expect, test } from '@playwright/test';
import type { ReviewComment } from '../../src/types.ts';
import { box, card, fileEntries, openMockReview, snapshot, type MockFile } from './mockReview.ts';

const FILES: MockFile[] = [
  {
    name: 'src/example.ts',
    oldText: 'export function greet(name: string) {\n  return `hi ${name}`;\n}\n',
    newText: 'export function greet(name: string) {\n  return `hello, ${name}!`;\n}\n',
  },
];

const LONG_CODE = `const longValue = "${'abcdefghij'.repeat(120)}";`;
const MEDIUM_CODE = `const mediumValue = "${'m'.repeat(70)}";`;
const WIDE_COLUMNS = Array.from({ length: 12 }, (_, i) => `Column_${i + 1}_Header`);
const WIDE_CELLS = Array.from({ length: 12 }, (_, i) => `value_segment_${i + 1}_payload`);
const WIDE_TABLE = [
  `| ${WIDE_COLUMNS.join(' | ')} |`,
  `| ${WIDE_COLUMNS.map(() => '---').join(' | ')} |`,
  `| ${WIDE_CELLS.join(' | ')} |`,
].join('\n');

const NARROW_TABLE = ['| A | B |', '| --- | --- |', '| 1 | 2 |'].join('\n');

const RICH_BODY = [
  '---',
  'title: kept-heading',
  '---',
  '# Top Heading',
  'Line one',
  'Line two with **bold**, *italic*, and `inline_code()`.',
  '',
  '- Bullet item',
  '- [x] Checked item',
  '',
  '1. Short one',
  '2. Short two',
  '3. Short three',
  '',
  'Long ordered list:',
  '',
  '9. Ninth item',
  '100. Hundredth item',
  '1234. Thousandth item',
  '12345. Ten-thousandth item',
  '999999999. Nine-digit item',
  '',
  '> Blockquote note',
  '',
  '```ts',
  'const short = 1;',
  '```',
  '',
  '```ts',
  MEDIUM_CODE,
  '```',
  '',
  NARROW_TABLE,
  '',
  '```ts',
  LONG_CODE,
  '```',
  '',
  WIDE_TABLE,
  '',
  'See [Docs](https://example.com) and [Task](cid:plan:pantheon%2Fdaedalus/azC5mg/plan/tasks/t1).',
  '![Remote shot](https://evil.example/pixel.png)',
  '[Blocked](javascript:alert(1))',
  '',
  '<Foo>',
  '  bar',
  '</Foo>',
  '',
  '<script>window.__pwXss = true;</script>',
  '',
  'Note ref[^n1]',
  '',
  '[^n1]: Footnote detail',
].join('\n');

const REPLY_BODY = [
  '### Reply Heading',
  'Reply line one',
  'Reply line two',
  '',
  '```sh',
  `echo ${'x'.repeat(900)}`,
  '```',
  '',
  WIDE_TABLE,
  '',
  'Ref [Attachment](cid:media:pantheon%2Fdaedalus/0123456789abcdef)',
].join('\n');

const FILE_ENTRY = fileEntries(FILES)[0];

const COMMENTS: ReviewComment[] = [
  {
    id: '1'.repeat(32),
    author: { kind: 'machine', principal: 'pantheon/iris' },
    anchor: {
      url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
      file: FILE_ENTRY,
      snapshot,
      quote: null,
    },
    body: RICH_BODY,
    completed: false,
    content_version: 1,
    version: 2,
    replies: [
      {
        id: '2'.repeat(32),
        author: { kind: 'github', github_user_id: 7, login: 'alice' },
        body: REPLY_BODY,
        created_at: '2026-12-31T10:05:00Z',
      },
    ],
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T10:05:00Z',
  },
  {
    id: '3'.repeat(32),
    author: { kind: 'github', github_user_id: 7, login: 'alice' },
    anchor: {
      url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
      file: FILE_ENTRY,
      snapshot,
      quote: {
        side: 'new',
        start: 2,
        end: 2,
        text: '  return `hello, ${name}!`;',
        blob_id: FILE_ENTRY.new_id!,
      },
    },
    body: RICH_BODY,
    completed: false,
    content_version: 1,
    version: 1,
    replies: [],
    created_at: '2026-12-31T10:10:00Z',
    updated_at: '2026-12-31T10:10:00Z',
  },
];

for (const scheme of ['light', 'dark'] as const) {
  test(`Markdown comments fit the card without stretching the page (${scheme} theme)`, async ({
    page,
  }) => {
    await page.emulateMedia({ colorScheme: scheme });
    await page.setViewportSize({ width: 1280, height: 800 });
    await openMockReview(page, FILES, { comments: COMMENTS });

    const fileCard = card(page, 'src/example.ts');
    const fileComment = fileCard.locator(`[data-comment-id="${'1'.repeat(32)}"]`);
    const inlineComment = fileCard.locator(`[data-comment-id="${'3'.repeat(32)}"]`);
    await expect(fileComment).toBeVisible();
    await expect(inlineComment).toBeVisible();

    // Verify safety, heading shift, hidden footnote label, and inert cid links.
    await expect(fileComment.locator('img, script, iframe')).toHaveCount(0);
    await expect(fileComment.locator('a[href^="cid:"]')).toHaveCount(0);
    await expect(fileComment.locator('a[href^="javascript:"]')).toHaveCount(0);
    await expect(fileComment.locator('.rv-comment-body h1, .rv-comment-body h2')).toHaveCount(0);
    await expect(fileComment.locator('.rv-comment-body h3', { hasText: 'Top Heading' })).toBeVisible();
    expect(await page.evaluate(() => (window as unknown as { __pwXss?: boolean }).__pwXss)).toBe(
      undefined,
    );
    await expect(
      fileComment.locator('.rv-comment-body').getByText('kept-heading', { exact: false }),
    ).toBeVisible();
    await expect(fileComment.locator('.rv-comment-body').getByText('Line one')).toBeVisible();
    await expect(fileComment.locator('.rv-comment-body br')).toHaveCount(3);

    const footnoteBox = await fileComment
      .locator('.rv-comment-body h4[id$="footnote-label"]')
      .evaluate((el) => {
        const rect = el.getBoundingClientRect();
        return { width: rect.width, height: rect.height, className: el.className };
      });
    expect(footnoteBox.className).toContain('rv-sr-only');
    expect(footnoteBox.width).toBeLessThanOrEqual(1);
    expect(footnoteBox.height).toBeLessThanOrEqual(1);

    const jsxBlock = fileComment.locator('.rv-comment-body .rv-markdown-raw-html').first();
    await expect(jsxBlock).toHaveText('<Foo>\n  bar\n</Foo>');
    expect(await jsxBlock.evaluate((el) => getComputedStyle(el).whiteSpace)).toBe('pre-wrap');

    // Mixed GFM task list keeps bullet on non-task sibling and omits it on task item.
    const listStyles = await fileComment
      .locator('.rv-comment-body ul.contains-task-list > li')
      .evaluateAll((items) =>
        items.map((el) => ({
          isTask: el.classList.contains('task-list-item'),
          listStyleType: getComputedStyle(el).listStyleType,
        })),
      );
    expect(listStyles).toEqual([
      { isTask: false, listStyleType: 'disc' },
      { isTask: true, listStyleType: 'none' },
    ]);

    // Inert cid: reference should not look clickable.
    const cidRefStyle = await fileComment
      .locator('.rv-comment-body .rv-plan-cid-ref')
      .first()
      .evaluate((el) => getComputedStyle(el).textDecorationLine);
    expect(cidRefStyle).toBe('none');

    // Short code block and narrow table must not add extra tab stops.
    const shortPre = fileComment.locator('.rv-comment-body pre').nth(0);
    await expect(shortPre).not.toHaveAttribute('tabindex');
    await expect(shortPre).not.toHaveAttribute('role');
    const narrowWrap = fileComment.locator('.rv-comment-body .rv-plan-table-wrap').nth(0);
    await expect(narrowWrap).not.toHaveAttribute('tabindex');
    await expect(narrowWrap).not.toHaveAttribute('role');

    // Content changes inside the same wrapper box width update tab stops and keyboard scrollability.
    const preClientWidthBefore = await shortPre.evaluate((el) => el.clientWidth);
    await shortPre.locator('code').evaluate((el) => {
      el.textContent = `const expanded = "${'z'.repeat(800)}";`;
    });
    await expect(shortPre).toHaveAttribute('tabindex', '0');
    await expect(shortPre).toHaveAttribute('role', 'region');
    await expect(shortPre).toHaveAttribute('aria-label', 'Code block');
    expect(await shortPre.evaluate((el) => el.clientWidth)).toBe(preClientWidthBefore);
    await shortPre.focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => shortPre.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);

    await shortPre.locator('code').evaluate((el) => {
      el.textContent = 'const short = 1;';
    });
    await expect(shortPre).not.toHaveAttribute('tabindex');
    await expect(shortPre).not.toHaveAttribute('role');

    const wrapClientWidthBefore = await narrowWrap.evaluate((el) => el.clientWidth);
    await narrowWrap.locator('td').first().evaluate((el) => {
      el.textContent = `wide_cell_${'w'.repeat(400)}`;
    });
    await expect(narrowWrap).toHaveAttribute('tabindex', '0');
    await expect(narrowWrap).toHaveAttribute('role', 'region');
    await expect(narrowWrap).toHaveAttribute('aria-label', 'Table');
    expect(await narrowWrap.evaluate((el) => el.clientWidth)).toBe(wrapClientWidthBefore);

    await narrowWrap.locator('td').first().evaluate((el) => {
      el.textContent = '1';
    });
    await expect(narrowWrap).not.toHaveAttribute('tabindex');
    await expect(narrowWrap).not.toHaveAttribute('role');

    // Wide code block and wide table are focusable regions and scroll by keyboard.
    const mediumPre = fileComment.locator('.rv-comment-body pre').nth(1);
    await expect(mediumPre).not.toHaveAttribute('tabindex');
    await expect(mediumPre).not.toHaveAttribute('role');

    const widePre = fileComment.locator('.rv-comment-body pre').nth(2);
    await expect(widePre).toHaveAttribute('tabindex', '0');
    await expect(widePre).toHaveAttribute('role', 'region');
    await expect(widePre).toHaveAttribute('aria-label', 'Code block');
    await widePre.focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => widePre.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);

    const wideWrap = fileComment.locator('.rv-comment-body .rv-plan-table-wrap').nth(1);
    await expect(wideWrap).toHaveAttribute('tabindex', '0');
    await expect(wideWrap).toHaveAttribute('role', 'region');
    await expect(wideWrap).toHaveAttribute('aria-label', 'Table');
    await wideWrap.focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => wideWrap.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);

    for (const view of ['Split', 'Unified'] as const) {
      await page.getByRole('button', { name: view, exact: true }).click();
      await expect(inlineComment).toBeVisible();

      const pageOverflow = await page.evaluate(
        () => document.documentElement.scrollWidth - window.innerWidth,
      );
      expect(pageOverflow).toBeLessThanOrEqual(1);

      for (const comment of [fileComment, inlineComment]) {
        const cardBox = await box(comment);
        const fileCardBox = await box(fileCard);
        expect(cardBox.x + cardBox.width).toBeLessThanOrEqual(fileCardBox.x + fileCardBox.width + 1);

        const preMetrics = await comment
          .locator('.rv-comment-body pre')
          .nth(2)
          .evaluate((el) => ({
            scrollWidth: el.scrollWidth,
            clientWidth: el.clientWidth,
            right: el.getBoundingClientRect().right,
            overflowX: getComputedStyle(el).overflowX,
          }));
        expect(preMetrics.overflowX).toBe('auto');
        expect(preMetrics.scrollWidth).toBeGreaterThan(preMetrics.clientWidth);
        expect(preMetrics.right).toBeLessThanOrEqual(cardBox.x + cardBox.width + 1);

        const tableMetrics = await comment
          .locator('.rv-comment-body .rv-plan-table-wrap')
          .nth(1)
          .evaluate((el) => ({
            scrollWidth: el.scrollWidth,
            clientWidth: el.clientWidth,
            right: el.getBoundingClientRect().right,
            overflowX: getComputedStyle(el).overflowX,
          }));
        expect(tableMetrics.overflowX).toBe('auto');
        expect(tableMetrics.scrollWidth).toBeGreaterThan(tableMetrics.clientWidth);
        expect(tableMetrics.right).toBeLessThanOrEqual(cardBox.x + cardBox.width + 1);
      }

      const fileCardBox = await box(fileComment);
      const replyPre = await fileComment.locator('.rv-reply-body pre').evaluate((el) => ({
        scrollWidth: el.scrollWidth,
        clientWidth: el.clientWidth,
        right: el.getBoundingClientRect().right,
        overflowX: getComputedStyle(el).overflowX,
      }));
      expect(replyPre.overflowX).toBe('auto');
      expect(replyPre.scrollWidth).toBeGreaterThan(replyPre.clientWidth);
      expect(replyPre.right).toBeLessThanOrEqual(fileCardBox.x + fileCardBox.width + 1);

      const replyTable = await fileComment
        .locator('.rv-reply-body .rv-plan-table-wrap')
        .evaluate((el) => ({
          scrollWidth: el.scrollWidth,
          clientWidth: el.clientWidth,
          right: el.getBoundingClientRect().right,
          overflowX: getComputedStyle(el).overflowX,
        }));
      expect(replyTable.overflowX).toBe('auto');
      expect(replyTable.scrollWidth).toBeGreaterThan(replyTable.clientWidth);
      expect(replyTable.right).toBeLessThanOrEqual(fileCardBox.x + fileCardBox.width + 1);
    }

    // Short ordered lists keep outside markers with original padding; 3+-digit lists widen outside
    // markers enough to fit 100., 1234., 12345., and 999999999. without clipping at 1280px or 320px.
    const checkOrderedLists = async (label: string) => {
      const ols = fileComment.locator('.rv-comment-body > ol');
      const shortMetrics = await ols.nth(0).evaluate((ol) => {
        const style = getComputedStyle(ol);
        return {
          hasWideClass: ol.classList.contains('rv-ol-wide'),
          listStylePosition: style.listStylePosition,
          paddingLeft: Number.parseFloat(style.paddingLeft),
          expectedPaddingLeft: Number.parseFloat(style.fontSize) * 1.5,
          hasNodeAttr: ol.hasAttribute('node'),
        };
      });
      expect(shortMetrics.hasWideClass, `${label} short`).toBe(false);
      expect(shortMetrics.listStylePosition, `${label} short`).toBe('outside');
      expect(shortMetrics.paddingLeft, `${label} short`).toBeCloseTo(
        shortMetrics.expectedPaddingLeft,
        1,
      );
      expect(shortMetrics.hasNodeAttr, `${label} short`).toBe(false);

      const wideMetrics = await ols.nth(1).evaluate((ol) => {
        const cardRect = ol.closest('.rv-comment-card')!.getBoundingClientRect();
        const style = getComputedStyle(ol);
        const canvas = document.createElement('canvas');
        const ctx = canvas.getContext('2d')!;
        ctx.font = style.font;
        const markerWidth = ctx.measureText('999999999.').width;
        const olLeftInsideCard = ol.getBoundingClientRect().left - cardRect.left;
        const paddingLeft = Number.parseFloat(style.paddingLeft);
        return {
          hasWideClass: ol.classList.contains('rv-ol-wide'),
          listStylePosition: style.listStylePosition,
          paddingLeft,
          markerWidth,
          markerLeftInsideCard: olLeftInsideCard + paddingLeft - markerWidth,
          scrollWidth: ol.scrollWidth,
          clientWidth: ol.clientWidth,
          hasNodeAttr: ol.hasAttribute('node'),
        };
      });
      expect(wideMetrics.hasWideClass, `${label} wide`).toBe(true);
      expect(wideMetrics.listStylePosition, `${label} wide`).toBe('outside');
      expect(wideMetrics.paddingLeft, `${label} wide padding`).toBeGreaterThan(
        wideMetrics.markerWidth,
      );
      expect(wideMetrics.markerLeftInsideCard, `${label} wide left`).toBeGreaterThanOrEqual(4);
      expect(wideMetrics.scrollWidth, `${label} wide overflow`).toBeLessThanOrEqual(
        wideMetrics.clientWidth + 1,
      );
      expect(wideMetrics.hasNodeAttr, `${label} wide`).toBe(false);
    };

    await checkOrderedLists('1280px');
    await expect(fileComment.locator('.rv-comment-body pre').first()).not.toHaveAttribute('node');
    await expect(fileComment.locator('.rv-comment-body table').first()).not.toHaveAttribute('node');

    // Viewport resize toggles tab stop via ResizeObserver without mutating content.
    await page.setViewportSize({ width: 320, height: 844 });
    await checkOrderedLists('320px');
    await expect(mediumPre).toHaveAttribute('tabindex', '0');
    await expect(mediumPre).toHaveAttribute('role', 'region');
    await expect(mediumPre).toHaveAttribute('aria-label', 'Code block');
    await page.setViewportSize({ width: 1280, height: 800 });
    await expect(mediumPre).not.toHaveAttribute('tabindex');
    await expect(mediumPre).not.toHaveAttribute('role');

    // Check narrow mobile viewports (390px and 320px) for page, card, and reply containment.
    for (const width of [390, 320]) {
      await page.setViewportSize({ width, height: 844 });
      const overflow = await page.evaluate(
        () => document.documentElement.scrollWidth - window.innerWidth,
      );
      expect(overflow, `viewport ${width}`).toBeLessThanOrEqual(1);
      const cardBox = await box(fileComment);
      expect(cardBox.x + cardBox.width, `card at ${width}`).toBeLessThanOrEqual(width + 1);

      const replyRight = await fileComment
        .locator('.rv-reply-item')
        .evaluate((el) => el.getBoundingClientRect().right);
      expect(replyRight, `reply at ${width}`).toBeLessThanOrEqual(cardBox.x + cardBox.width + 1);

      const replyHeaderRight = await fileComment
        .locator('.rv-reply-header')
        .evaluate((el) => el.getBoundingClientRect().right);
      expect(replyHeaderRight, `reply header at ${width}`).toBeLessThanOrEqual(
        cardBox.x + cardBox.width + 1,
      );
    }
  });
}

test('deeply nested comments and replies fall back to readable raw source without blanking the page', async ({
  page,
}) => {
  const errors: string[] = [];
  page.on('pageerror', (err) => errors.push(`${err.name}: ${err.message}`));

  const deepBq = `${'> '.repeat(4000)}x\nsecond line`;
  const deepBq2000 = `${'> '.repeat(2000)}x`;
  const deepReply = `${'> '.repeat(4000)}reply-x`;
  const deepEm = `${'*'.repeat(8000)}x${'*'.repeat(8000)}`;
  const fenceMisses = [
    { id: 'e'.repeat(32), body: `> \`\`\`\n> code\n\n${deepBq2000}` },
    { id: 'f'.repeat(32), body: `> \`\`\`\n> code\n> \`\`\`\n\n${deepBq2000}` },
    { id: '1'.repeat(31) + 'a', body: `p\n\n    \`\`\`\n\n${deepBq2000}` },
    { id: '2'.repeat(31) + 'b', body: `- \`\`\`\n\nq\n\n${deepBq2000}` },
  ];

  const hostileComments: ReviewComment[] = [
    {
      id: 'a'.repeat(32),
      author: { kind: 'machine', principal: 'pantheon/iris' },
      anchor: {
        url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
        file: FILE_ENTRY,
        snapshot,
        quote: null,
      },
      body: deepBq,
      completed: false,
      content_version: 1,
      version: 1,
      replies: [
        {
          id: 'b'.repeat(32),
          author: { kind: 'github', github_user_id: 7, login: 'alice' },
          body: deepReply,
          created_at: '2026-12-31T10:05:00Z',
        },
      ],
      created_at: '2026-12-31T10:00:00Z',
      updated_at: '2026-12-31T10:05:00Z',
    },
    {
      id: 'c'.repeat(32),
      author: { kind: 'machine', principal: 'pantheon/iris' },
      anchor: {
        url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
        file: FILE_ENTRY,
        snapshot,
        quote: null,
      },
      body: deepEm,
      completed: false,
      content_version: 1,
      version: 1,
      replies: [],
      created_at: '2026-12-31T10:06:00Z',
      updated_at: '2026-12-31T10:06:00Z',
    },
    ...fenceMisses.map((entry, idx) => ({
      id: entry.id,
      author: { kind: 'machine' as const, principal: 'pantheon/iris' },
      anchor: {
        url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
        file: FILE_ENTRY,
        snapshot,
        quote: null,
      },
      body: entry.body,
      completed: false,
      content_version: 1,
      version: 1,
      replies: [],
      created_at: `2026-12-31T10:0${idx}:30Z`,
      updated_at: `2026-12-31T10:0${idx}:30Z`,
    })),
    {
      id: 'd'.repeat(32),
      author: { kind: 'github', github_user_id: 7, login: 'alice' },
      anchor: {
        url: 'http://localhost:5190/review/owner/repo/compare/main...feature',
        file: FILE_ENTRY,
        snapshot,
        quote: null,
      },
      body: '**Sibling** renders normally',
      completed: false,
      content_version: 1,
      version: 1,
      replies: [],
      created_at: '2026-12-31T10:07:00Z',
      updated_at: '2026-12-31T10:07:00Z',
    },
  ];

  await page.setViewportSize({ width: 1280, height: 800 });
  await openMockReview(page, FILES, { comments: hostileComments });

  const fileCard = card(page, 'src/example.ts');
  const bqCard = fileCard.locator(`[data-comment-id="${'a'.repeat(32)}"]`);
  const emCard = fileCard.locator(`[data-comment-id="${'c'.repeat(32)}"]`);
  const siblingCard = fileCard.locator(`[data-comment-id="${'d'.repeat(32)}"]`);

  await expect(bqCard).toBeVisible();
  await expect(emCard).toBeVisible();
  await expect(siblingCard.locator('strong')).toHaveText('Sibling');

  const bqFallback = bqCard.locator('.rv-comment-body .rv-markdown-plain-fallback');
  await expect(bqFallback).toHaveText(deepBq);
  expect(await bqFallback.evaluate((el) => getComputedStyle(el).whiteSpace)).toBe('pre-wrap');

  await expect(bqCard.locator('.rv-reply-body .rv-markdown-plain-fallback')).toHaveText(deepReply);
  await expect(emCard.locator('.rv-comment-body .rv-markdown-plain-fallback')).toHaveText(deepEm);
  for (const entry of fenceMisses) {
    await expect(
      fileCard.locator(`[data-comment-id="${entry.id}"] .rv-comment-body .rv-markdown-plain-fallback`),
    ).toHaveText(entry.body);
  }
  expect(errors).toEqual([]);

  for (const width of [1280, 320]) {
    await page.setViewportSize({ width, height: 844 });
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    expect(overflow, `viewport ${width}`).toBeLessThanOrEqual(1);
    const cardBox = await box(bqCard);
    expect(cardBox.x + cardBox.width, `bq card at ${width}`).toBeLessThanOrEqual(width + 1);
  }
});
