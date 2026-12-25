// SPDX-License-Identifier: MIT OR Apache-2.0

import { expect, test } from '@playwright/test';
import { controlPost, startCargoFixture } from './fixture.ts';

interface PlanFixtureReady {
  base_url: string;
  control_url: string;
  plan_url: string;
  task_url: string;
  note_url: string;
  html_attachment_url: string;
}

interface LinkPlanResponse {
  plan_url: string;
  url: string;
  generation: string;
}

interface ReplyResponse {
  ok: boolean;
  version: number;
}

test('local-mode plan review opens linked URL, opens HTML attachments directly via sidebar and rendered Markdown, comments on item/lines/attachment, edits/deletes, submits, and refreshes agent reply/resolution/stale state', async ({
  browser,
}) => {
  const fixture = await startCargoFixture<PlanFixtureReady>('local_plan_fixture');
  try {
    const { control_url: controlUrl, plan_url: planUrl } = fixture.info;

    const context = await browser.newContext();
    try {
      const linked = await controlPost<LinkPlanResponse>(controlUrl, 'link-plan', {});
      expect(linked.plan_url).toBe(planUrl);
      expect(linked.url).toContain('/plans/');
      expect(linked.url).toContain('%252F');
      // The link carries the plan's token; the plan API answers nothing without it.
      const token = new URL(linked.url).searchParams.get('token');
      expect(token).toMatch(/^[A-Za-z0-9_-]{20,}$/);

      const page = await context.newPage();
      const pageErrors: string[] = [];
      const failedResponses: string[] = [];

      page.on('pageerror', (err) => pageErrors.push(String(err)));
      page.on('response', (resp) => {
        if (resp.status() >= 400) {
          failedResponses.push(`${resp.status()} ${resp.url()}`);
        }
      });

      await page.goto(linked.url);

      await expect(page.getByText('@service-owner')).toBeVisible();
      await expect(page.getByRole('region', { name: /Plan: Local Plan E2E/i })).toBeVisible();
      await expect(page.locator('.rv-badge', { hasText: /^local$/ })).toHaveCount(0);
      await expect(page.getByRole('button', { name: /Sign out/i })).toHaveCount(0);

      // Sidebar grouped Plan / Tasks / Notes / Attachments
      const sidebar = page.getByRole('navigation', { name: 'Plan items navigation' });
      await expect(sidebar.getByRole('heading', { name: 'Plan' })).toBeVisible();
      await expect(sidebar.getByRole('heading', { name: 'Tasks' })).toBeVisible();
      await expect(sidebar.getByRole('heading', { name: 'Notes' })).toBeVisible();
      await expect(sidebar.getByRole('heading', { name: 'Attachments' })).toBeVisible();

      // HTML attachment is NOT embedded in an iframe; no extra tab opens automatically on load
      await expect(page.locator('iframe.rv-attachment-iframe')).toHaveCount(0);
      expect(context.pages()).toHaveLength(1);
      const attachmentCard = page.getByRole('region', { name: /Attachment /i });
      await expect(attachmentCard.getByText('opens in new tab')).toBeVisible();
      await expect(attachmentCard.getByText(/Preview not available/i)).toHaveCount(0);

      // Default source mode: sidebar HTML link opens original HTML in a new tab with working JS
      const sidebarHtmlLink = sidebar.locator('section', { hasText: 'Attachments' }).getByRole('link');
      await expect(sidebarHtmlLink).toHaveAttribute('target', '_blank');
      await expect(sidebarHtmlLink).toHaveAttribute('rel', 'noopener noreferrer');
      // Attachments come from their own origin (the attachment port), never the review origin.
      const htmlHref = new URL((await sidebarHtmlLink.getAttribute('href')) ?? '');
      expect(htmlHref.origin).not.toBe(new URL(linked.url).origin);
      expect(htmlHref.pathname).toContain('/media/');
      expect(htmlHref.href).not.toContain(token ?? '');
      const [sidebarTab] = await Promise.all([
        context.waitForEvent('page'),
        sidebarHtmlLink.click(),
      ]);
      sidebarTab.on('pageerror', (err) => pageErrors.push(String(err)));
      await sidebarTab.waitForLoadState();
      await expect(sidebarTab.locator('#mockup-text')).toHaveText('Interactive HTML mockup content');
      await expect(sidebarTab.locator('#mockup-status')).toHaveText('idle');
      await sidebarTab.locator('#mockup-action').click();
      await expect(sidebarTab.locator('#mockup-status')).toHaveText('clicked');
      // Its scripts run in an opaque sandboxed origin: no cookies, no reach into the review page.
      expect(await sidebarTab.evaluate(() => self.origin)).toBe('null');
      expect(await sidebarTab.evaluate(() => window.opener)).toBeNull();
      await sidebarTab.close();
      await expect(sidebarHtmlLink).toBeFocused();

      // Mobile viewport: activating HTML sidebar link opens new tab, closes drawer, and restores focus to Items button;
      // activating a sidebar item button retains card-focus path
      await page.setViewportSize({ width: 375, height: 812 });
      // The sidebar is hidden here, so the attachment card itself has to open the attachment.
      const [cardTab] = await Promise.all([
        context.waitForEvent('page'),
        attachmentCard.getByText('opens in new tab').click(),
      ]);
      cardTab.on('pageerror', (err) => pageErrors.push(String(err)));
      await cardTab.waitForLoadState();
      await expect(cardTab.locator('#mockup-text')).toHaveText('Interactive HTML mockup content');
      await cardTab.close();
      const itemsButton = page.getByRole('button', { name: /Show plan items sidebar/i });
      await itemsButton.click();
      await expect(page.locator('#rv-plan-sidebar')).toHaveClass(/is-open/);
      const [mobileClickTab] = await Promise.all([
        context.waitForEvent('page'),
        sidebarHtmlLink.click(),
      ]);
      mobileClickTab.on('pageerror', (err) => pageErrors.push(String(err)));
      await mobileClickTab.waitForLoadState();
      await expect(mobileClickTab.locator('#mockup-status')).toHaveText('idle');
      await mobileClickTab.locator('#mockup-action').click();
      await expect(mobileClickTab.locator('#mockup-status')).toHaveText('clicked');
      await expect(page.locator('#rv-plan-sidebar')).not.toHaveClass(/is-open/);
      await expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      await expect(itemsButton).toBeFocused();
      await mobileClickTab.close();
      await expect(itemsButton).toBeFocused();

      await itemsButton.click();
      await expect(page.locator('#rv-plan-sidebar')).toHaveClass(/is-open/);
      await sidebarHtmlLink.focus();
      const [mobileKeyTab] = await Promise.all([
        context.waitForEvent('page'),
        page.keyboard.press('Enter'),
      ]);
      mobileKeyTab.on('pageerror', (err) => pageErrors.push(String(err)));
      await mobileKeyTab.waitForLoadState();
      await mobileKeyTab.close();
      await expect(page.locator('#rv-plan-sidebar')).not.toHaveClass(/is-open/);
      await expect(itemsButton).toHaveAttribute('aria-expanded', 'false');
      await expect(itemsButton).toBeFocused();

      await itemsButton.click();
      await sidebar.getByRole('button', { name: /Build UI component/i }).click();
      await expect(page.locator('#rv-plan-sidebar')).not.toHaveClass(/is-open/);
      await expect(page.getByRole('region', { name: /Task: Build UI component/i })).toBeFocused();
      await page.setViewportSize({ width: 1280, height: 720 });

      // Toggle Rendered / Source on Plan card and open HTML attachment via rendered Markdown CID link
      const planCard = page.getByRole('region', { name: /Plan: Local Plan E2E/i });
      await planCard.getByRole('button', { name: 'Rendered' }).click();
      await expect(planCard.getByRole('heading', { name: 'Local Plan E2E' })).toBeVisible();
      await expect(planCard.getByText(/created_at:/)).toHaveCount(0);
      const markdownHtmlLink = planCard.getByRole('link', { name: 'Plan HTML Mockup' });
      await expect(markdownHtmlLink).toHaveAttribute('target', '_blank');
      await expect(markdownHtmlLink).toHaveAttribute('rel', 'noopener noreferrer');
      const [markdownTab] = await Promise.all([
        context.waitForEvent('page'),
        markdownHtmlLink.click(),
      ]);
      markdownTab.on('pageerror', (err) => pageErrors.push(String(err)));
      await markdownTab.waitForLoadState();
      await expect(markdownTab.locator('#mockup-status')).toHaveText('idle');
      await markdownTab.locator('#mockup-action').click();
      await expect(markdownTab.locator('#mockup-status')).toHaveText('clicked');
      await markdownTab.close();
      await planCard.getByRole('button', { name: 'Source' }).click();

      // 1. Whole-item comment on Note card
      const noteCard = page.getByRole('region', { name: /Note: /i });
      await noteCard.getByRole('button', { name: 'Comment on item' }).click();
      await noteCard.getByLabel(/Item comment on/i).fill('Whole-note comment from Playwright');
      await noteCard.getByRole('button', { name: 'Save comment' }).click();
      await expect(noteCard.getByText('Whole-note comment from Playwright')).toBeVisible();

      // 2. Line-range comment on Task card (Task line 1 .. Task line 2)
      const taskCard = page.getByRole('region', { name: /Task: Build UI component/i });
      const line1Row = taskCard.locator('.rv-plan-line', { hasText: 'Task line 1' });
      const line2Row = taskCard.locator('.rv-plan-line', { hasText: 'Task line 2' });
      const line1Num = await line1Row.getAttribute('data-line-number');
      const line2Num = await line2Row.getAttribute('data-line-number');
      expect(line1Num).toBeTruthy();
      expect(line2Num).toBeTruthy();
      await line1Row.locator('button.rv-plan-line-num').click();
      await line2Row.locator('button.rv-plan-line-num').click({ modifiers: ['Shift'] });
      await taskCard.getByLabel(`Comment on L${line1Num}–L${line2Num}`).fill('Task lines 1-2 feedback');
      await taskCard.getByRole('button', { name: 'Save comment' }).click();
      await expect(taskCard.getByText('Task lines 1-2 feedback')).toBeVisible();

      // 3. Attachment comment on HTML attachment card (remains usable without embedded HTML frame)
      await attachmentCard.getByRole('button', { name: 'Comment on attachment' }).click();
      await attachmentCard.getByLabel(/Attachment comment on/i).fill('Attachment mockup feedback');
      await attachmentCard.getByRole('button', { name: 'Save comment' }).click();
      await expect(attachmentCard.getByText('Attachment mockup feedback')).toBeVisible();

      // Submit all 3 comments to agent
      await page.getByRole('button', { name: 'Submit 3 to agent' }).click();
      await expect(page.getByText('Ready (3 selected)')).toBeVisible();

      // Extract the line-range comment ID and run real reviews_reply + reviews_resolve + task edit
      const taskThread = taskCard.locator('article[data-comment-id]', {
        hasText: 'Task lines 1-2 feedback',
      });
      const commentId = await taskThread.getAttribute('data-comment-id');
      expect(commentId).toBeTruthy();

      const replyResult = await controlPost<ReplyResponse>(controlUrl, 'reply', {
        plan_url: planUrl,
        comment_id: commentId,
        generation: linked.generation,
        version: 1,
        body: 'Agent addressed lines 1-2.',
      });
      expect(replyResult.ok).toBe(true);

      await controlPost(controlUrl, 'resolve', {
        plan_url: planUrl,
        comment_id: commentId,
        generation: linked.generation,
        version: replyResult.version,
        completed: true,
      });

      await controlPost(controlUrl, 'update-task', {
        find: 'Task line 2',
        replace: 'Task line 2 revised',
      });

      // Click Refresh and verify agent reply, resolution, and detached stale quote are displayed
      // without mounting any HTML iframe or opening tabs automatically
      await page.getByRole('button', { name: 'Refresh' }).click();
      await expect(page.locator('iframe.rv-attachment-iframe')).toHaveCount(0);
      expect(context.pages()).toHaveLength(1);
      await expect(taskCard.getByText('Agent addressed lines 1-2.')).toBeVisible();
      await expect(taskThread.getByText('Completed')).toBeVisible();
      await expect(taskThread.getByText('Item changed since comment')).toBeVisible();
      await expect(taskThread.getByLabel('Stored quoted lines')).toContainText('Task line 2');
      await expect(
        taskCard.locator('.rv-file-annotations article[data-comment-id]', {
          hasText: 'Task lines 1-2 feedback',
        }),
      ).toBeVisible();
      await expect(
        taskCard.locator('.rv-plan-inline-thread article[data-comment-id]', {
          hasText: 'Task lines 1-2 feedback',
        }),
      ).toHaveCount(0);

      // Edit and delete an existing comment on Note card against the real local server
      const initialNoteThread = noteCard.locator('article[data-comment-id]', {
        hasText: 'Whole-note comment from Playwright',
      });
      const noteCommentId = await initialNoteThread.getAttribute('data-comment-id');
      expect(noteCommentId).toBeTruthy();
      const noteThread = noteCard.locator(`article[data-comment-id="${noteCommentId}"]`);
      await noteThread.getByRole('button', { name: 'Edit' }).click();
      await noteThread.getByLabel('Edit comment').fill('Whole-note comment edited');
      await noteThread.getByRole('button', { name: 'Save edit' }).click();
      await expect(noteCard.getByText('Whole-note comment edited')).toBeVisible();

      await noteThread.getByRole('button', { name: 'Delete' }).click();
      await noteThread.getByRole('button', { name: 'Confirm delete' }).click();
      await expect(noteCard.getByText('Whole-note comment edited')).toHaveCount(0);

      expect(pageErrors).toEqual([]);
      expect(failedResponses).toEqual([]);

      // The same page without the token: the shell loads, the plan API says not found.
      const bare = await context.newPage();
      const bareApi = bare.waitForResponse((resp) => resp.url().includes('/api/plans/'));
      await bare.goto(linked.url.split('?')[0]);
      expect((await bareApi).status()).toBe(404);
      await expect(bare.getByRole('region', { name: /Plan: Local Plan E2E/i })).toHaveCount(0);
      await bare.close();
    } finally {
      await context.close();
    }
  } finally {
    await fixture.stop();
  }
});
