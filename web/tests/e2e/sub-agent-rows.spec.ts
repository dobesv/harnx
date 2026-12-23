import { test, expect, type Locator, type Page } from '@playwright/test';

// The mock session holds a finished, a running and an awaiting-approval
// sub-agent, each with a namespaced agent name and a UUID session id.
async function openSubAgentRows(page: Page, viewport: { width: number; height: number }) {
  await page.setViewportSize(viewport);
  await page.goto('/agents/coding%2Fcoder/sessions/session-sub-agent-rows?scenario=happy');
  const rows = page.locator('.aui-sub-agent-row');
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toHaveAttribute('data-status', 'done');
  await expect(rows.nth(1)).toHaveAttribute('data-status', 'running');
  await expect(rows.nth(2)).toHaveAttribute('data-status', 'awaiting_approval');
  await expect(rows.nth(1).getByRole('button', { name: /^Stop/ })).toBeVisible();
  await expect(rows.nth(2).getByRole('button', { name: 'Approve' })).toBeVisible();
  return rows;
}

function measureRow(row: Locator) {
  return row.evaluate((element) => {
    const box = (target: Element) => {
      const { left, right, top, bottom } = target.getBoundingClientRect();
      return { left, right, top, bottom };
    };
    const lineCount = (selector: string) => {
      const range = document.createRange();
      range.selectNodeContents(element.querySelector(selector)!);
      return new Set(Array.from(range.getClientRects(), (rect) => Math.round(rect.top))).size;
    };
    return {
      row: box(element),
      identity: box(element.querySelector('.aui-sub-agent-identity')!),
      status: box(element.querySelector('.aui-sub-agent-status')!),
      buttons: Array.from(
        element.querySelectorAll(':scope > .aui-sub-agent-open, :scope > .aui-sub-agent-stop'),
        box,
      ),
      controls: Array.from(element.querySelectorAll('a, button, input'), box),
      nameLines: lineCount('.aui-sub-agent-name'),
      sessionLines: lineCount('.aui-sub-agent-session'),
    };
  });
}

function overlaps(
  a: { left: number; right: number; top: number; bottom: number },
  b: { left: number; right: number; top: number; bottom: number },
) {
  return a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
}

test.describe('Sub-agent rows', () => {
  for (const viewport of [
    { width: 320, height: 568 },
    { width: 360, height: 740 },
    { width: 390, height: 844 },
    { width: 640, height: 900 },
  ]) {
    test(`put the status and buttons under the identity at ${viewport.width}px`, async ({ page }) => {
      const rows = await openSubAgentRows(page, viewport);

      for (let index = 0; index < 3; index += 1) {
        const { row, identity, status, buttons, controls, nameLines, sessionLines } =
          await measureRow(rows.nth(index));

        expect(nameLines).toBe(1);
        // Whether a UUID fits one line of a phone-width row depends on the font.
        expect(sessionLines).toBeLessThanOrEqual(2);

        // The status and the buttons share one line below the identity.
        expect(status.top).toBeGreaterThanOrEqual(identity.bottom);
        expect(buttons).toHaveLength(index === 0 ? 1 : 2);
        for (const button of buttons) {
          expect(button.top).toBeGreaterThanOrEqual(identity.bottom);
          expect(button.top).toBeLessThan(status.bottom);
          expect(button.bottom).toBeGreaterThan(status.top);
          expect(button.left).toBeGreaterThanOrEqual(status.right);
        }

        for (const control of controls) {
          expect(control.left).toBeGreaterThanOrEqual(row.left);
          expect(control.right).toBeLessThanOrEqual(row.right);
          expect(controls.filter((other) => overlaps(control, other))).toEqual([control]);
        }
        expect(row.left).toBeGreaterThanOrEqual(0);
        expect(row.right).toBeLessThanOrEqual(viewport.width);
      }

      const overflow = await page.evaluate(() => {
        const thread = document.querySelector('.aui-thread-viewport')!;
        const root = document.documentElement;
        return Math.max(thread.scrollWidth - thread.clientWidth, root.scrollWidth - root.clientWidth);
      });
      expect(overflow).toBeLessThanOrEqual(0);
    });
  }

  test('keep the status and buttons beside the identity on a wide screen', async ({ page }) => {
    const rows = await openSubAgentRows(page, { width: 1280, height: 720 });

    const { identity, status, buttons } = await measureRow(rows.nth(1));
    for (const box of [status, ...buttons]) {
      expect(box.left).toBeGreaterThanOrEqual(identity.right);
      expect(box.top).toBeLessThan(identity.bottom);
    }
  });
});
