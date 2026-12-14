// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { expect, test } from '@playwright/test';

interface FixtureReady {
  proxy_url: string;
  public_base: string;
  compare_url: string;
  replica_a_url: string;
  replica_b_url: string;
  base_sha: string;
  feature_sha: string;
}

interface StartedFixture {
  info: FixtureReady;
  stop: () => Promise<void>;
}

function resolveFixtureBinary(workspaceRoot: string, env: NodeJS.ProcessEnv): string {
  const output = execFileSync(
    'cargo',
    [
      'build',
      '--locked',
      '-p',
      'harnx-review',
      '--test',
      'packaged_smoke_fixture',
      '--message-format=json',
    ],
    {
      cwd: workspaceRoot,
      env,
      encoding: 'utf8',
    },
  );
  for (const line of output.split('\n')) {
    if (!line.trim()) continue;
    const msg = JSON.parse(line) as {
      reason?: string;
      target?: { name?: string; kind?: string[] };
      executable?: string | null;
    };
    if (
      msg.reason === 'compiler-artifact' &&
      msg.target?.name === 'packaged_smoke_fixture' &&
      msg.executable
    ) {
      return msg.executable;
    }
  }
  throw new Error(
    'Unable to resolve packaged_smoke_fixture executable; build with `cargo build --locked -p harnx-review --test packaged_smoke_fixture`.',
  );
}

async function startPackagedFixture(): Promise<StartedFixture> {
  const reviewWebDir = path.resolve(import.meta.dirname, '../..');
  const workspaceRoot = path.resolve(reviewWebDir, '..');
  const distDir = path.join(reviewWebDir, 'dist');
  if (!fs.existsSync(path.join(distDir, 'index.html'))) {
    throw new Error(`Missing production build at ${distDir}; run \`pnpm build\` first.`);
  }

  const cargoEnv: NodeJS.ProcessEnv = {
    ...process.env,
    PROTOC: process.env.PROTOC || '/usr/bin/protoc',
  };

  const fixtureBin = resolveFixtureBinary(workspaceRoot, cargoEnv);

  const child: ChildProcessWithoutNullStreams = spawn(
    fixtureBin,
    ['--web-assets', distDir],
    {
      cwd: workspaceRoot,
      env: cargoEnv,
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  );

  let stderrBuf = '';
  child.stderr.on('data', (chunk: Buffer) => {
    stderrBuf += chunk.toString('utf8');
  });

  const info = await new Promise<FixtureReady>((resolve, reject) => {
    const rl = readline.createInterface({ input: child.stdout });
    const timer = setTimeout(() => {
      rl.close();
      reject(new Error(`Timed out waiting for packaged_smoke_fixture READY.\nStderr:\n${stderrBuf}`));
    }, 60_000);

    rl.on('line', (line) => {
      if (line.startsWith('READY ')) {
        clearTimeout(timer);
        rl.close();
        try {
          resolve(JSON.parse(line.slice('READY '.length)) as FixtureReady);
        } catch (error) {
          reject(error);
        }
      }
    });

    child.once('exit', (code) => {
      clearTimeout(timer);
      rl.close();
      reject(new Error(`Fixture exited prematurely with code ${code}.\nStderr:\n${stderrBuf}`));
    });
  });

  const stop = async () => {
    if (child.exitCode !== null) {
      return;
    }
    child.kill('SIGTERM');
    await new Promise<void>((resolve) => {
      const killTimer = setTimeout(() => {
        child.kill('SIGKILL');
        resolve();
      }, 5000);
      child.once('exit', () => {
        clearTimeout(killTimer);
        resolve();
      });
    });
  };

  return { info, stop };
}

async function controlPost<T>(proxyUrl: string, pathSuffix: string, body: unknown): Promise<T> {
  const response = await fetch(`${proxyUrl}/__fixture/${pathSuffix}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    throw new Error(`Fixture control ${pathSuffix} failed: ${response.status} ${await response.text()}`);
  }
  return (await response.json()) as T;
}

test('packaged UI under /review/ subpath across two replicas, OAuth, Pierre worker, SSE, and waiter', async ({
  browser,
}) => {
  const fixture = await startPackagedFixture();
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

    // Run actual T4 waiter against Replica A
    const waiterOut = await controlPost<{ status: number; stdout: string }>(
      proxyUrl,
      'run-waiter',
      { expected_sha: initialFeatureSha, replica: 'a' },
    );
    expect(waiterOut.status).toBe(0);
    expect(waiterOut.stdout).toContain('reason=review_submitted');
    expect(waiterOut.stdout).toContain('Alice file feedback on added.rs');

    // Run T4 client reply & resolve on Replica B -> Device 1 sees reply & completion LIVE via SSE!
    const commentsJson = await controlPost<{ status: number; stdout: string }>(
      proxyUrl,
      'run-client',
      {
        args: ['comments', '--repo-id', '42', '--head-sha', initialFeatureSha],
        replica: 'b',
      },
    );
    expect(commentsJson.status).toBe(0);
    const parsedMachine = JSON.parse(commentsJson.stdout) as {
      generation: string;
      comments: { id: string; version: number; body: string }[];
    };
    const targetComment =
      parsedMachine.comments.find((c) => c.body === 'Alice line 2 feedback') ??
      parsedMachine.comments[0];

    const replyRes = await controlPost<{ status: number; stdout: string }>(
      proxyUrl,
      'run-client',
      {
        args: [
          'reply',
          '--repo-id',
          '42',
          '--head-sha',
          initialFeatureSha,
          '--comment-id',
          targetComment.id,
          '--generation',
          parsedMachine.generation,
          '--version',
          String(targetComment.version),
        ],
        stdin: 'Bot handled feedback via T4 client',
        replica: 'b',
      },
    );
    expect(replyRes.status).toBe(0);

    await expect(page1.getByText('Bot handled feedback via T4 client')).toBeVisible();

    const resolveRes = await controlPost<{ status: number; stdout: string }>(
      proxyUrl,
      'run-client',
      {
        args: [
          'resolve',
          '--repo-id',
          '42',
          '--head-sha',
          initialFeatureSha,
          '--comment-id',
          targetComment.id,
          '--generation',
          parsedMachine.generation,
          '--version',
          String(targetComment.version + 1),
        ],
        replica: 'a',
      },
    );
    expect(resolveRes.status).toBe(0);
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
