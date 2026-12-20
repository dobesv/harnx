import { test, expect } from '@playwright/test';

test.describe('Runtime note disclosures (main & archive)', () => {
  test('renders closed literal disclosures in main transcript, enforces security, and preserves open state & focus across streaming', async ({ page }) => {
    const evilRequests: string[] = [];
    page.on('request', (req) => {
      if (req.url().includes('evil.example')) {
        evilRequests.push(req.url());
      }
    });

    await page.goto('/agents/coding%2Fcoder/sessions/session-runtime-notes?scenario=happy');

    const noteRows = page.getByTestId('runtime-note-row');
    await expect(noteRows).toHaveCount(3);

    // Classified rows are outside user-bubble chrome and start closed.
    for (let i = 0; i < 3; i += 1) {
      const row = noteRows.nth(i);
      await expect(row).not.toHaveClass(/aui-user-message/);
      const details = row.locator('details.aui-runtime-note');
      await expect(details).not.toHaveAttribute('open', '');
    }

    const summaries = page.locator('summary.aui-runtime-note-summary');
    await expect(summaries.nth(0)).toHaveText('Runtime note · Timing: 1.4s');
    await expect(summaries.nth(1)).toHaveText("Runtime note · Sub-agent 'coder' started (session child-rn-1)");
    await expect(summaries.nth(2)).toHaveText('Runtime note');

    // Lookalike user prompt without companion entry stays in ordinary user-bubble chrome.
    const userBubbles = page.locator('.aui-user-message');
    await expect(userBubbles).toHaveCount(2);
    await expect(userBubbles.nth(1)).toContainText("[Runtime note] Started sub-agent 'lookalike' in session fake-user-prompt.");

    // Native Space and Enter toggle once and preserve summary focus; adjacent notes stay independent.
    await summaries.nth(0).focus();
    await page.keyboard.press('Space');
    await expect(noteRows.nth(0).locator('details.aui-runtime-note')).toHaveAttribute('open', '');
    await expect(noteRows.nth(1).locator('details.aui-runtime-note')).not.toHaveAttribute('open', '');
    await expect(summaries.nth(0)).toBeFocused();

    await page.keyboard.press('Enter');
    await expect(noteRows.nth(0).locator('details.aui-runtime-note')).not.toHaveAttribute('open', '');
    await expect(summaries.nth(0)).toBeFocused();

    // Open the generic note with HTML/Markdown/237-char unbroken token payload.
    await summaries.nth(2).click();
    const body2 = noteRows.nth(2).locator('.aui-runtime-note-body');
    await expect(body2).toBeVisible();
    await expect(body2).toContainText('<script>window.__harnxXss=true</script>');
    await expect(body2).toContainText('https://evil.example/bare');
    expect(await body2.locator('a, img, script').count()).toBe(0);
    expect(await page.evaluate(() => (window as any).__harnxXss)).toBeUndefined();
    expect(evilRequests).toEqual([]);

    // No height truncation or nested scrollport on expanded body.
    const bodyStyles = await body2.evaluate((el) => {
      const cs = getComputedStyle(el);
      return {
        maxHeight: cs.maxHeight,
        overflowY: cs.overflowY,
        whiteSpace: cs.whiteSpace,
        overflowWrap: cs.overflowWrap,
      };
    });
    expect(bodyStyles.maxHeight).toBe('none');
    expect(bodyStyles.overflowY).toBe('visible');
    expect(bodyStyles.whiteSpace).toBe('pre-wrap');
    expect(bodyStyles.overflowWrap).toBe('anywhere');

    // Open note 0, start a live streaming assistant turn, focus note 0 summary, and verify open state + focus persist.
    await summaries.nth(0).click();
    await expect(noteRows.nth(0).locator('details.aui-runtime-note')).toHaveAttribute('open', '');

    await page.locator('.aui-composer-input').fill('stream after note');
    await page.locator('.aui-composer-send').click();
    await summaries.nth(0).focus();

    await expect(page.locator('.aui-thread')).toContainText('Second streamed chunk.', { timeout: 10000 });
    await expect(noteRows.nth(0).locator('details.aui-runtime-note')).toHaveAttribute('open', '');
    await expect(noteRows.nth(2).locator('details.aui-runtime-note')).toHaveAttribute('open', '');
    await expect(summaries.nth(0)).toBeFocused();

    // Unsolicited runtime-note arrival preserves composer focus/caret, scrolled reading position,
    // and keeps raw note text out of live regions.
    const composer = page.locator('.aui-composer-input');
    await composer.fill('Drafting follow-up');
    await composer.focus();
    await composer.evaluate((el) => {
      const textarea = el as HTMLTextAreaElement;
      textarea.setSelectionRange(3, 8);
    });
    const scrollTarget = await page.evaluate(
      () =>
        new Promise<number>((resolve) => {
          const viewport = document.querySelector('.aui-thread-viewport') as HTMLElement;
          const maxScroll = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
          const target = Math.min(40, Math.floor(maxScroll / 2));
          viewport.scrollTop = target;
          requestAnimationFrame(() => requestAnimationFrame(() => resolve(viewport.scrollTop)));
        }),
    );
    await page.evaluate(() => {
      (window as any).__msw.pushRuntimeNote('session-runtime-notes', {
        id: 'runtime-note-v1-unsolicited',
        label: 'Timing: 0.3s',
        content: '[Runtime note] Unsolicited arrival payload <script>bad()</script>',
      });
    });

    await expect(noteRows).toHaveCount(4, { timeout: 10000 });
    await expect(noteRows.nth(3).locator('details.aui-runtime-note')).not.toHaveAttribute('open', '');
    await expect(noteRows.nth(0).locator('details.aui-runtime-note')).toHaveAttribute('open', '');
    await expect(noteRows.nth(2).locator('details.aui-runtime-note')).toHaveAttribute('open', '');
    await expect(composer).toBeFocused();
    const afterArrival = await composer.evaluate((el) => {
      const textarea = el as HTMLTextAreaElement;
      const viewport = document.querySelector('.aui-thread-viewport') as HTMLElement;
      const liveText = Array.from(
        document.querySelectorAll('[aria-live], [role="status"], [role="alert"], [role="log"]'),
      )
        .map((node) => node.textContent ?? '')
        .join(' ');
      return {
        selectionStart: textarea.selectionStart,
        selectionEnd: textarea.selectionEnd,
        scrollTop: viewport.scrollTop,
        liveText,
      };
    });
    expect(afterArrival.selectionStart).toBe(3);
    expect(afterArrival.selectionEnd).toBe(8);
    expect(afterArrival.scrollTop).toBe(scrollTarget);
    expect(afterArrival.liveText).not.toContain('Unsolicited arrival payload');
    expect(afterArrival.liveText).not.toContain('Started sub-agent');
    expect(afterArrival.liveText).not.toContain('evil.example');

    // Desktop summary height >= 32px, no horizontal viewport overflow, and ordinary rows keep default content-visibility.
    const desktopMetrics = await page.evaluate(() => {
      const summaryRect = document.querySelector('summary.aui-runtime-note-summary')!.getBoundingClientRect();
      const ordinaryRow = document.querySelector('.aui-message:not(.aui-runtime-note-message)');
      const viewport = document.querySelector('.aui-thread-viewport')!;
      return {
        summaryHeight: summaryRect.height,
        ordinaryContentVisibility: ordinaryRow ? getComputedStyle(ordinaryRow).contentVisibility : null,
        viewportOverflow: viewport.scrollWidth - viewport.clientWidth,
        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    });
    expect(desktopMetrics.summaryHeight).toBeGreaterThanOrEqual(32);
    expect(desktopMetrics.ordinaryContentVisibility).toBe('visible');
    expect(desktopMetrics.viewportOverflow).toBeLessThanOrEqual(0);
    expect(desktopMetrics.docOverflow).toBeLessThanOrEqual(0);
  });

  test('renders archived runtime notes without duplication/chrome, pages, and traps Tab/Shift+Tab in notes-only archive', async ({ page }) => {
    const evilRequests: string[] = [];
    page.on('request', (req) => {
      if (req.url().includes('evil.example')) {
        evilRequests.push(req.url());
      }
    });

    await page.goto('/agents/coding%2Fcoder/sessions/session-runtime-notes?scenario=happy');
    const showHistoryBtn = page.getByTestId('show-earlier-history-btn');
    await showHistoryBtn.click();

    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();

    const archiveNotes = page.getByTestId('archived-runtime-note');
    await expect(archiveNotes).toHaveCount(2);

    const summary0 = archiveNotes.nth(0).locator('summary.aui-runtime-note-summary');
    await expect(summary0).toHaveText('Runtime note · Context ~190,000 tokens · 1× notice threshold');
    expect(await summary0.textContent()).not.toContain('Runtime note · Runtime note');

    const summary1 = archiveNotes.nth(1).locator('summary.aui-runtime-note-summary');
    await expect(summary1).toHaveText('Runtime note');
    await summary1.click();
    const archBody1 = archiveNotes.nth(1).locator('.aui-runtime-note-body');
    await expect(archBody1).toContainText('<img src="https://evil.example/x.png"');
    expect(await archBody1.locator('img, a, script').count()).toBe(0);
    expect(evilRequests).toEqual([]);

    // Lookalike user row stays ordinary user bubble with User role badge.
    const archUser = page.getByTestId('archived-msg-user');
    await expect(archUser).toHaveCount(1);
    await expect(archUser).toContainText('[Runtime note] User lookalike text stays a normal message.');

    // Next page shows page 2 runtime note.
    await page.getByRole('button', { name: 'Next page' }).click();
    await expect(page.getByTestId('archived-runtime-note')).toHaveCount(1);
    await expect(page.getByTestId('archived-runtime-note').locator('summary')).toHaveText(
      'Runtime note · Turn interrupted; incomplete tool calls cancelled',
    );

    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();

    // Notes-only archive with disabled Back: Tab/Shift+Tab visits all visible summaries and wraps cleanly.
    await page.goto('/agents/coding%2Fcoder/sessions/session-runtime-notes-only-archive?scenario=happy');
    const opener = page.getByTestId('show-earlier-history-btn');
    await opener.focus();
    await opener.click();

    const notesOnlyDialog = page.getByRole('dialog');
    await expect(notesOnlyDialog).toBeVisible();
    await expect(page.getByTestId('archived-runtime-note')).toHaveCount(2);

    const closeBtn = page.getByRole('button', { name: 'Close archived history viewer' });
    const backBtn = page.getByRole('button', { name: 'Back to more recent archived history' });
    await expect(backBtn).toBeDisabled();
    await expect(closeBtn).toBeFocused();

    const noteSummaries = notesOnlyDialog.locator('summary.aui-runtime-note-summary');
    await page.keyboard.press('Tab');
    await expect(noteSummaries.nth(0)).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(noteSummaries.nth(1)).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(closeBtn).toBeFocused();

    await page.keyboard.press('Shift+Tab');
    await expect(noteSummaries.nth(1)).toBeFocused();

    await page.keyboard.press('Escape');
    await expect(notesOnlyDialog).toBeHidden();
    await expect(opener).toBeFocused();
  });

  test('reflows without horizontal overflow at 320px/375px, maintains 44px mobile hit target, and preserves forced-colors borders & focus', async ({ page }) => {
    await page.goto('/agents/coding%2Fcoder/sessions/session-runtime-notes?scenario=happy');
    await expect(page.getByTestId('runtime-note-row')).toHaveCount(3);

    // Expand all notes including the 237-char unbroken token.
    const summaries = page.locator('summary.aui-runtime-note-summary');
    for (let i = 0; i < 3; i += 1) {
      await summaries.nth(i).click();
    }

    for (const viewport of [
      { width: 375, height: 812 },
      { width: 320, height: 568 },
    ]) {
      await page.setViewportSize(viewport);
      const metrics = await page.evaluate(() => {
        const rects = Array.from(document.querySelectorAll('summary.aui-runtime-note-summary')).map(
          (el) => el.getBoundingClientRect().height,
        );
        const threadViewport = document.querySelector('.aui-thread-viewport')!;
        return {
          minSummaryHeight: Math.min(...rects),
          viewportOverflow: threadViewport.scrollWidth - threadViewport.clientWidth,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      });
      expect(metrics.minSummaryHeight).toBeGreaterThanOrEqual(44);
      expect(metrics.viewportOverflow).toBeLessThanOrEqual(0);
      expect(metrics.docOverflow).toBeLessThanOrEqual(0);
    }

    // Check archive modal at 320px with expanded 237-char token.
    await page.getByTestId('show-earlier-history-btn').click();
    await expect(page.getByTestId('archived-runtime-note')).toHaveCount(2);
    await page.getByTestId('archived-runtime-note').nth(1).locator('summary').click();
    const archiveMetrics = await page.evaluate(() => {
      const content = document.querySelector('.archived-history-content')!;
      return {
        contentOverflow: content.scrollWidth - content.clientWidth,
        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    });
    expect(archiveMetrics.contentOverflow).toBeLessThanOrEqual(0);
    expect(archiveMetrics.docOverflow).toBeLessThanOrEqual(0);
    await page.keyboard.press('Escape');

    // Verify forced-colors borders and keyboard focus outline.
    await page.emulateMedia({ forcedColors: 'active' });
    await summaries.nth(0).focus();
    const forcedStyles = await page.evaluate(() => {
      const details = document.querySelector('details.aui-runtime-note')!;
      const summary = details.querySelector('summary.aui-runtime-note-summary')!;
      const dcs = getComputedStyle(details);
      const scs = getComputedStyle(summary);
      return {
        borderTopWidth: parseFloat(dcs.borderTopWidth),
        summaryBorderBottomWidth: parseFloat(scs.borderBottomWidth),
        outlineWidth: parseFloat(scs.outlineWidth),
      };
    });
    expect(forcedStyles.borderTopWidth).toBeGreaterThanOrEqual(1);
    expect(forcedStyles.summaryBorderBottomWidth).toBeGreaterThanOrEqual(1);
    expect(forcedStyles.outlineWidth).toBeGreaterThanOrEqual(2);
  });

  test('passive runtime-note hydration stays stationary when scrolled well away from bottom', async ({ page }) => {
    await page.goto('/agents/coding%2Fcoder/sessions/session-runtime-notes?scenario=happy');
    await expect(page.getByTestId('runtime-note-row')).toHaveCount(3);

    // Seed enough content so the transcript overflows well past the viewport.
    const seedText = Array.from({ length: 35 }, (_, index) => `Note scroll seed ${index + 1}`).join('\n\n');
    const composer = page.locator('.aui-composer-input');
    await composer.fill(seedText);
    await page.locator('.aui-composer-send').click();
    await expect(
      page.locator('.aui-assistant-message').filter({ hasText: 'Mock streamed reply to: Note scroll seed 1' }),
    ).toHaveCount(1, { timeout: 10000 });

    const scrollState = await page.evaluate(
      () =>
        new Promise<{ maxScroll: number; scrollTop: number }>((resolve) => {
          const viewport = document.querySelector('.aui-thread-viewport') as HTMLElement;
          const maxScroll = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
          const target = Math.floor(maxScroll / 3);
          viewport.scrollTop = target;
          requestAnimationFrame(() =>
            requestAnimationFrame(() =>
              resolve({ maxScroll, scrollTop: viewport.scrollTop }),
            ),
          );
        }),
    );
    expect(scrollState.maxScroll).toBeGreaterThan(300);
    expect(scrollState.scrollTop).toBeGreaterThan(50);

    await composer.fill('Draft while scrolled up');
    await composer.focus();
    await composer.evaluate((el) => {
      const textarea = el as HTMLTextAreaElement;
      textarea.setSelectionRange(6, 11);
    });

    await page.evaluate(() => {
      (window as any).__msw.pushRuntimeNote('session-runtime-notes', {
        id: 'runtime-note-v1-stationary-check',
        label: 'Timing: 0.4s',
        content: '[Runtime note] Passive hydration must not jump scroll.',
      });
    });

    await expect(page.getByTestId('runtime-note-row')).toHaveCount(4, { timeout: 10000 });
    await expect(composer).toBeFocused();
    const afterPassive = await composer.evaluate((el) => {
      const textarea = el as HTMLTextAreaElement;
      const viewport = document.querySelector('.aui-thread-viewport') as HTMLElement;
      return {
        scrollTop: viewport.scrollTop,
        selectionStart: textarea.selectionStart,
        selectionEnd: textarea.selectionEnd,
      };
    });
    expect(afterPassive.scrollTop).toBe(scrollState.scrollTop);
    expect(afterPassive.selectionStart).toBe(6);
    expect(afterPassive.selectionEnd).toBe(11);
  });
});
