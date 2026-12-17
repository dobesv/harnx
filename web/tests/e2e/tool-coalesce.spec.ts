import { test, expect } from '@playwright/test';

// The mock session holds wait-1..wait-3 back to back, a text reply, wait-4,
// a refused call (result without a call) and wait-5, all keyed alike by the
// history_tool_coalesce companion. Only wait-1..wait-3 form a run.
test.describe('Tool call coalescing', () => {
  test('folds a hydrated run of same-key calls into one expandable card', async ({ page }) => {
    await page.goto('/agents/coding%2Fcoder/sessions/session-tool-coalesce?scenario=happy');

    await expect(page.locator('.aui-user-message')).toContainText('Wait for the research child to finish');
    await expect(page.getByText('The child finished. Checking once more.')).toBeVisible();

    const countPill = page.locator('.aui-tool-call-count');
    await expect(countPill).toHaveCount(1);
    await expect(countPill).toHaveText('×3');

    // Folded group, wait-4, the refused call and wait-5.
    await expect(page.locator('.aui-tool-call')).toHaveCount(4);

    const groupCard = page.locator('.aui-tool-call', { has: countPill });
    const header = groupCard.locator('.aui-tool-call-header').first();
    await expect(header).toHaveAttribute('aria-expanded', 'false');
    await header.click();
    await expect(header).toHaveAttribute('aria-expanded', 'true');

    const members = groupCard.locator('.aui-tool-call-group [role="listitem"]');
    await expect(members).toHaveCount(3);

    // Each member expands to its own call and result.
    await members.first().locator('.aui-tool-call-header').click();
    await expect(members.first()).toContainText('pending (wait expired)');

    // Rows are untouched, so a reload folds the same way.
    await page.reload();
    await expect(page.locator('.aui-tool-call-count')).toHaveText('×3');
    await expect(page.locator('.aui-tool-call')).toHaveCount(4);
  });
});
