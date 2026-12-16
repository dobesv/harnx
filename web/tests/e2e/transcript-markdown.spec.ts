import { expect, test } from '@playwright/test';

test('transcript wraps plain text blocks and copies their original text', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.setViewportSize({ width: 700, height: 800 });
  await page.goto('/agents/coding%2Fcoder/sessions/session-1?scenario=happy');
  await expect(page.locator('.aui-assistant-message')).toContainText('Hello from mock session');

  const prose = [
    'Please follow these instructions. '.repeat(10) + 'Start with the existing plan.',
    'Reference: ' + 'a'.repeat(200),
    '',
    '  - Preserve the indentation on this line.',
  ].join('\n');
  const code = `const example = '${'a'.repeat(200)}';`;
  const message = `\`\`\`\n${prose}\n\`\`\`\n\n\`\`\`text\n${prose}\n\`\`\`\n\n\`\`\`javascript\n${code}\n\`\`\`\n\nReply in this session.`;
  await page.locator('.aui-composer-input').fill(message);
  await page.locator('.aui-composer-send').click();

  const entry = page.locator('.aui-user-message').last();
  const blocks = entry.locator('pre');
  await expect(blocks).toHaveCount(3);
  for (const block of [blocks.nth(0), blocks.nth(1)]) {
    await expect.poll(() => block.locator('code').textContent()).toBe(`${prose}\n`);
    await expect.poll(() => block.evaluate((pre) => pre.scrollWidth - pre.clientWidth)).toBe(0);
  }
  await expect.poll(() => blocks.nth(2).evaluate((pre) => pre.scrollWidth - pre.clientWidth)).toBeGreaterThan(0);
  await expect(entry.getByText('Reply in this session.', { exact: true })).toBeVisible();

  const buttons = entry.getByRole('button', { name: 'Copy', exact: true });
  await expect(buttons).toHaveCount(3);
  await buttons.nth(1).click();
  await expect(entry.getByRole('status').nth(1)).toHaveText('Copied');
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(`${prose}\n`);

  await buttons.nth(2).click();
  await expect(entry.getByRole('status').nth(2)).toHaveText('Copied');
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(`${code}\n`);
});
