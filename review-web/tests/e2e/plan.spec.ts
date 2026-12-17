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

test('local-mode plan review opens linked URL, comments on item/lines/attachment, edits/deletes, previews sandboxed HTML iframe, submits, and refreshes agent reply/resolution/stale state', async ({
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
      await expect(page.getByText('local', { exact: true })).toBeVisible();
      await expect(page.getByRole('button', { name: /Sign out/i })).toHaveCount(0);

      // Sidebar grouped Plan / Tasks / Notes / Attachments
      const sidebar = page.getByRole('navigation', { name: 'Plan items navigation' });
      await expect(sidebar.getByRole('heading', { name: 'Plan' })).toBeVisible();
      await expect(sidebar.getByRole('heading', { name: 'Tasks' })).toBeVisible();
      await expect(sidebar.getByRole('heading', { name: 'Notes' })).toBeVisible();
      await expect(sidebar.getByRole('heading', { name: 'Attachments' })).toBeVisible();

      // Sandboxed HTML attachment iframe renders fixture content without executing scripts
      const iframe = page.locator('iframe.rv-attachment-iframe');
      await expect(iframe).toBeVisible();
      await expect(iframe).toHaveAttribute('sandbox', '');
      const frame = page.frameLocator('iframe.rv-attachment-iframe');
      await expect(frame.locator('#mockup-text')).toHaveText('Sandboxed HTML preview content');
      await expect(frame.locator('body')).not.toHaveAttribute('data-script-ran', '1');
      const injected = await page.evaluate(
        () => (window as unknown as { __injected?: boolean }).__injected,
      );
      expect(injected).toBeUndefined();

      // Toggle Rendered / Source on Plan card
      const planCard = page.getByRole('region', { name: /Plan: Local Plan E2E/i });
      await planCard.getByRole('button', { name: 'Rendered' }).click();
      await expect(planCard.getByRole('heading', { name: 'Local Plan E2E' })).toBeVisible();
      await expect(planCard.getByText(/created_at:/)).toHaveCount(0);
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

      // 3. Attachment comment on HTML attachment card
      const attachmentCard = page.getByRole('region', { name: /Attachment /i });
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
      await page.getByRole('button', { name: 'Refresh' }).click();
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
    } finally {
      await context.close();
    }
  } finally {
    await fixture.stop();
  }
});
