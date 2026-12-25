// SPDX-License-Identifier: MIT OR Apache-2.0

import { expect, test } from '@playwright/test';
import { controlPost, startCargoFixture } from './fixture.ts';

interface FixtureReady {
  proxy_url: string;
  public_base: string;
  compare_url: string;
  replica_a_url: string;
  replica_b_url: string;
  base_sha: string;
  feature_sha: string;
  plan_url: string;
  attachment_base: string;
  session_url: string;
}

type AgentFeedback = {
  generation: string;
  comments: { id: string; version: number; body: string }[];
};

type AgentResult<T> = { ok: boolean; body?: T; error?: string };

test('packaged UI under /review/ subpath across two replicas, OAuth, Pierre worker, SSE, and agent tools', async ({
  browser,
}) => {
  const fixture = await startCargoFixture<FixtureReady>('packaged_smoke_fixture');
  const { proxy_url: proxyUrl, compare_url: compareUrl, base_sha: baseSha, feature_sha: initialFeatureSha } =
    fixture.info;

  const context1 = await browser.newContext();
  const context2 = await browser.newContext();
  const contextBob = await browser.newContext();

  try {
    const page1 = await context1.newPage();
    const pageErrors: string[] = [];
    const failedResponses: string[] = [];
    const loadedUrls = new Map<string, { status: number; contentType: string }>();

    page1.on('pageerror', (err) => pageErrors.push(String(err)));
    page1.on('console', (msg) => {
      if (msg.type() === 'error') {
        const text = msg.text();
        if (
          !text.includes('status of 401') &&
          !text.includes('status of 410')
        ) {
          pageErrors.push(text);
        }
      }
    });
    page1.on('response', (resp) => {
      const url = resp.url();
      const status = resp.status();
      const ct = resp.headers()['content-type'] ?? '';
      loadedUrls.set(url, { status, contentType: ct });
      if (status >= 400 && !url.includes('/api/auth/session')) {
        failedResponses.push(`${status} ${url}`);
      }
    });

    // 1. Load nested compare URL unauthenticated, sign in via OAuth, and return to compare route
    await page1.goto(compareUrl);
    const signInLink = page1.getByRole('link', { name: /Sign in with GitHub/i }).first();
    await expect(signInLink).toBeVisible();

    await controlPost(proxyUrl, 'next-user', { user_id: 7 });
    await Promise.all([
      page1.waitForURL((url) => url.pathname === '/review/owner/repo/compare/main...feature/name'),
      signInLink.click(),
    ]);

    // 2. Verify JS, CSS, Pierre worker, API, and diff render loaded cleanly under /review/
    await expect(page1.getByText('@alice')).toBeVisible();
    await expect(page1.getByText('src.ts').first()).toBeVisible();
    await expect(page1.getByText('added.rs').first()).toBeVisible();
    await expect(page1.getByText('binary.bin').first()).toBeVisible();

    const openPrLink = page1.getByRole('link', { name: 'Open PR' });
    await expect(openPrLink).toHaveAttribute(
      'href',
      'https://github.com/owner/repo/compare/main...feature%2Fname?expand=1',
    );

    // Wait for Pierre shadow DOM and syntax highlighting worker
    const srcCard = page1.locator('section.rv-file-card[data-file-path="src.ts"]');
    await expect(srcCard.locator('diffs-container')).toBeVisible();
    await expect
      .poll(async () =>
        srcCard.locator('diffs-container').evaluate((el) => el.shadowRoot?.textContent ?? ''),
      )
      .toContain('line_2');

    // Interactive context expansion inside Pierre diff
    const beforeExpandedText = await srcCard
      .locator('diffs-container')
      .evaluate((el) => el.shadowRoot?.textContent ?? '');
    expect(beforeExpandedText).not.toContain('line_20');

    const expandButton = srcCard.locator('diffs-container').locator('[data-expand-button]').first();
    await expandButton.click();
    await expect
      .poll(async () =>
        srcCard.locator('diffs-container').evaluate((el) => el.shadowRoot?.textContent ?? ''),
      )
      .toContain('line_20');

    // Assert actual production assets & Pierre worker loaded with HTTP 200
    const entries = [...loadedUrls.entries()];
    expect(
      entries.some(
        ([u, r]) =>
          u.includes('/review/assets/index-') &&
          u.endsWith('.js') &&
          r.status === 200 &&
          r.contentType.includes('javascript'),
      ),
    ).toBe(true);
    expect(
      entries.some(
        ([u, r]) =>
          u.includes('/review/assets/index-') &&
          u.endsWith('.css') &&
          r.status === 200 &&
          r.contentType.includes('css'),
      ),
    ).toBe(true);
    expect(
      entries.some(
        ([u, r]) =>
          u.includes('/review/assets/pierreWorker-') &&
          u.endsWith('.js') &&
          r.status === 200 &&
          r.contentType.includes('javascript'),
      ),
    ).toBe(true);
    expect(
      entries.some(([u, r]) => u.includes('/review/api/compare') && r.status === 200),
    ).toBe(true);
    expect(
      entries.some(([u, r]) => u.includes('/review/api/file') && r.status === 200),
    ).toBe(true);
    await expect(page1.getByText('Live')).toBeVisible();

    // Split <-> Unified toggle
    await page1.getByRole('button', { name: 'Unified' }).click();
    await expect(page1.getByRole('button', { name: 'Unified' })).toHaveAttribute('aria-pressed', 'true');
    await page1.getByRole('button', { name: 'Split' }).click();

    // 3. Create a file-level comment on added.rs and a line comment on src.ts
    const addedCard = page1.locator('section.rv-file-card[data-file-path="added.rs"]');
    await addedCard.getByRole('button', { name: 'Comment on file' }).click();
    await addedCard.getByLabel(/File comment on added\.rs/i).fill('Alice file feedback on added.rs');
    await addedCard.getByRole('button', { name: 'Save comment' }).click();
    await expect(addedCard.getByText('Alice file feedback on added.rs')).toBeVisible();

    // Click line 2 number gutter in Pierre to create a line comment
    await srcCard.locator('diffs-container').locator('[data-column-number="2"]').last().click();
    const lineComposer = srcCard.getByLabel(/Comment on (New|Old) L2/i);
    await expect(lineComposer).toBeVisible();
    await lineComposer.fill('Alice line 2 feedback');
    await srcCard.getByRole('button', { name: 'Save comment' }).click();
    await expect(srcCard.getByText('Alice line 2 feedback')).toBeVisible();

    // Mark added.rs as Viewed (also collapses it)
    await addedCard.getByLabel('Viewed').check();
    await expect(page1.getByLabel('1 of 3 viewed')).toBeVisible();
    await expect(addedCard).toHaveClass(/is-collapsed/);

    // 4. Switch proxy to Replica B (independent cold Git cache, shared NATS)
    await controlPost(proxyUrl, 'switch', { replica: 'b' });

    // Second browser context (Alice Device 2) hits Replica B
    const page2 = await context2.newPage();
    await page2.goto(compareUrl);
    await controlPost(proxyUrl, 'next-user', { user_id: 7 });
    await Promise.all([
      page2.waitForURL((url) => url.pathname === '/review/owner/repo/compare/main...feature/name'),
      page2.getByRole('link', { name: /Sign in with GitHub/i }).first().click(),
    ]);
    await expect(page2.getByLabel('1 of 3 viewed')).toBeVisible();
    const addedCard2 = page2.locator('section.rv-file-card[data-file-path="added.rs"]');
    await expect(addedCard2).toHaveClass(/is-collapsed/);
    await addedCard2.getByRole('button', { name: 'Expand added.rs' }).click();
    await expect(page2.getByText('Alice file feedback on added.rs')).toBeVisible();
    await expect(page2.getByText('Alice line 2 feedback')).toBeVisible();

    // Third browser context as Bob (user 8) sees Alice's unsubmitted comments without edit rights
    const pageBob = await contextBob.newPage();
    await pageBob.goto(compareUrl);
    await controlPost(proxyUrl, 'next-user', { user_id: 8 });
    await Promise.all([
      pageBob.waitForURL((url) => url.pathname === '/review/owner/repo/compare/main...feature/name'),
      pageBob.getByRole('link', { name: /Sign in with GitHub/i }).first().click(),
    ]);
    await expect(pageBob.getByText('@bob')).toBeVisible();
    await expect(pageBob.getByText('Alice file feedback on added.rs')).toBeVisible();
    await expect(pageBob.getByRole('button', { name: 'Edit' })).toHaveCount(0);
    await expect(pageBob.getByLabel('0 of 3 viewed')).toBeVisible();

    // 5. Alice Device 1 opens an edit draft, Device 2 submits -> Device 1 updates live via SSE & preserves draft!
    await srcCard.getByRole('button', { name: 'Edit' }).click();
    const editBox = srcCard.getByLabel('Edit comment');
    await editBox.fill('Unsaved local edit draft');

    await page2.getByRole('button', { name: /Submit feedback \(2\)/i }).click();
    await expect(page2.getByText(/Ready \(2 selected\)/i)).toBeVisible();
    // Device 1 and Bob receive Submit readiness via SSE, and Device 1's edit draft stays intact
    await expect(page1.getByText(/Ready \(2 selected\)/i)).toBeVisible();
    await expect(pageBob.getByText('@alice: 2 comments')).toBeVisible();
    await expect(editBox).toHaveValue('Unsaved local edit draft');
    await srcCard.getByRole('button', { name: 'Cancel' }).click();

    // An agent's feedback read next to Replica B sees only the submitted feedback.
    const feedbackRes = await controlPost<AgentResult<AgentFeedback>>(proxyUrl, 'agent', {
      tool: 'feedback',
      head_sha: initialFeatureSha,
      replica: 'b',
    });
    expect(feedbackRes.error).toBeUndefined();
    const feedback = feedbackRes.body!;
    expect(feedback.comments.map((c) => c.body)).toContain('Alice file feedback on added.rs');
    const targetComment =
      feedback.comments.find((c) => c.body === 'Alice line 2 feedback') ?? feedback.comments[0];

    // An agent reply next to Replica B and completion next to Replica A reach Device 1 live via SSE.
    const replyRes = await controlPost<AgentResult<unknown>>(proxyUrl, 'agent', {
      tool: 'reply',
      head_sha: initialFeatureSha,
      args: {
        generation: feedback.generation,
        comment_id: targetComment.id,
        version: targetComment.version,
        body: 'Bot handled feedback via the agent tools',
      },
      replica: 'b',
    });
    expect(replyRes.error).toBeUndefined();

    await expect(page1.getByText('Bot handled feedback via the agent tools')).toBeVisible();

    const resolveRes = await controlPost<AgentResult<unknown>>(proxyUrl, 'agent', {
      tool: 'resolve',
      head_sha: initialFeatureSha,
      args: {
        generation: feedback.generation,
        comment_id: targetComment.id,
        version: targetComment.version + 1,
        completed: true,
      },
      replica: 'a',
    });
    expect(resolveRes.error).toBeUndefined();
    await expect(page2.getByText('Completed').first()).toBeVisible();

    // 6. PR view link shows when PR exists
    await controlPost(proxyUrl, 'set-pr', { pr: { number: 77, state: 'open' } });
    await page1.reload();
    const viewPr = page1.getByRole('link', { name: 'PR #77 (open)' });
    await expect(viewPr).toHaveAttribute('href', 'https://github.com/owner/repo/pull/77');

    // 7. Viewed state resets when a new commit changes head SHA (and src.ts is unviewed & expanded)
    await page1.locator('section.rv-file-card[data-file-path="src.ts"]').getByLabel('Viewed').check();
    await expect(page1.getByLabel('2 of 3 viewed')).toBeVisible();
    await controlPost(proxyUrl, 'push-new-commit', {});
    await page1.reload();
    await expect(page1.getByLabel('0 of 3 viewed')).toBeVisible();
    await expect(
      page1.locator('section.rv-file-card[data-file-path="src.ts"]'),
    ).not.toHaveClass(/is-collapsed/);

    // Responsive mobile sidebar drawer open & Escape close
    await page1.setViewportSize({ width: 375, height: 812 });
    await page1.getByRole('button', { name: 'Show changed files sidebar' }).click();
    await expect(page1.locator('#rv-file-tree-sidebar')).toHaveClass(/is-open/);
    await page1.keyboard.press('Escape');
    await expect(page1.locator('#rv-file-tree-sidebar')).not.toHaveClass(/is-open/);
    await page1.setViewportSize({ width: 1280, height: 800 });

    // 8. Retained annotations stay readable when snapshot code becomes 410 snapshot_unavailable
    const pinnedOldUrl = `${proxyUrl}/review/owner/repo/compare/${baseSha}...${initialFeatureSha}?repo_id=42&base_label=main&head_label=feature%2Fname`;
    await page1.goto(pinnedOldUrl);
    await expect(page1.getByLabel('2 of 3 viewed')).toBeVisible();
    await page1.getByRole('button', { name: 'Expand src.ts' }).click();
    await expect(
      page1.locator('section.rv-file-card[data-file-path="src.ts"] diffs-container'),
    ).toBeVisible();
    await expect(page1.getByText('Alice line 2 feedback')).toBeVisible();
    await controlPost(proxyUrl, 'force-push-and-gc', {});
    await page1.reload();
    await expect(page1.getByText(/snapshot_unavailable/i)).toBeVisible();
    await expect(page1.getByText('Alice file feedback on added.rs')).toBeVisible();
    await expect(page1.getByText('Alice line 2 feedback')).toBeVisible();

    // 9. Sign out clears protected state and returns to GitHub sign-in prompt
    await page1.getByRole('button', { name: 'Sign out' }).click();
    await expect(page1.getByRole('link', { name: /Sign in with GitHub/i }).first()).toBeVisible();
    await expect(page1.getByText('@alice')).toHaveCount(0);
    await expect(page1.getByText('Alice file feedback on added.rs')).toHaveCount(0);
    await expect(page1.getByText('Alice line 2 feedback')).toHaveCount(0);

    expect(pageErrors).toEqual([]);
    expect(failedResponses.filter((msg) => !msg.startsWith('410 '))).toEqual([]);
  } finally {
    await context1.close();
    await context2.close();
    await contextBob.close();
    await fixture.stop();
  }
});

test('hosted plan review: signed-out tokenized link under /review/ signs in and returns, attachments load from their own origin, mockups cannot read the session', async ({
  browser,
}) => {
  const fixture = await startCargoFixture<FixtureReady>('packaged_smoke_fixture');
  const {
    proxy_url: proxyUrl,
    attachment_base: attachmentBase,
    session_url: sessionUrl,
  } = fixture.info;
  const context = await browser.newContext();
  try {
    const linked = await controlPost<AgentResult<{ url: string; generation: string }>>(
      proxyUrl,
      'link-plan',
      {},
    );
    expect(linked.error).toBeUndefined();
    const link = new URL(linked.body?.url ?? '');
    expect(link.pathname).toMatch(/^\/review\/plans\//);
    const token = link.searchParams.get('token');
    expect(token).toMatch(/^[A-Za-z0-9_-]{20,}$/);
    const generation = linked.body?.generation ?? '';

    const page = await context.newPage();
    const pageErrors: string[] = [];
    page.on('pageerror', (err) => pageErrors.push(String(err)));

    // Signed out: the shell loads and offers sign-in; login and callback come back to the
    // same tokenized plan URL.
    await page.goto(link.href);
    const signIn = page.getByRole('link', { name: /Sign in with GitHub/i }).first();
    await expect(signIn).toBeVisible();
    await controlPost(proxyUrl, 'next-user', { user_id: 7 });
    await Promise.all([
      page.waitForURL(
        (url) => url.pathname === link.pathname && url.searchParams.get('token') === token,
      ),
      signIn.click(),
    ]);
    await expect(page.getByText('@alice')).toBeVisible();
    const planCard = page.getByRole('region', { name: /Plan: Hosted Plan E2E/i });
    await expect(planCard).toBeVisible();

    // The raster preview comes from the attachment host and decodes under the plan shell CSP.
    const image = page.locator('img.rv-attachment-image');
    await expect(image).toHaveCount(1);
    const imageSrc = (await image.getAttribute('src')) ?? '';
    expect(imageSrc.startsWith(attachmentBase)).toBe(true);
    expect(imageSrc).not.toContain(token ?? '');
    expect(imageSrc).toContain('/media/pantheon%2Fdaedalus/ayHost/');
    await expect
      .poll(() => image.evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth))
      .toBeGreaterThan(0);

    // On a phone-sized screen, the card's label and its preview both open the image itself.
    const desktopSize = page.viewportSize();
    await page.setViewportSize({ width: 375, height: 812 });
    const imageCard = page.getByRole('region', { name: /^Attachment / }).filter({ has: image });
    for (const target of [imageCard.getByText('opens in new tab', { exact: true }), image]) {
      const [imageTab] = await Promise.all([context.waitForEvent('page'), target.click()]);
      await imageTab.waitForLoadState();
      expect(imageTab.url()).toBe(imageSrc);
      expect(await imageTab.evaluate(() => document.contentType)).toBe('image/png');
      await imageTab.close();
    }
    if (desktopSize) await page.setViewportSize(desktopSize);

    // The parent reads its own authenticated session.
    const parentSession = await page.evaluate(async (url) => {
      const response = await fetch(url, { credentials: 'include' });
      return { status: response.status, body: await response.text() };
    }, sessionUrl);
    expect(parentSession.status).toBe(200);
    expect(parentSession.body).toContain('alice');

    // The HTML mockup opens in a new tab on the attachment host: its script runs, but from its
    // opaque origin it can't read that same session endpoint. A sibling attachment loads by
    // relative URL under the same credential prefix.
    const sidebar = page.getByRole('navigation', { name: 'Plan items navigation' });
    const htmlLink = sidebar.locator('section', { hasText: 'Attachments' }).getByRole('link');
    const htmlHref = (await htmlLink.getAttribute('href')) ?? '';
    expect(htmlHref.startsWith(attachmentBase)).toBe(true);
    const [mockup] = await Promise.all([context.waitForEvent('page'), htmlLink.click()]);
    await mockup.waitForLoadState();
    await expect(mockup.locator('#script-ran')).toHaveText('yes');
    await expect(mockup.locator('#session-read')).toHaveText('blocked');
    expect(await mockup.evaluate(() => self.origin)).toBe('null');
    await expect
      .poll(() =>
        mockup
          .locator('#sibling')
          .evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth),
      )
      .toBeGreaterThan(0);
    await mockup.close();

    // Comment and submit; the agent session reads it as feedback from @alice.
    await planCard.getByRole('button', { name: 'Comment on item' }).click();
    await planCard.getByLabel(/Item comment on/i).fill('Hosted plan feedback from Playwright');
    await planCard.getByRole('button', { name: 'Save comment' }).click();
    await expect(planCard.getByText('Hosted plan feedback from Playwright')).toBeVisible();
    await page.getByRole('button', { name: 'Submit 1 to agent' }).click();
    await expect(page.getByText('Ready (1 selected)')).toBeVisible();
    await expect
      .poll(async () => {
        const feedback = await controlPost<AgentResult<unknown>>(proxyUrl, 'plan-feedback', { generation });
        return JSON.stringify(feedback);
      })
      .toContain('Hosted plan feedback from Playwright');
    const feedback = JSON.stringify(
      await controlPost<AgentResult<unknown>>(proxyUrl, 'plan-feedback', { generation }),
    );
    expect(feedback).toContain('alice');
    expect(feedback).not.toContain(token ?? '');

    // Without the token the plan API answers not found, and the plan stays hidden.
    const bare = await context.newPage();
    const bareApi = bare.waitForResponse((resp) => resp.url().includes('/api/plans/'));
    await bare.goto(`${link.origin}${link.pathname}`);
    expect((await bareApi).status()).toBe(404);
    await expect(bare.getByRole('region', { name: /Plan: Hosted Plan E2E/i })).toHaveCount(0);
    await bare.close();

    expect(pageErrors).toEqual([]);
  } finally {
    await context.close();
    await fixture.stop();
  }
});
