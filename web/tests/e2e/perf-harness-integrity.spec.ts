import { test, expect, type CDPSession, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { getPerfSnapshotUnitOrder } from './perfRuntimeNotesFixture';
import {
  areToggleTimingsUnderLimit,
  computeJpegPixelDiff,
  computeTimingStats,
  correlatePresentedFrame,
  evaluateBaselineComparison,
  EXPECTED_BASELINE_GIT_HEAD,
  formatContrastReportMetrics,
  getBuildIdentity,
  getRawContrastFailures,
  startControlledSseServer,
  withIsolatedPerfContext,
  type PerfBrowserContextLike,
  type PerfBrowserLike,
  type RawContrastMetrics,
  type TraceEvent,
} from './perfHarnessHelpers';

function buildSyntheticCorrelatedTrace(rendererPid = 42): TraceEvent[] {
  return [
    {
      cat: 'blink.user_timing',
      name: 'perf:toggle-input',
      ph: 'I',
      pid: rendererPid,
      ts: 100_000,
    },
    {
      cat: 'blink.user_timing',
      name: 'perf:toggle-settled',
      ph: 'I',
      pid: rendererPid,
      ts: 110_000,
    },
    {
      cat: 'blink.user_timing',
      name: 'perf:toggle-raf2',
      ph: 'I',
      pid: rendererPid,
      ts: 126_000,
    },
    {
      cat: 'devtools.timeline',
      name: 'ProxyMain::BeginMainFrame',
      ph: 'X',
      pid: rendererPid,
      ts: 110_500,
      dur: 500,
      args: {
        begin_frame_id: 77,
        main_frame_pipeline: { main_frame_id: 'mf-1' },
      },
    },
    {
      cat: 'devtools.timeline',
      name: 'Commit',
      ph: 'X',
      pid: rendererPid,
      ts: 111_000,
      dur: 200,
      args: { frameSeqId: 77, layerTreeId: 9 },
    },
    {
      cat: 'cc',
      name: 'MainFrame.Draw',
      ph: 'X',
      pid: rendererPid,
      ts: 112_000,
      dur: 300,
      args: {
        main_frame_pipeline: {
          main_frame_id: 'mf-1',
          last_begin_frame_id_during_first_draw: {
            sequence_number: 88,
            source_id: 5,
          },
        },
      },
    },
    {
      cat: 'cc',
      name: 'AnimationFrame::Presentation',
      ph: 'I',
      pid: rendererPid,
      ts: 130_000,
      args: {
        begin_frame_id: {
          sequence_number: 88,
          source_id: 5,
        },
      },
    },
    {
      cat: 'cc',
      name: 'PipelineReporter',
      ph: 'b',
      pid: rendererPid,
      ts: 110_500,
      id2: { local: 'span-1' },
      args: {
        frame_reporter: {
          frame_sequence: 88,
          frame_source: 5,
          layer_tree_host_id: 9,
          state: 'STATE_PRESENTED_ALL',
          has_missing_content: false,
          checkerboarded_needs_raster: false,
          checkerboarded_needs_record: false,
        },
      },
    },
    {
      cat: 'cc',
      name: 'PipelineReporter',
      ph: 'e',
      pid: rendererPid,
      ts: 130_000,
      id2: { local: 'span-1' },
    },
    {
      cat: 'disabled-by-default-devtools.screenshot',
      name: 'Screenshot',
      ph: 'O',
      pid: rendererPid,
      ts: 130_200,
      args: {
        frame_sequence: 88,
        source_id: 5,
        snapshot: 'ZmFrZQ==',
      },
    },
  ];
}

test.describe('R5 perf harness integrity guards', () => {
  test('getBuildIdentity does not shell-expand $ in targetDir paths and commits without inheriting git signing', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-build-id-'));
    try {
      const repoDir = path.join(tmpRoot, 'repo $HOME $(echo injected) path');
      fs.mkdirSync(repoDir, { recursive: true });
      execFileSync('git', ['init'], { cwd: repoDir });
      execFileSync('git', ['config', 'user.email', 'test@example.com'], { cwd: repoDir });
      execFileSync('git', ['config', 'user.name', 'Test'], { cwd: repoDir });
      execFileSync('git', ['config', 'commit.gpgsign', 'true'], { cwd: repoDir });
      execFileSync('git', ['config', 'gpg.program', '/nonexistent/git-signer'], { cwd: repoDir });
      fs.writeFileSync(path.join(repoDir, 'file.txt'), 'hello\n');
      execFileSync('git', ['add', 'file.txt'], { cwd: repoDir });
      execFileSync('git', ['commit', '--no-gpg-sign', '-m', 'init'], { cwd: repoDir });

      const expectedSha = execFileSync('git', ['rev-parse', 'HEAD'], {
        cwd: repoDir,
        encoding: 'utf8',
      }).trim();

      const identity = getBuildIdentity(repoDir);
      expect(identity.gitHead).toBe(expectedSha);
      expect(identity.gitDirtyLines).toEqual([]);
      expect(identity.targetDir).toBe(repoDir);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('startControlledSseServer retains still-open SSE responses across req.close and closes cleanly when snapshot unreleased', async () => {
    const sseServer = await startControlledSseServer();
    const openClientSockets: http.ClientRequest[] = [];
    const waitForClientClose = (res: http.IncomingMessage, label: string) =>
      new Promise<void>((resolve, reject) => {
        let settled = false;
        const done = () => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          resolve();
        };
        const timer = setTimeout(
          () => reject(new Error(`Timed out waiting for ${label} SSE response to close`)),
          2000,
        );
        res.once('end', done);
        res.once('close', done);
        res.resume();
      });

    try {
      const originUrl = new URL(sseServer.origin);

      // 1. Open GET /events SSE stream and wait until server responds.
      const getRes = await new Promise<http.IncomingMessage>((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('Timed out waiting for GET SSE')), 2000);
        const req = http.get(
          {
            hostname: originUrl.hostname,
            port: Number(originUrl.port),
            path: '/v1/agents/coding%2Fcoder/sessions/perf-session/events',
            agent: false,
          },
          (res) => {
            res.once('data', () => {
              clearTimeout(timer);
              resolve(res);
            });
            res.on('error', () => {});
          },
        );
        req.on('error', () => {});
        openClientSockets.push(req);
      });
      const getClosed = waitForClientClose(getRes, 'GET');

      // 2. Open POST SSE stream and DO NOT call releaseSnapshotUnit.
      const streamReady = sseServer.waitForStreamReady();
      const postResPromise = new Promise<http.IncomingMessage>((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('Timed out waiting for POST SSE')), 2000);
        const postReq = http.request(
          {
            hostname: originUrl.hostname,
            port: Number(originUrl.port),
            path: '/v1/agents/coding%2Fcoder/sessions/perf-session',
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            agent: false,
          },
          (res) => {
            clearTimeout(timer);
            resolve(res);
          },
        );
        postReq.on('error', () => {});
        postReq.end(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'session/stream' }));
        openClientSockets.push(postReq);
      });
      await streamReady;
      const postRes = await postResPromise;
      const postClosed = waitForClientClose(postRes, 'POST');

      // Give Node a few ticks so IncomingMessage 'close' events have already fired.
      await new Promise((r) => setTimeout(r, 50));
      expect(sseServer.getOpenStreamCount()).toBe(2);

      // resetForRun must terminate unreleased streams, reset count to 0, and close both clients.
      sseServer.resetForRun();
      expect(sseServer.getOpenStreamCount()).toBe(0);
      await Promise.all([getClosed, postClosed]);
      for (const req of openClientSockets) req.destroy();

      // Re-open an unreleased POST SSE stream and ensure sseServer.close() closes the client without hanging.
      const ready2 = sseServer.waitForStreamReady();
      let postReq2: http.ClientRequest;
      const postRes2Promise = new Promise<http.IncomingMessage>((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('Timed out waiting for POST SSE 2')), 2000);
        postReq2 = http.request(
          {
            hostname: originUrl.hostname,
            port: Number(originUrl.port),
            path: '/v1/agents/coding%2Fcoder/sessions/perf-session',
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            agent: false,
          },
          (res) => {
            clearTimeout(timer);
            resolve(res);
          },
        );
        postReq2.on('error', () => {});
        postReq2.end(JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'session/stream' }));
        openClientSockets.push(postReq2);
      });
      await ready2;
      const postRes2 = await postRes2Promise;
      const postClosed2 = waitForClientClose(postRes2, 'POST-2');
      await new Promise((r) => setTimeout(r, 50));
      expect(sseServer.getOpenStreamCount()).toBe(1);

      await Promise.race([
        Promise.all([sseServer.close(), postClosed2]),
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error('sseServer.close() hung with unreleased SSE stream')), 2000),
        ),
      ]);
      postReq2!.destroy();
    } finally {
      for (const req of openClientSockets) req.destroy();
      await sseServer.close().catch(() => {});
    }
  });

  test('withIsolatedPerfContext closes context and detaches CDP even on assertion or detach failures', async () => {
    let detachCalls = 0;
    let closeCalls = 0;
    const mockBrowser: PerfBrowserLike<PerfBrowserContextLike> = {
      async newContext() {
        return {
          async newPage() {
            return {} as Page;
          },
          async newCDPSession() {
            return {
              async detach() {
                detachCalls += 1;
              },
            } as unknown as CDPSession;
          },
          async close() {
            closeCalls += 1;
          },
        };
      },
    };

    await expect(
      withIsolatedPerfContext(mockBrowser, {}, { withCdp: true }, async () => {
        expect(1).toBe(2);
      }),
    ).rejects.toThrow();
    expect(detachCalls).toBe(1);
    expect(closeCalls).toBe(1);

    // Even if cdp.detach() throws, context.close() must still execute.
    let closeAfterDetachFailure = 0;
    const detachFailingBrowser: PerfBrowserLike<PerfBrowserContextLike> = {
      async newContext() {
        return {
          async newPage() {
            return {} as Page;
          },
          async newCDPSession() {
            return {
              async detach() {
                throw new Error('target already crashed');
              },
            } as unknown as CDPSession;
          },
          async close() {
            closeAfterDetachFailure += 1;
          },
        };
      },
    };

    await expect(
      withIsolatedPerfContext(detachFailingBrowser, {}, { withCdp: true }, async () => {
        throw new Error('assertion boom');
      }),
    ).rejects.toThrow('assertion boom');
    expect(closeAfterDetachFailure).toBe(1);
  });

  test('gates toggles below 150ms and baseline exchange on raw unrounded timings', () => {
    // 149.996 rounds to 150.00 for display, but raw < 150 must pass.
    expect(
      areToggleTimingsUnderLimit(
        [149.996, 10.1, 10.2, 10.3, 10.4],
        [149.999, 20.1, 20.2, 20.3, 20.4],
        5,
      ),
    ).toBe(true);
    // The temporary gate is strict for both note sizes; equality and any amount above fail.
    expect(
      areToggleTimingsUnderLimit(
        [150.0, 10.1, 10.2, 10.3, 10.4],
        [20.0, 20.1, 20.2, 20.3, 20.4],
        5,
      ),
    ).toBe(false);
    expect(
      areToggleTimingsUnderLimit(
        [10.0, 10.1, 10.2, 10.3, 10.4],
        [150.0001, 20.1, 20.2, 20.3, 20.4],
        5,
      ),
    ).toBe(false);

    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-raw-gate-'));
    try {
      const env = {
        browserVersion: '160.0.0.0',
        cpuModel: 'Test CPU',
        cpuCount: 8,
        viewport: '1440x900',
        cpuThrottle: '4x',
      };
      const manifest = {
        rowManifestSha256: 'abc123',
        totalRows: 1000,
        runtimeNoteCount: 100,
        largeNoteBytes: 102500,
      };
      const expectedBaselineOrder = getPerfSnapshotUnitOrder('baseline');

      // Raw baseline median 999.996 rounds to 1000.00 for display.
      // Raw threshold = 999.996 * 1.1 = 1099.9956 (whereas rounded 1000.00 * 1.1 = 1100.00).
      const baselineStats = computeTimingStats([999.996, 999.996, 999.996, 999.996, 999.996]);
      expect(baselineStats.median).toBe(1000);
      expect(baselineStats.rawMedian).toBe(999.996);

      const baselineSummaryPath = path.join(tmpRoot, 'baseline-summary.json');
      fs.writeFileSync(
        baselineSummaryPath,
        JSON.stringify({
          mode: 'baseline',
          gateStatus: 'VERIFIED_BASELINE',
          timestampUtc: '2026-12-19T00:00:00.000Z',
          buildIdentity: { gitHead: EXPECTED_BASELINE_GIT_HEAD, gitDirtyLines: [] },
          environment: env,
          fixture: { ...manifest, snapshotUnitOrder: expectedBaselineOrder },
          initialRenderCorrelatedPresentationMs: baselineStats,
        }),
      );

      // Candidate raw median 1099.998 rounds to 1100.00, which would falsely pass against
      // rounded 1000.00 * 1.1 = 1100.00, but MUST FAIL against raw 999.996 * 1.1 = 1099.9956.
      const failingCandidateStats = computeTimingStats([
        1099.998,
        1099.998,
        1099.998,
        1099.998,
        1099.998,
      ]);
      expect(failingCandidateStats.median).toBe(1100);
      const failEval = evaluateBaselineComparison({
        baselineSummaryPath,
        environment: env,
        manifest,
        expectedBaselineOrder,
        initialStats: failingCandidateStats,
        initialCorrelatedCount: 5,
        ordinaryCorrelatedMs: [99.996, 15, 15, 15, 15],
        largeCorrelatedMs: [99.996, 25, 25, 25, 25],
        expectedWarmRuns: 5,
      });
      expect(failEval.errors).toEqual([]);
      expect(failEval.baselineComparison.initialThresholdPassed).toBe(false);
      expect(failEval.baselineComparison.toggleThresholdMaxMs).toBe(150);
      expect(failEval.baselineComparison.toggleThresholdPassed).toBe(true);

      // Candidate raw median 1099.995 passes raw 999.996 * 1.1 = 1099.9956.
      const passingCandidateStats = computeTimingStats([
        1099.995,
        1099.995,
        1099.995,
        1099.995,
        1099.995,
      ]);
      const passEval = evaluateBaselineComparison({
        baselineSummaryPath,
        environment: env,
        manifest,
        expectedBaselineOrder,
        initialStats: passingCandidateStats,
        initialCorrelatedCount: 5,
        ordinaryCorrelatedMs: [99.996, 15, 15, 15, 15],
        largeCorrelatedMs: [99.996, 25, 25, 25, 25],
        expectedWarmRuns: 5,
      });
      expect(passEval.errors).toEqual([]);
      expect(passEval.baselineComparison.initialThresholdPassed).toBe(true);
      expect(passEval.baselineComparison.toggleThresholdPassed).toBe(true);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('gates contrast assertions on raw unrounded ratios and rounds only for report display', () => {
    const basePassing: RawContrastMetrics = {
      summaryBg: 'rgb(255, 255, 255)',
      summaryFg: 'rgb(0, 0, 0)',
      summaryNormalContrast: 4.5,
      chevronFg: 'rgb(0, 0, 0)',
      chevronContrast: 3.0,
      outerBg: 'rgb(255, 255, 255)',
      outlineColor: 'rgb(0, 0, 0)',
      focusOutlineVsOuterContrast: 3.0,
      focusOutlineVsSummaryContrast: 3.0,
      summaryHoverBg: 'rgb(255, 255, 255)',
      summaryHoverFg: 'rgb(0, 0, 0)',
      summaryHoverContrast: 4.5,
      bodyBg: 'rgb(255, 255, 255)',
      bodyFg: 'rgb(0, 0, 0)',
      bodyContrast: 4.5,
    };
    expect(getRawContrastFailures(basePassing)).toEqual([]);

    // 4.496 rounds to 4.50, 2.996 rounds to 3.00 — both must FAIL raw assertions.
    const borderlineFail: RawContrastMetrics = {
      ...basePassing,
      summaryNormalContrast: 4.496,
      summaryHoverContrast: 4.499,
      bodyContrast: 4.495,
      chevronContrast: 2.996,
      focusOutlineVsOuterContrast: 2.998,
      focusOutlineVsSummaryContrast: 2.999,
    };
    expect(getRawContrastFailures(borderlineFail)).toHaveLength(6);

    const formatted = formatContrastReportMetrics(borderlineFail);
    expect(formatted.summaryNormalContrast).toBe(4.5);
    expect(formatted.chevronContrast).toBe(3);
  });

  test('refuses full-frame-only visual proof when targetRegion is null, empty, or zero-changed', async ({
    page,
  }) => {
    const trace = buildSyntheticCorrelatedTrace(42);
    const fullFrameDiffOnly = async () => ({
      full: { changedPixels: 500, totalPixels: 10_000 },
      target: null,
    });

    const nullRegionRes = await correlatePresentedFrame(
      trace,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      null,
      fullFrameDiffOnly,
    );
    expect(nullRegionRes.correlated).toBe(false);
    expect(nullRegionRes.unverifiedReason).toMatch(/Missing or empty targetRegion/);

    const emptyRegionRes = await correlatePresentedFrame(
      trace,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      { x: 10, y: 10, width: 0, height: 20, viewportWidth: 1440, viewportHeight: 900 },
      fullFrameDiffOnly,
    );
    expect(emptyRegionRes.correlated).toBe(false);
    expect(emptyRegionRes.unverifiedReason).toMatch(/Missing or empty targetRegion/);

    const zeroTargetDiffRes = await correlatePresentedFrame(
      trace,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      { x: 10, y: 10, width: 100, height: 40, viewportWidth: 1440, viewportHeight: 900 },
      async () => ({
        full: { changedPixels: 500, totalPixels: 10_000 },
        target: { changedPixels: 0, totalPixels: 4000 },
      }),
    );
    expect(zeroTargetDiffRes.correlated).toBe(false);
    expect(zeroTargetDiffRes.unverifiedReason).toMatch(/0 changed pixels in target region/);

    const validRes = await correlatePresentedFrame(
      trace,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      { x: 10, y: 10, width: 100, height: 40, viewportWidth: 1440, viewportHeight: 900 },
      async () => ({
        full: { changedPixels: 500, totalPixels: 10_000 },
        target: { changedPixels: 42, totalPixels: 4000 },
      }),
    );
    expect(validRes.correlated).toBe(true);
    expect(validRes.unverifiedReason).toBeNull();

    // Real canvas JPEG pixel-diff test in browser page.
    await page.goto('about:blank');
    const { b64A, b64B } = await page.evaluate(() => {
      const makeJpeg = (drawDiff: boolean) => {
        const c = document.createElement('canvas');
        c.width = 40;
        c.height = 40;
        const ctx = c.getContext('2d')!;
        ctx.fillStyle = '#ffffff';
        ctx.fillRect(0, 0, 40, 40);
        if (drawDiff) {
          ctx.fillStyle = '#000000';
          ctx.fillRect(5, 5, 10, 10);
        }
        return c.toDataURL('image/jpeg', 0.95).split(',')[1]!;
      };
      return { b64A: makeJpeg(false), b64B: makeJpeg(true) };
    });

    const nullJpegDiff = await computeJpegPixelDiff(page, b64A, b64B, null);
    expect(nullJpegDiff.full.changedPixels).toBeGreaterThan(0);
    expect(nullJpegDiff.target).toBeNull();

    const emptyJpegDiff = await computeJpegPixelDiff(page, b64A, b64B, {
      x: 5,
      y: 5,
      width: 0,
      height: 10,
      viewportWidth: 40,
      viewportHeight: 40,
    });
    expect(emptyJpegDiff.target).toBeNull();

    const outOfBoundsJpegDiff = await computeJpegPixelDiff(page, b64A, b64B, {
      x: 50,
      y: 50,
      width: 10,
      height: 10,
      viewportWidth: 40,
      viewportHeight: 40,
    });
    expect(outOfBoundsJpegDiff.target).toBeNull();

    const inRegionJpegDiff = await computeJpegPixelDiff(page, b64A, b64B, {
      x: 5,
      y: 5,
      width: 10,
      height: 10,
      viewportWidth: 40,
      viewportHeight: 40,
    });
    expect(inRegionJpegDiff.target).not.toBeNull();
    expect(inRegionJpegDiff.target!.changedPixels).toBeGreaterThan(0);
  });

  test('returns unverified correlation without throwing or fabricating timing when trace marks are missing', async ({
    page,
  }) => {
    const baseTrace = buildSyntheticCorrelatedTrace(42);
    const missingSettled = baseTrace.filter((e) => e.name !== 'perf:toggle-settled');
    const missingStart = baseTrace.filter((e) => e.name !== 'perf:toggle-input');
    const diffRunner = async () => ({
      full: { changedPixels: 500, totalPixels: 10_000 },
      target: { changedPixels: 42, totalPixels: 4000 },
    });
    const region = { x: 10, y: 10, width: 100, height: 40, viewportWidth: 1440, viewportHeight: 900 };

    const missingSettledRes = await correlatePresentedFrame(
      missingSettled,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      region,
      diffRunner,
    );
    expect(missingSettledRes.correlated).toBe(false);
    expect(missingSettledRes.unverifiedReason).toMatch(/Missing trace marks/);
    expect(missingSettledRes.startTs).toBe(100_000);
    expect(missingSettledRes.settledTs).toBeNull();
    expect(missingSettledRes.domSettledMs).toBeNull();
    expect(missingSettledRes.correlatedPresentationMs).toBeNull();

    const missingStartRes = await correlatePresentedFrame(
      missingStart,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      region,
      diffRunner,
    );
    expect(missingStartRes.correlated).toBe(false);
    expect(missingStartRes.unverifiedReason).toMatch(/Missing trace marks/);
    expect(missingStartRes.startTs).toBeNull();
    expect(missingStartRes.settledTs).toBe(110_000);
    expect(missingStartRes.domSettledMs).toBeNull();
    expect(missingStartRes.correlatedPresentationMs).toBeNull();
  });

  test('fails closed when Commit event omits layerTreeId', async ({ page }) => {
    const traceWithoutLayerTreeId = buildSyntheticCorrelatedTrace(42).map((ev) =>
      ev.name === 'Commit' ? { ...ev, args: { frameSeqId: 77 } } : ev,
    );
    const res = await correlatePresentedFrame(
      traceWithoutLayerTreeId,
      'perf:toggle-input',
      'perf:toggle-settled',
      'perf:toggle-raf2',
      'ZmFrZQ==',
      page,
      { x: 10, y: 10, width: 100, height: 40, viewportWidth: 1440, viewportHeight: 900 },
      async () => ({
        full: { changedPixels: 500, totalPixels: 10_000 },
        target: { changedPixels: 42, totalPixels: 4000 },
      }),
    );
    expect(res.correlated).toBe(false);
    expect(res.layerTreeId).toBeNull();
    expect(res.unverifiedReason).toMatch(/layerTreeId/);
    expect(res.correlatedPresentationMs).toBeNull();
  });

  test('rejects baseline summary missing rawMedian without falling back to rounded median or modifying file', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-raw-median-required-'));
    try {
      const env = {
        browserVersion: '160.0.0.0',
        cpuModel: 'Test CPU',
        cpuCount: 8,
        viewport: '1440x900',
        cpuThrottle: '4x',
      };
      const manifest = {
        rowManifestSha256: 'abc123',
        totalRows: 1000,
        runtimeNoteCount: 100,
        largeNoteBytes: 102500,
      };
      const expectedBaselineOrder = getPerfSnapshotUnitOrder('baseline');
      const legacyBaselinePath = path.join(tmpRoot, 'legacy-baseline-summary.json');
      const originalBytes = Buffer.from(
        JSON.stringify({
          mode: 'baseline',
          gateStatus: 'VERIFIED_BASELINE',
          timestampUtc: '2026-12-19T00:00:00.000Z',
          buildIdentity: { gitHead: EXPECTED_BASELINE_GIT_HEAD, gitDirtyLines: [] },
          environment: env,
          fixture: { ...manifest, snapshotUnitOrder: expectedBaselineOrder },
          initialRenderCorrelatedPresentationMs: {
            samples: [1000, 1000, 1000, 1000, 1000],
            median: 1000,
            mean: 1000,
            stdev: 0,
            min: 1000,
            max: 1000,
          },
        }),
      );
      fs.writeFileSync(legacyBaselinePath, originalBytes);

      const candidateStats = computeTimingStats([1050, 1050, 1050, 1050, 1050]);
      const result = evaluateBaselineComparison({
        baselineSummaryPath: legacyBaselinePath,
        environment: env,
        manifest,
        expectedBaselineOrder,
        initialStats: candidateStats,
        initialCorrelatedCount: 5,
        ordinaryCorrelatedMs: [10, 10, 10, 10, 10],
        largeCorrelatedMs: [20, 20, 20, 20, 20],
        expectedWarmRuns: 5,
      });

      expect(result.errors.join('\n')).toMatch(/rawMedian/);
      expect(result.baselineComparison.baselineValidated).toBe(false);
      expect(result.baselineComparison.initialThresholdPassed).toBe(false);
      expect(result.rawBaselineInitialMedianMs).toBeNull();
      expect(Buffer.compare(fs.readFileSync(legacyBaselinePath), originalBytes)).toBe(0);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });
});
