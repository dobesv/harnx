import { test, expect } from '@playwright/test';

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 720 });
});

test('composer active-session view', async ({ page }) => {
  // 1. No header: on the active-session view
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');

  await expect(page.locator('.top-nav')).toHaveCount(0);
  await expect(page.locator('.aui-composer')).toBeVisible();

  // 2. Agent switch link is a real <a href="/"> doing IN-PAGE SPA nav
  await page.evaluate(() => ((window as any).__noReload = true));
  
  const agentTrigger = page.locator('button[aria-label^="Agent:"]');
  await agentTrigger.click();

  const switchAgentItem = page.getByRole('menuitem', { name: /switch agent/i });
  await expect(switchAgentItem).toHaveAttribute('href', '/');
  await switchAgentItem.click();

  await expect(page.locator('h2', { hasText: 'Select an Agent' })).toBeVisible();
  expect(await page.evaluate(() => (window as any).__noReload)).toBe(true);
  expect(new URL(page.url()).pathname).toBe('/');

  // 3. Session switch link is <a href="/agents/coding%2Fcoder"> doing in-page SPA nav
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  await page.evaluate(() => ((window as any).__noReload = true));
  
  const sessionTrigger = page.locator('button[aria-label^="Session:"]');
  await sessionTrigger.click();

  const switchSessionItem = page.getByRole('menuitem', { name: /switch session/i });
  await expect(switchSessionItem).toHaveAttribute('href', '/agents/coding%2Fcoder');
  await switchSessionItem.click();

  await expect(page.locator('h2', { hasText: 'Sessions for coding/coder' })).toBeVisible();
  expect(await page.evaluate(() => (window as any).__noReload)).toBe(true);
  expect(new URL(page.url()).pathname).toBe('/agents/coding%2Fcoder');
});

test('queued prompts remain visible and the composer accepts another message', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=queued');
  await expect(page.locator('.aui-assistant-message')).toContainText('Hello from mock session');

  const input = page.locator('.aui-composer-input');
  await input.fill('first queued message');
  await page.locator('.aui-composer-send').click();
  await expect(page.locator('.aui-queued-message')).toContainText('first queued message');
  const announcements = page.getByRole('log', { name: 'Queued messages' });
  await expect(announcements).toHaveAttribute('aria-live', 'polite');
  await expect(announcements).toHaveAttribute('aria-relevant', 'additions');
  await expect(announcements).toHaveText('Message accepted and queued.');
  await expect(input).toBeEnabled();

  await input.fill('second queued message');
  await page.locator('.aui-composer-send').click();
  await expect(page.locator('.aui-queued-message')).toHaveCount(2);
  await expect(announcements.locator('div')).toHaveCount(2);
  await expect(input).toBeEnabled();

  await page.evaluate(() => (window as any).__msw.flushQueuedPrompts());
  await expect(page.locator('.aui-queued-message')).toHaveCount(0, { timeout: 10000 });
  await expect(page.locator('.aui-user-message').filter({ hasText: 'first queued message' })).toHaveCount(1);
  await expect(page.locator('.aui-user-message').filter({ hasText: 'second queued message' })).toHaveCount(1);
});

test('a queued prompt scrolls into view when it extends the transcript', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=queued');
  await expect(page.locator('.aui-assistant-message')).toContainText('Hello from mock session');

  const text = Array.from({ length: 35 }, (_, index) => `Queued line ${index + 1}`).join('\n');
  await page.locator('.aui-composer-input').fill(text);
  await page.locator('.aui-composer-send').click();
  await expect(page.locator('.aui-queued-message')).toContainText('Queued line 35');
  await expect(page.locator('.aui-queued-label')).toBeInViewport();
});

async function scrollThreadViewportToTop(page: import('@playwright/test').Page): Promise<number> {
  const metrics = await page.evaluate(
    () =>
      new Promise<{ maxScroll: number; scrollTop: number }>((resolve) => {
        const viewport = document.querySelector('.aui-thread-viewport') as HTMLElement;
        const maxScroll = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
        viewport.scrollTop = 0;
        requestAnimationFrame(() =>
          requestAnimationFrame(() =>
            resolve({ maxScroll, scrollTop: viewport.scrollTop }),
          ),
        );
      }),
  );
  expect(metrics.maxScroll).toBeGreaterThan(300);
  expect(metrics.scrollTop).toBe(0);
  return metrics.maxScroll;
}

async function expectViewportAtBottom(page: import('@playwright/test').Page): Promise<void> {
  await expect
    .poll(async () =>
      page.evaluate(() => {
        const viewport = document.querySelector('.aui-thread-viewport') as HTMLElement;
        return Math.abs(viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop);
      }),
    )
    .toBeLessThanOrEqual(2);
}

test('accepted explicit submit while scrolled up restores bottom follow through queued and hydrated tail', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=queued');
  await expect(page.locator('.aui-assistant-message')).toContainText('Hello from mock session');

  // Seed an overflowing transcript so the user can scroll well away from the bottom.
  const seedText = Array.from({ length: 35 }, (_, index) => `Seed line ${index + 1}`).join('\n\n');
  await page.locator('.aui-composer-input').fill(seedText);
  await page.locator('.aui-composer-send').click();
  await expect(page.locator('.aui-queued-message')).toContainText('Seed line 35');
  await page.evaluate(() => (window as any).__msw.flushQueuedPrompts());
  await expect(page.locator('.aui-queued-message')).toHaveCount(0, { timeout: 10000 });
  await expect(page.locator('.aui-assistant-message').filter({ hasText: 'Mock streamed reply to: Seed line 1' })).toHaveCount(1);

  await scrollThreadViewportToTop(page);

  await page.locator('.aui-composer-input').fill('explicit follow-up while scrolled up');
  await page.locator('.aui-composer-send').click();

  await expect(page.locator('.aui-queued-message')).toContainText('explicit follow-up while scrolled up');
  await expectViewportAtBottom(page);
  await expect(page.locator('.aui-queued-label')).toBeInViewport();

  // Flushing hydrates the server user row and assistant reply tail; follow-bottom must persist.
  await page.evaluate(() => (window as any).__msw.flushQueuedPrompts());
  await expect(page.locator('.aui-queued-message')).toHaveCount(0, { timeout: 10000 });
  const reply = page.locator('.aui-assistant-message').filter({
    hasText: 'Mock streamed reply to: explicit follow-up while scrolled up',
  });
  await expect(reply).toHaveCount(1);
  await expectViewportAtBottom(page);
  await expect(reply).toBeInViewport();
});

test('accepted explicit submit on idle session restores bottom follow and failed submit does not jump', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  await expect(page.locator('.aui-assistant-message')).toContainText('Hello from mock session');

  const seedText = Array.from({ length: 35 }, (_, index) => `Happy seed ${index + 1}`).join('\n\n');
  await page.locator('.aui-composer-input').fill(seedText);
  await page.locator('.aui-composer-send').click();
  await expect(page.locator('.aui-assistant-message').filter({ hasText: 'Mock streamed reply to: Happy seed 1' })).toHaveCount(1, { timeout: 10000 });

  await scrollThreadViewportToTop(page);

  // Switch to failing session/prompt: failed submission must keep scrolled reading position.
  await page.evaluate(() => {
    const msw = (window as any).__msw;
    msw.worker.resetHandlers(...msw.scenarios.sendFail);
  });
  await page.locator('.aui-composer-input').fill('failed follow-up');
  await page.locator('.aui-composer-send').click();
  await expect(page.getByTestId('send-error')).toBeVisible();

  const afterFailScrollTop = await page.evaluate(
    () => (document.querySelector('.aui-thread-viewport') as HTMLElement).scrollTop,
  );
  expect(afterFailScrollTop).toBe(0);

  // Restore happy handlers and re-submit: accepted explicit submit jumps to bottom and follows reply.
  await page.evaluate(() => {
    const msw = (window as any).__msw;
    msw.worker.resetHandlers(...msw.scenarios.happy);
  });
  await page.locator('.aui-composer-input').fill('recovered follow-up');
  await page.locator('.aui-composer-send').click();

  const reply = page.locator('.aui-assistant-message').filter({
    hasText: 'Mock streamed reply to: recovered follow-up',
  });
  await expect(reply).toHaveCount(1, { timeout: 10000 });
  await expectViewportAtBottom(page);
  await expect(reply).toBeInViewport();
});

test('queued prompts survive switching away and back to the session', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=queued');
  await expect(page.locator('.aui-assistant-message')).toContainText('Hello from mock session');
  await page.locator('.aui-composer-input').fill('message while away');
  await page.locator('.aui-composer-send').click();
  await expect(page.locator('.aui-queued-message')).toContainText('message while away');

  await page.locator('button[aria-label^="Session:"]').click();
  await page.getByRole('menuitem', { name: /switch session/i }).click();
  await page.click('text=session-1');
  await expect(page.locator('.aui-queued-message')).toContainText('message while away');

  await page.evaluate(() => (window as any).__msw.flushQueuedPrompts());
  await expect(page.locator('.aui-queued-message')).toHaveCount(0);
  await expect(page.locator('.aui-user-message').filter({ hasText: 'message while away' })).toHaveCount(1);
});

test('composer keyboard navigation', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  
  const agentTrigger = page.locator('button[aria-label^="Agent:"]');
  await agentTrigger.focus();
  await page.keyboard.press('ArrowDown');
  
  const menu = page.getByRole('menu');
  await expect(menu).toBeVisible();

  await page.keyboard.press('Escape');
  await expect(menu).not.toBeVisible();
  await expect(agentTrigger).toBeFocused();
});

test('composer responsive boundary', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');

  const desktopControls = page.locator('.aui-composer-controls-desktop');
  const mobileControls = page.locator('.aui-composer-controls-mobile');

  // At 769px
  await page.setViewportSize({ width: 769, height: 720 });
  await expect(desktopControls).toBeVisible();
  await expect(mobileControls).toBeHidden();

  // At 768px
  await page.setViewportSize({ width: 768, height: 720 });
  await expect(desktopControls).toBeHidden();
  await expect(mobileControls).toBeVisible();
});

test('composer container has spacing and no divider line (issue #1825)', async ({ page }) => {
  // Active-session view: the composer sits below the status bar in .aui-thread-bottom.
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  const container = page.locator('.aui-composer-container');
  await expect(container).toBeVisible();
  // Wait for the transcript to hydrate: the empty-state layout
  // (.aui-thread-empty .aui-composer-container) intentionally zeroes padding, so
  // only assert once real messages are present and the base rule applies.
  await expect(page.locator('.aui-message').first()).toBeVisible();

  const styles = await container.evaluate((el) => {
    const cs = getComputedStyle(el);
    return {
      borderTopWidth: parseFloat(cs.borderTopWidth) || 0,
      paddingTop: parseFloat(cs.paddingTop) || 0,
      paddingBottom: parseFloat(cs.paddingBottom) || 0,
      paddingLeft: parseFloat(cs.paddingLeft) || 0,
      paddingRight: parseFloat(cs.paddingRight) || 0,
    };
  });

  // No divider line above/below the status bar: the container's border-top was the
  // only border in the status-bar/composer stack, so it must be gone.
  expect(styles.borderTopWidth).toBe(0);

  // Breathing room around the message input on all sides (values asserted as
  // > 0 rather than exact px so the test isn't brittle to spacing tweaks).
  expect(styles.paddingTop).toBeGreaterThan(0);
  expect(styles.paddingBottom).toBeGreaterThan(0);
  expect(styles.paddingLeft).toBeGreaterThan(0);
  expect(styles.paddingRight).toBeGreaterThan(0);
});

test('composer screenshots', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  
  // Desktop
  await page.setViewportSize({ width: 1280, height: 720 });
  // Explicitly wait for composer controls and UI to settle
  await expect(page.locator('.aui-composer')).toBeVisible();
  await expect(page.locator('.aui-composer-controls-desktop')).toBeVisible();
  // Wait for session data to render properly (e.g. messages visible)
  await expect(page.locator('.aui-message').first()).toBeVisible();
  await expect(page).toHaveScreenshot('composer-desktop.png');

  // Mobile
  await page.setViewportSize({ width: 375, height: 667 });
  await expect(page.locator('.aui-composer-controls-mobile')).toBeVisible();
  await expect(page).toHaveScreenshot('composer-mobile.png');
});
