import { test, expect } from '@playwright/test';

test('pending files can be previewed and removed only after confirmation', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  const input = page.locator('.aui-composer-input');
  await input.fill('Keep this draft');
  const chooserPromise = page.waitForEvent('filechooser');
  await page.getByRole('button', { name: 'Attach file' }).click();
  const chooser = await chooserPromise;
  await chooser.setFiles({ name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('Attachment preview content') });
  const pending = page.getByRole('group', { name: 'Pending attachments' });
  await expect(pending).toContainText('notes.txt');
  const listBox = await pending.boundingBox();
  const inputBox = await input.boundingBox();
  expect(listBox!.y + listBox!.height).toBeLessThanOrEqual(inputBox!.y);

  const view = page.getByRole('button', { name: 'View notes.txt' });
  await view.click();
  const dialog = page.getByRole('dialog', { name: 'notes.txt' });
  await expect(dialog).toContainText('Attachment preview content');
  const close = page.getByRole('button', { name: 'Close attachment preview' });
  await expect(close).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(dialog.getByRole('button', { name: 'Remove notes.txt' })).toBeFocused();
  await page.keyboard.press('Shift+Tab');
  await expect(close).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await expect(view).toBeFocused();

  page.once('dialog', (confirmation) => confirmation.dismiss());
  await page.getByRole('button', { name: 'Remove notes.txt' }).click();
  await expect(pending).toContainText('notes.txt');
  await view.click();
  page.once('dialog', (confirmation) => confirmation.accept());
  await dialog.getByRole('button', { name: 'Remove notes.txt' }).click();
  await expect(dialog).toBeHidden();
  await expect(pending).not.toContainText('notes.txt');
  await expect(input).toHaveValue('Keep this draft');
});

test('previewing an image leaves it attached for sending', async ({ page }) => {
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  const chooserPromise = page.waitForEvent('filechooser');
  await page.getByRole('button', { name: 'Attach file' }).click();
  await (await chooserPromise).setFiles({
    name: 'pixel.png', mimeType: 'image/png',
    buffer: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX1sAAAAASUVORK5CYII=', 'base64'),
  });
  await page.getByRole('button', { name: 'View pixel.png' }).click();
  const preview = page.getByRole('dialog').getByRole('img', { name: 'pixel.png' });
  await expect(preview).toBeVisible();
  await expect(preview).toHaveJSProperty('naturalWidth', 1);
  await page.keyboard.press('Escape');
  await expect(page.getByRole('group', { name: 'Pending attachments' })).toContainText('pixel.png');
});

for (const { name, type } of [
  { name: 'image.png', type: 'image/png' },
  { name: 'a-rather-long-file-name-that-needs-truncating.pdf', type: 'application/pdf' },
]) {
  test(`the chip for a pasted ${type} file keeps its parts from overlapping`, async ({ page }) => {
    await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
    await page.locator('.aui-composer-input').evaluate((input, file) => {
      const clipboardData = new DataTransfer();
      clipboardData.items.add(new File(['content'], file.name, { type: file.type }));
      input.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
    }, { name, type });

    const chip = page.locator('.aui-attachment');
    await expect(chip.getByText(name, { exact: true })).toBeVisible();
    // Measure what is drawn inside the thumbnail, not only its box: content
    // that is too wide spills over the file name without moving the layout.
    const { thumbContent, parts, bounds } = await chip.evaluate((element) => {
      const edges = (rect: DOMRect) => ({ left: rect.left, right: rect.right });
      const range = document.createRange();
      range.selectNodeContents(element.querySelector('.aui-attachment-thumb')!);
      return {
        thumbContent: edges(range.getBoundingClientRect()),
        parts: [...element.children].map((child) => edges(child.getBoundingClientRect())),
        bounds: edges(element.getBoundingClientRect()),
      };
    });
    expect(parts).toHaveLength(4);
    const [thumb, ...rest] = parts;
    expect(thumbContent.right).toBeGreaterThan(thumbContent.left);
    expect(thumbContent.left).toBeGreaterThanOrEqual(thumb.left);
    expect(thumbContent.right).toBeLessThanOrEqual(thumb.right);
    let previousRight = thumb.right;
    for (const part of rest) {
      expect(part.left).toBeGreaterThanOrEqual(previousRight);
      previousRight = part.right;
    }
    expect(previousRight).toBeLessThanOrEqual(bounds.right);
  });
}
