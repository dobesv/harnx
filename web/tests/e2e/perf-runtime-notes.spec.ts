import { test, expect, type CDPSession, type Page } from '@playwright/test';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {
  buildPerfManifest,
  buildPerfSnapshotUnitSse,
  getPerfSnapshotUnitOrder,
  type PerfManifest,
} from './perfRuntimeNotesFixture';
import {
  prepareBenchmarkArtifactDir,
  prepareContrastArtifactDir,
  type PerfMode,
} from './perfArtifactDir';
import {
  clipRegionToViewport,
  computeTimingStats,
  correlatePresentedFrame,
  evaluateBaselineComparison,
  EXPECTED_BASELINE_GIT_HEAD,
  formatContrastReportMetrics,
  getBuildIdentity,
  INITIAL_REGRESSION_MAX_RATIO,
  startControlledSseServer,
  TOGGLE_THRESHOLD_MAX_MS,
  withIsolatedPerfContext,
  type ControlledSseServer,
  type CpuProfile,
  type CpuProfileNode,
  type RawContrastMetrics,
  type TraceEvent,
} from './perfHarnessHelpers';

async function collectTrace(
  cdp: CDPSession,
  page: Page,
  action: () => Promise<void>,
  options?: { profileCpu?: boolean },
): Promise<{ events: TraceEvent[]; cpuProfile: CpuProfile | null }> {
  const chunks: TraceEvent[] = [];
  const onData = (params: { value: TraceEvent[] }) => {
    chunks.push(...params.value);
  };
  let completeResolve!: () => void;
  const completePromise = new Promise<void>((resolve) => {
    completeResolve = resolve;
  });
  const onComplete = () => completeResolve();

  cdp.on('Tracing.dataCollected', onData);
  cdp.once('Tracing.tracingComplete', onComplete);

  await cdp.send('Tracing.start', {
    traceConfig: {
      includedCategories: [
        'devtools.timeline',
        'blink.user_timing',
        'cc',
        'viz',
        'benchmark',
        'disabled-by-default-devtools.timeline',
        'disabled-by-default-devtools.timeline.frame',
        'disabled-by-default-devtools.screenshot',
      ],
    },
  });

  if (options?.profileCpu) {
    await cdp.send('Profiler.enable');
    await cdp.send('Profiler.setSamplingInterval', { interval: 100 });
    await cdp.send('Profiler.start');
  }

  await action();
  // Allow compositor DrawAndSwap, AnimationFrame::Presentation, PipelineReporter, and Screenshot
  // events to flush before ending the trace.
  await page.waitForTimeout(200);

  let cpuProfile: CpuProfile | null = null;
  if (options?.profileCpu) {
    const res = (await cdp.send('Profiler.stop')) as { profile?: CpuProfile };
    cpuProfile = res.profile ?? null;
    await cdp.send('Profiler.disable');
  }

  await cdp.send('Tracing.end');
  await completePromise;
  cdp.off('Tracing.dataCollected', onData);
  return { events: chunks, cpuProfile };
}

function summarizeCpuProfile(profile: CpuProfile | null) {
  if (!profile) {
    return {
      observationScope:
        'sampled_v8_cpu_profile_only_not_strict_profiler_render_assertion' as const,
      totalSamples: 0,
      activeSamples: 0,
      topFunctions: [] as Array<{ fn: string; url: string; hits: number }>,
      markdownOrReactHits: [] as Array<{ fn: string; url: string; hits: number }>,
    };
  }
  const nodeMap = new Map<number, CpuProfileNode>();
  for (const node of profile.nodes ?? []) {
    nodeMap.set(node.id, node);
  }
  const counts = new Map<string, { fn: string; url: string; hits: number }>();
  let activeSamples = 0;
  for (const id of profile.samples ?? []) {
    const node = nodeMap.get(id);
    const fn = node?.callFrame?.functionName || '(anonymous)';
    const url = node?.callFrame?.url || '';
    if (fn === '(idle)' || fn === '(program)' || fn === '(root)') continue;
    activeSamples += 1;
    const key = `${fn}@${url}`;
    const prev = counts.get(key);
    if (prev) prev.hits += 1;
    else counts.set(key, { fn, url, hits: 1 });
  }
  const sorted = [...counts.values()].sort((a, b) => b.hits - a.hits);
  const reparsePattern =
    /marked|remark|micromark|mdast|dompurify|markdown|RuntimeNoteBlock|MessageTextPart/i;
  return {
    observationScope:
      'sampled_v8_cpu_profile_only_not_strict_profiler_render_assertion' as const,
    totalSamples: (profile.samples ?? []).length,
    activeSamples,
    topFunctions: sorted.slice(0, 10),
    markdownOrReactHits: sorted.filter(
      (entry) => reparsePattern.test(entry.fn) || reparsePattern.test(entry.url),
    ),
  };
}

async function openShellAndWaitStream(
  page: Page,
  sseServer: ControlledSseServer,
  onNetworkDuringToggle: () => boolean,
  toggleNetworkRequests: string[],
) {
  page.on('request', (request) => {
    if (onNetworkDuringToggle()) {
      toggleNetworkRequests.push(`${request.method()} ${request.url()}`);
    }
  });

  await page.route('**/v1/**', async (route) => {
    const reqUrl = new URL(route.request().url());
    await route.continue({
      url: `${sseServer.origin}${reqUrl.pathname}${reqUrl.search}`,
    });
  });

  await page.goto('/');
  await page.locator('.grid-item').filter({ hasText: 'coding/coder' }).click();
  await expect(page.locator('.sessions-grid')).toContainText('Perf 1000');

  const streamReady = sseServer.waitForStreamReady();
  await page.locator('.session-card').filter({ hasText: 'Perf 1000' }).click();
  await streamReady;
}

test('R5 runtime-notes performance benchmark with retained traces, compositor correlation, and toggle profiling', async (
  { browser },
  testInfo,
) => {
  const mode = (process.env.PERF_MODE ?? 'candidate') as PerfMode;
  expect(['baseline', 'candidate']).toContain(mode);

  const targetDir = path.resolve(process.env.PERF_TARGET_DIR || '.');
  const artifactDir = prepareBenchmarkArtifactDir({
    mode,
    explicitDir: process.env.PERF_ARTIFACT_DIR,
    runStamp: process.env.PERF_RUN_STAMP,
    runId: process.env.PERF_RUN_ID,
    invocationId: process.env.HARNX_PERF_INVOCATION_ID,
    playwrightOutputDirs: [testInfo.project.outputDir],
  });
  console.log(`PERF_ARTIFACT_DIR ${artifactDir}`);

  const buildIdentity = getBuildIdentity(targetDir);
  const environment = {
    browserVersion: browser.version(),
    nodeVersion: process.version,
    cpuModel: os.cpus()[0]?.model ?? 'unknown',
    cpuCount: os.cpus().length,
    viewport: '1440x900',
    cpuThrottle: '4x',
  };
  const manifest: PerfManifest = buildPerfManifest();
  expect(manifest.totalRows).toBe(1000);
  expect(manifest.runtimeNoteCount).toBe(100);
  expect(manifest.largeNoteBytes).toBeGreaterThanOrEqual(102_400);

  const snapshotUnitOrder = getPerfSnapshotUnitOrder(mode);
  const ssePayload = buildPerfSnapshotUnitSse(mode, manifest);
  const ssePayloadSha256 = crypto.createHash('sha256').update(ssePayload).digest('hex');
  const sseServer = await startControlledSseServer();

  const initialCorrelatedMs: number[] = [];
  const initialDomSettledMs: number[] = [];
  const ordinaryCorrelatedMs: number[] = [];
  const largeCorrelatedMs: number[] = [];
  const unverifiedReasons: string[] = [];
  const runDetails: Array<Record<string, unknown>> = [];

  if (mode === 'baseline') {
    if (buildIdentity.gitHead !== EXPECTED_BASELINE_GIT_HEAD) {
      unverifiedReasons.push(
        `baseline buildIdentity.gitHead=${buildIdentity.gitHead} does not match expected ${EXPECTED_BASELINE_GIT_HEAD}`,
      );
    }
    if (buildIdentity.gitDirtyLines.length > 0) {
      unverifiedReasons.push(
        `baseline worktree is dirty: ${buildIdentity.gitDirtyLines.join(', ')}`,
      );
    }
  }

  let diffPage: Page | null = null;
  try {
    diffPage = await browser.newPage();
    await diffPage.goto('about:blank');

    const totalIterations = 6; // 1 warmup + 5 measured warm runs
    for (let runIdx = 0; runIdx < totalIterations; runIdx += 1) {
      sseServer.resetForRun();
      let recordToggleNetwork = false;
      const toggleNetworkRequests: string[] = [];

      await withIsolatedPerfContext(
        browser,
        {
          viewport: { width: 1440, height: 900 },
          colorScheme: 'light',
        },
        { withCdp: true },
        async ({ page, cdp }) => {
          if (!cdp) {
            throw new Error('Expected CDP session for performance benchmark run');
          }
          await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });

          await openShellAndWaitStream(
            page,
            sseServer,
            () => recordToggleNetwork,
            toggleNetworkRequests,
          );

          // Capture clean pre-snapshot screenshot for pixel-diff verification.
          const preInitBuf = await page.screenshot({ type: 'jpeg', quality: 80 });
          const preInitB64 = preInitBuf.toString('base64');
          fs.writeFileSync(path.join(artifactDir, `run-${runIdx}-initial-pre.jpg`), preInitBuf);

          await page.evaluate(
            ({ expectedRows, expectedNotes, isCandidate }) => {
              (window as unknown as Record<string, unknown>).__perfSettlePromise = new Promise<void>(
                (resolve) => {
                  const isSettled = () => {
                    const rows = document.querySelectorAll('.aui-message').length;
                    if (rows < expectedRows) return false;
                    if (isCandidate) {
                      const notes = document.querySelectorAll(
                        '[data-testid="runtime-note-row"]',
                      ).length;
                      if (notes < expectedNotes) return false;
                    }
                    return true;
                  };
                  const finish = () => {
                    performance.mark('perf:dom-settled');
                    requestAnimationFrame(() => {
                      requestAnimationFrame(() => {
                        performance.mark('perf:raf2');
                        resolve();
                      });
                    });
                  };
                  if (isSettled()) {
                    finish();
                    return;
                  }
                  const observer = new MutationObserver(() => {
                    if (isSettled()) {
                      observer.disconnect();
                      finish();
                    }
                  });
                  observer.observe(document.body, { childList: true, subtree: true });
                },
              );
            },
            {
              expectedRows: manifest.totalRows,
              expectedNotes: manifest.runtimeNoteCount,
              isCandidate: mode === 'candidate',
            },
          );

          const { events: initialEvents } = await collectTrace(cdp, page, async () => {
            await page.evaluate(() => {
              performance.mark('perf:release-start');
            });
            sseServer.releaseSnapshotUnit(ssePayload);
            await page.evaluate(
              () => (window as unknown as Record<string, Promise<void>>).__perfSettlePromise,
            );
          });

          fs.writeFileSync(
            path.join(artifactDir, `run-${runIdx}-initial-trace.json`),
            JSON.stringify(initialEvents),
          );

          const initialTargetBox = await page.locator('.aui-thread-viewport').first().boundingBox();
          const initialTargetRegion = clipRegionToViewport([initialTargetBox]);

          const initialCorrelation = await correlatePresentedFrame(
            initialEvents,
            'perf:release-start',
            'perf:dom-settled',
            'perf:raf2',
            preInitB64,
            diffPage!,
            initialTargetRegion,
          );
          if (initialCorrelation.presentedScreenshotB64) {
            fs.writeFileSync(
              path.join(artifactDir, `run-${runIdx}-initial-presented.jpg`),
              Buffer.from(initialCorrelation.presentedScreenshotB64, 'base64'),
            );
          }

          let ordinaryResult: {
            rawCorrelatedPresentationMs: number | null;
            record: Record<string, unknown>;
          } | null = null;
          let largeResult: {
            rawCorrelatedPresentationMs: number | null;
            record: Record<string, unknown>;
          } | null = null;

          if (mode === 'candidate') {
            const measureToggle = async (
              label: 'ordinary' | 'large',
              wireId: string,
              expectedMinHeight: number,
            ) => {
              const row = page.locator(
                `[data-testid="runtime-note-row"][data-wire-id="${wireId}"]`,
              );
              const summary = row.locator('summary.aui-runtime-note-summary');
              await summary.scrollIntoViewIfNeeded();
              await page.evaluate(
                () =>
                  new Promise<void>((resolve) =>
                    requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
                  ),
              );

              const preToggleRowBox = await row.boundingBox();
              const preToggleBuf = await page.screenshot({ type: 'jpeg', quality: 80 });
              const preToggleB64 = preToggleBuf.toString('base64');
              fs.writeFileSync(
                path.join(artifactDir, `run-${runIdx}-${label}-pre.jpg`),
                preToggleBuf,
              );

              await page.evaluate((targetWireId) => {
                const targetRow = document.querySelector(
                  `[data-testid="runtime-note-row"][data-wire-id="${targetWireId}"]`,
                );
                const targetSummary = targetRow?.querySelector('summary.aui-runtime-note-summary');
                const targetDetails = targetRow?.querySelector('details.aui-runtime-note');
                if (!targetSummary || !targetDetails) {
                  throw new Error(`Missing target disclosure for ${targetWireId}`);
                }

                const mutations: Array<{ type: string; attr: string | null; tag: string }> = [];
                const viewport = document.querySelector('.aui-thread-viewport') ?? document.body;
                const mo = new MutationObserver((records) => {
                  for (const rec of records) {
                    mutations.push({
                      type: rec.type,
                      attr: rec.attributeName,
                      tag: (rec.target as Element).tagName ?? rec.target.nodeName ?? '',
                    });
                  }
                });
                mo.observe(viewport, {
                  childList: true,
                  subtree: true,
                  attributes: true,
                  characterData: true,
                });
                (window as unknown as Record<string, unknown>).__perfToggleMutations = mutations;

                targetSummary.addEventListener(
                  'click',
                  () => {
                    performance.mark('perf:toggle-input');
                  },
                  { capture: true, once: true },
                );

                (window as unknown as Record<string, unknown>).__perfTogglePromise =
                  new Promise<void>((resolve) => {
                    const check = () => {
                      const body = targetDetails.querySelector('.aui-runtime-note-body');
                      if (
                        (targetDetails as HTMLDetailsElement).open &&
                        body &&
                        body.getBoundingClientRect().height > 0
                      ) {
                        performance.mark('perf:toggle-settled');
                        requestAnimationFrame(() => {
                          requestAnimationFrame(() => {
                            performance.mark('perf:toggle-raf2');
                            mo.disconnect();
                            resolve();
                          });
                        });
                        return true;
                      }
                      return false;
                    };
                    if (!check()) {
                      const openObs = new MutationObserver(() => {
                        if (check()) openObs.disconnect();
                      });
                      openObs.observe(targetDetails, {
                        attributes: true,
                        attributeFilter: ['open'],
                      });
                    }
                  });
              }, wireId);

              recordToggleNetwork = true;
              const { events: toggleEvents, cpuProfile } = await collectTrace(
                cdp,
                page,
                async () => {
                  await summary.click();
                  await page.evaluate(
                    () => (window as unknown as Record<string, Promise<void>>).__perfTogglePromise,
                  );
                },
                { profileCpu: true },
              );
              recordToggleNetwork = false;

              fs.writeFileSync(
                path.join(artifactDir, `run-${runIdx}-${label}-trace.json`),
                JSON.stringify(toggleEvents),
              );
              if (cpuProfile) {
                fs.writeFileSync(
                  path.join(artifactDir, `run-${runIdx}-${label}.cpuprofile`),
                  JSON.stringify(cpuProfile),
                );
              }

              expect(toggleNetworkRequests).toEqual([]);
              const mutationList = await page.evaluate(
                () =>
                  (window as unknown as Record<
                    string,
                    Array<{ type: string; attr: string | null; tag: string }>
                  >).__perfToggleMutations,
              );
              expect(mutationList).toEqual([
                { type: 'attributes', attr: 'open', tag: 'DETAILS' },
              ]);

              const postToggleRowBox = await row.boundingBox();
              const bodyBox = await row.locator('.aui-runtime-note-body').boundingBox();
              expect(bodyBox).not.toBeNull();
              expect(bodyBox!.height).toBeGreaterThanOrEqual(expectedMinHeight);
              const toggleTargetRegion = clipRegionToViewport([
                preToggleRowBox,
                postToggleRowBox,
                bodyBox,
              ]);

              const toggleCorrelation = await correlatePresentedFrame(
                toggleEvents,
                'perf:toggle-input',
                'perf:toggle-settled',
                'perf:toggle-raf2',
                preToggleB64,
                diffPage!,
                toggleTargetRegion,
              );
              if (toggleCorrelation.presentedScreenshotB64) {
                fs.writeFileSync(
                  path.join(artifactDir, `run-${runIdx}-${label}-presented.jpg`),
                  Buffer.from(toggleCorrelation.presentedScreenshotB64, 'base64'),
                );
              }
              const cpuSummary = summarizeCpuProfile(cpuProfile);
              expect(cpuProfile).not.toBeNull();
              expect(cpuSummary.totalSamples).toBeGreaterThan(0);
              expect(cpuSummary.markdownOrReactHits).toEqual([]);

              return {
                rawCorrelatedPresentationMs: toggleCorrelation.correlatedPresentationMs,
                record: {
                  wireId,
                  correlated: toggleCorrelation.correlated,
                  unverifiedReason: toggleCorrelation.unverifiedReason,
                  rendererPid: toggleCorrelation.rendererPid,
                  layerTreeId: toggleCorrelation.layerTreeId,
                  correlatedPresentationMs:
                    toggleCorrelation.correlatedPresentationMs !== null
                      ? Number(toggleCorrelation.correlatedPresentationMs.toFixed(2))
                      : null,
                  correlatedScreenshotMs:
                    toggleCorrelation.correlatedScreenshotMs !== null
                      ? Number(toggleCorrelation.correlatedScreenshotMs.toFixed(2))
                      : null,
                  domSettledMs:
                    toggleCorrelation.domSettledMs !== null
                      ? Number(toggleCorrelation.domSettledMs.toFixed(2))
                      : null,
                  raf2Ms:
                    toggleCorrelation.raf2Ms !== null
                      ? Number(toggleCorrelation.raf2Ms.toFixed(2))
                      : null,
                  commitSeqId: toggleCorrelation.commitSeqId,
                  mainFrameId: toggleCorrelation.mainFrameId,
                  presentedSeq: toggleCorrelation.presentedSeq,
                  presentedSourceId: toggleCorrelation.presentedSourceId,
                  pipelineState: toggleCorrelation.pipelineState,
                  pixelDiff: toggleCorrelation.pixelDiff,
                  targetPixelDiff: toggleCorrelation.targetPixelDiff,
                  layoutCount: toggleCorrelation.layoutCount,
                  layoutDurMs: Number(toggleCorrelation.layoutDurMs.toFixed(2)),
                  layoutDirtyObjects: toggleCorrelation.layoutDirtyObjects,
                  layoutTotalObjects: toggleCorrelation.layoutTotalObjects,
                  updateLayoutTreeCount: toggleCorrelation.updateLayoutTreeCount,
                  updateLayoutTreeDurMs: Number(toggleCorrelation.updateLayoutTreeDurMs.toFixed(2)),
                  paintCount: toggleCorrelation.paintCount,
                  paintDurMs: Number(toggleCorrelation.paintDurMs.toFixed(2)),
                  jsDurMs: Number(toggleCorrelation.jsDurMs.toFixed(2)),
                  topJs: toggleCorrelation.topJs,
                  cpuProfileSummary: cpuSummary,
                  mutations: mutationList,
                },
              };
            };

            ordinaryResult = await measureToggle('ordinary', manifest.ordinaryNoteId, 20);
            largeResult = await measureToggle('large', manifest.largeNoteId, 200);
          }

          const isWarmup = runIdx === 0;
          const runRecord = {
            mode,
            run: isWarmup ? 'warmup' : runIdx,
            initial: {
              correlated: initialCorrelation.correlated,
              unverifiedReason: initialCorrelation.unverifiedReason,
              rendererPid: initialCorrelation.rendererPid,
              layerTreeId: initialCorrelation.layerTreeId,
              correlatedPresentationMs:
                initialCorrelation.correlatedPresentationMs !== null
                  ? Number(initialCorrelation.correlatedPresentationMs.toFixed(2))
                  : null,
              correlatedScreenshotMs:
                initialCorrelation.correlatedScreenshotMs !== null
                  ? Number(initialCorrelation.correlatedScreenshotMs.toFixed(2))
                  : null,
              domSettledMs:
                initialCorrelation.domSettledMs !== null
                  ? Number(initialCorrelation.domSettledMs.toFixed(2))
                  : null,
              raf2Ms:
                initialCorrelation.raf2Ms !== null
                  ? Number(initialCorrelation.raf2Ms.toFixed(2))
                  : null,
              commitSeqId: initialCorrelation.commitSeqId,
              mainFrameId: initialCorrelation.mainFrameId,
              presentedSeq: initialCorrelation.presentedSeq,
              presentedSourceId: initialCorrelation.presentedSourceId,
              pipelineState: initialCorrelation.pipelineState,
              pixelDiff: initialCorrelation.pixelDiff,
              targetPixelDiff: initialCorrelation.targetPixelDiff,
              layoutCount: initialCorrelation.layoutCount,
              layoutDurMs: Number(initialCorrelation.layoutDurMs.toFixed(2)),
              layoutDirtyObjects: initialCorrelation.layoutDirtyObjects,
              layoutTotalObjects: initialCorrelation.layoutTotalObjects,
              paintCount: initialCorrelation.paintCount,
              paintDurMs: Number(initialCorrelation.paintDurMs.toFixed(2)),
              jsDurMs: Number(initialCorrelation.jsDurMs.toFixed(2)),
            },
            ...(ordinaryResult ? { ordinaryToggle: ordinaryResult.record } : {}),
            ...(largeResult ? { largeToggle: largeResult.record } : {}),
          };
          runDetails.push(runRecord);
          console.log(`PERF_RUN ${JSON.stringify(runRecord)}`);

          if (!isWarmup) {
            if (initialCorrelation.domSettledMs !== null) {
              initialDomSettledMs.push(initialCorrelation.domSettledMs);
            }
            if (
              initialCorrelation.correlated &&
              initialCorrelation.correlatedPresentationMs !== null
            ) {
              initialCorrelatedMs.push(initialCorrelation.correlatedPresentationMs);
            } else {
              unverifiedReasons.push(
                `run-${runIdx} initial: ${initialCorrelation.unverifiedReason ?? 'uncorrelated'}`,
              );
            }

            if (ordinaryResult) {
              if (
                ordinaryResult.record.correlated &&
                ordinaryResult.rawCorrelatedPresentationMs !== null
              ) {
                ordinaryCorrelatedMs.push(ordinaryResult.rawCorrelatedPresentationMs);
              } else {
                unverifiedReasons.push(
                  `run-${runIdx} ordinary: ${String(ordinaryResult.record.unverifiedReason ?? 'uncorrelated')}`,
                );
              }
            }
            if (largeResult) {
              if (
                largeResult.record.correlated &&
                largeResult.rawCorrelatedPresentationMs !== null
              ) {
                largeCorrelatedMs.push(largeResult.rawCorrelatedPresentationMs);
              } else {
                unverifiedReasons.push(
                  `run-${runIdx} large: ${String(largeResult.record.unverifiedReason ?? 'uncorrelated')}`,
                );
              }
            }
          }
        },
      );
    }

    const expectedWarmRuns = 5;
    const initialStats = computeTimingStats(initialCorrelatedMs);
    const initialDomStats = computeTimingStats(initialDomSettledMs);
    const ordinaryStats = computeTimingStats(ordinaryCorrelatedMs);
    const largeStats = computeTimingStats(largeCorrelatedMs);

    const baselineSummaryPath = path.resolve(
      process.env.PERF_BASELINE_SUMMARY ||
        path.join(path.dirname(artifactDir), 'baseline-prod-order', 'summary.json'),
    );

    let baselineComparison: ReturnType<typeof evaluateBaselineComparison>['baselineComparison'] | null =
      null;
    let rawBaselineInitialMedianMs: number | null = null;

    if (mode === 'candidate') {
      const evaluated = evaluateBaselineComparison({
        baselineSummaryPath,
        environment,
        manifest,
        expectedBaselineOrder: getPerfSnapshotUnitOrder('baseline'),
        initialStats,
        initialCorrelatedCount: initialCorrelatedMs.length,
        ordinaryCorrelatedMs,
        largeCorrelatedMs,
        expectedWarmRuns,
      });
      baselineComparison = evaluated.baselineComparison;
      rawBaselineInitialMedianMs = evaluated.rawBaselineInitialMedianMs;
      unverifiedReasons.push(...evaluated.errors);
    }

    const initialGateVerified = initialCorrelatedMs.length === expectedWarmRuns;
    const toggleGateVerified =
      mode === 'baseline' ||
      (ordinaryCorrelatedMs.length === expectedWarmRuns &&
        largeCorrelatedMs.length === expectedWarmRuns);
    const gateStatus =
      unverifiedReasons.length === 0 && initialGateVerified && toggleGateVerified
        ? mode === 'baseline'
          ? 'VERIFIED_BASELINE'
          : baselineComparison?.initialThresholdPassed && baselineComparison?.toggleThresholdPassed
            ? 'VERIFIED_PASS'
            : 'VERIFIED_FAIL'
        : 'UNVERIFIED';

    const report = {
      mode,
      timestampUtc: new Date().toISOString(),
      artifactDir,
      callerRunLabel: process.env.PERF_RUN_ID?.trim() || null,
      invocationId: process.env.HARNX_PERF_INVOCATION_ID || null,
      buildIdentity,
      environment,
      fixture: {
        totalRows: manifest.totalRows,
        runtimeNoteCount: manifest.runtimeNoteCount,
        ordinaryNoteId: manifest.ordinaryNoteId,
        largeNoteId: manifest.largeNoteId,
        largeNoteBytes: manifest.largeNoteBytes,
        rowManifestSha256: manifest.rowManifestSha256,
        snapshotUnitOrder,
        ssePayloadBytes: Buffer.byteLength(ssePayload, 'utf8'),
        ssePayloadSha256,
      },
      isolationClaims: {
        zeroUnrelatedNoteRendersSource:
          'web/src/__tests__/RuntimeNoteProfiler.test.tsx (React.Profiler + Markdown parser counts)',
        productionToggleObservation:
          'sampled V8 CPU profile (non-empty sample count), zero all-page network requests, and strict DOM attribute-only mutation check on details[open]',
      },
      gateStatus,
      unverifiedReasons,
      ...(baselineComparison ? { baselineComparison } : {}),
      initialRenderCorrelatedPresentationMs: initialStats,
      initialRenderDomSettledMs: initialDomStats,
      ...(mode === 'candidate'
        ? {
            ordinaryToggleCorrelatedPresentationMs: ordinaryStats,
            largeToggleCorrelatedPresentationMs: largeStats,
          }
        : {}),
      runs: runDetails,
    };

    fs.writeFileSync(path.join(artifactDir, 'summary.json'), JSON.stringify(report, null, 2));
    console.log(`PERF_SUMMARY ${JSON.stringify(report)}`);

    // Never allow an unverified, initial > +10%, or >=150ms toggle gate to pass silently.
    expect(unverifiedReasons).toEqual([]);
    expect(initialCorrelatedMs).toHaveLength(expectedWarmRuns);
    if (mode === 'candidate') {
      expect(rawBaselineInitialMedianMs).not.toBeNull();
      expect(initialStats.rawMedian).not.toBeNull();
      expect(initialStats.rawMedian!).toBeLessThanOrEqual(
        rawBaselineInitialMedianMs! * INITIAL_REGRESSION_MAX_RATIO,
      );
      expect(ordinaryCorrelatedMs).toHaveLength(expectedWarmRuns);
      expect(largeCorrelatedMs).toHaveLength(expectedWarmRuns);
      for (const ms of ordinaryCorrelatedMs) expect(ms).toBeLessThan(TOGGLE_THRESHOLD_MAX_MS);
      for (const ms of largeCorrelatedMs) expect(ms).toBeLessThan(TOGGLE_THRESHOLD_MAX_MS);
    }
  } finally {
    try {
      await diffPage?.close();
    } finally {
      await sseServer.close();
    }
  }
});

test('R5 production light/dark contrast verification (main transcript & archived history modal)', async (
  { browser },
  testInfo,
) => {
  const mode = (process.env.PERF_MODE ?? 'candidate') as PerfMode;
  test.skip(mode === 'baseline', 'Contrast test targets candidate runtime-note disclosures only');

  const targetDir = path.resolve(process.env.PERF_TARGET_DIR || '.');
  const artifactDir = prepareContrastArtifactDir({
    mode,
    explicitDir: process.env.PERF_ARTIFACT_DIR,
    runStamp: process.env.PERF_RUN_STAMP,
    runId: process.env.PERF_RUN_ID,
    invocationId: process.env.HARNX_PERF_INVOCATION_ID,
    playwrightOutputDirs: [testInfo.project.outputDir],
  });

  const compaction = {
    compaction_seq: 12,
    message_id: 'compaction-contrast-12',
    summary: 'Earlier conversation turns archived for contrast verification.',
    from_seq: 1,
    to_seq: 10,
    kept_count: 3,
  };
  const liveUnit =
    `data: ${JSON.stringify({
      type: 'CUSTOM',
      name: 'history_snapshot_start',
      value: { companions: ['session_compaction', 'history_runtime_notes'] },
    })}\n\n` +
    `data: ${JSON.stringify({
      type: 'MESSAGES_SNAPSHOT',
      messages: [
        {
          id: 'compaction-contrast-12',
          role: 'assistant',
          content: 'Earlier conversation turns archived for contrast verification.',
        },
        {
          id: 'runtime-note-v1-contrast-1',
          role: 'user',
          content: '[Runtime note] Main transcript runtime note body for contrast check.',
        },
        {
          id: 'assistant-contrast-1',
          role: 'assistant',
          content: 'Contrast check assistant message.',
        },
      ],
    })}\n\n` +
    `data: ${JSON.stringify({
      type: 'CUSTOM',
      name: 'session_compaction',
      value: { compaction },
    })}\n\n` +
    `data: ${JSON.stringify({
      type: 'CUSTOM',
      name: 'history_runtime_notes',
      value: { 'runtime-note-v1-contrast-1': 'Timing: 0.4s' },
    })}\n\n` +
    `data: ${JSON.stringify({
      type: 'RUN_FINISHED',
      threadId: 'perf-session',
      runId: 'run-perf-1',
    })}\n\n`;

  const archiveResult = {
    history_snapshot: [
      {
        id: 'arch-rn-contrast-1',
        role: 'user',
        content: '[Runtime note] Archived runtime note body for contrast check.',
      },
    ],
    history_runtime_notes: {
      'arch-rn-contrast-1': 'Context ~190,000 tokens · 1× notice threshold',
    },
    history_reasoning: {},
    next_cursor: null,
    prev_cursor: null,
    earlier_compaction: null,
  };

  const contrastReport: Record<string, unknown> = {
    timestampUtc: new Date().toISOString(),
    callerRunLabel: process.env.PERF_RUN_ID?.trim() || null,
    invocationId: process.env.HARNX_PERF_INVOCATION_ID || null,
    buildIdentity: getBuildIdentity(targetDir),
    schemes: {},
  };
  const sseServer = await startControlledSseServer({ compaction, archiveResult });

  try {
    for (const colorScheme of ['light', 'dark'] as const) {
      sseServer.resetForRun();
      await withIsolatedPerfContext(
        browser,
        {
          viewport: { width: 1440, height: 900 },
          colorScheme,
        },
        { withCdp: false },
        async ({ page }) => {
          await openShellAndWaitStream(page, sseServer, () => false, []);
          sseServer.releaseSnapshotUnit(liveUnit);

          const mainRow = page.getByTestId('runtime-note-row').first();
          await expect(mainRow).toBeVisible();

          const measureSurface = async (containerSelector: string) => {
            const root = page.locator(containerSelector).first();
            const details = root.locator('details.aui-runtime-note');
            const summary = root.locator('summary.aui-runtime-note-summary');
            const chevron = root.locator('.aui-runtime-note-chevron');
            const body = root.locator('.aui-runtime-note-body');

            // 1. Focus summary via keyboard Tab so :focus-visible activates naturally.
            await page.mouse.move(1, 1);
            if (containerSelector.includes('runtime-note-row')) {
              await page.getByTestId('show-earlier-history-btn').focus();
            }
            for (let step = 0; step < 60; step += 1) {
              const isFocused = await summary.evaluate((el) => document.activeElement === el);
              if (isFocused) break;
              await page.keyboard.press('Tab');
            }
            const focusMeta = await summary.evaluate((el) => ({
              active: document.activeElement === el,
              focusVisible: el.matches(':focus-visible'),
              outlineWidth: parseFloat(getComputedStyle(el).outlineWidth),
            }));
            expect(focusMeta.active).toBe(true);
            expect(focusMeta.focusVisible).toBe(true);
            expect(focusMeta.outlineWidth).toBeGreaterThanOrEqual(2);

            const baseEval = await root.evaluate((el) => {
              const canvas = document.createElement('canvas');
              canvas.width = 1;
              canvas.height = 1;
              const ctx = canvas.getContext('2d')!;
              const parseCssColor = (cssColor: string): [number, number, number, number] => {
                ctx.clearRect(0, 0, 1, 1);
                ctx.fillStyle = 'rgba(0,0,0,0)';
                ctx.fillStyle = cssColor;
                ctx.fillRect(0, 0, 1, 1);
                const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
                return [r, g, b, a / 255];
              };
              const blend = (
                fg: [number, number, number, number],
                bg: [number, number, number, number],
              ): [number, number, number, number] => {
                const a = fg[3] + bg[3] * (1 - fg[3]);
                if (a === 0) return [0, 0, 0, 0];
                return [
                  (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
                  (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
                  (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
                  a,
                ];
              };
              const resolveEffectiveBg = (target: Element): [number, number, number, number] => {
                const layers: Array<[number, number, number, number]> = [];
                let cur: Element | null = target;
                while (cur) {
                  const bg = parseCssColor(getComputedStyle(cur).backgroundColor);
                  if (bg[3] > 0) layers.push(bg);
                  cur = cur.parentElement;
                }
                let acc: [number, number, number, number] = [255, 255, 255, 1];
                for (let i = layers.length - 1; i >= 0; i -= 1) {
                  acc = blend(layers[i], acc);
                }
                return acc;
              };
              const relLum = ([r, g, b]: [number, number, number, number]) => {
                const toLin = (c: number) => {
                  const s = c / 255;
                  return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
                };
                return 0.2126 * toLin(r) + 0.7152 * toLin(g) + 0.0722 * toLin(b);
              };
              const contrastRatio = (
                a: [number, number, number, number],
                b: [number, number, number, number],
              ) => {
                const la = relLum(a);
                const lb = relLum(b);
                const lighter = Math.max(la, lb);
                const darker = Math.min(la, lb);
                return (lighter + 0.05) / (darker + 0.05);
              };
              const fmt = ([r, g, b]: [number, number, number, number]) =>
                `rgb(${Math.round(r)}, ${Math.round(g)}, ${Math.round(b)})`;

              const sumEl = el.querySelector('summary.aui-runtime-note-summary')!;
              const chevEl = el.querySelector('.aui-runtime-note-chevron')!;
              const sumBg = resolveEffectiveBg(sumEl);
              const outerBg = resolveEffectiveBg(el);
              const sumFg = blend(parseCssColor(getComputedStyle(sumEl).color), sumBg);
              const chevFg = blend(parseCssColor(getComputedStyle(chevEl).color), sumBg);
              const outlineColor = blend(
                parseCssColor(getComputedStyle(sumEl).outlineColor),
                outerBg,
              );

              return {
                summaryBg: fmt(sumBg),
                summaryFg: fmt(sumFg),
                summaryNormalContrast: contrastRatio(sumFg, sumBg),
                chevronFg: fmt(chevFg),
                chevronContrast: contrastRatio(chevFg, sumBg),
                outerBg: fmt(outerBg),
                outlineColor: fmt(outlineColor),
                focusOutlineVsOuterContrast: contrastRatio(outlineColor, outerBg),
                focusOutlineVsSummaryContrast: contrastRatio(outlineColor, sumBg),
              };
            });

            // 2. Hover state on summary.
            await summary.hover();
            const hoverEval = await summary.evaluate((sumEl) => {
              const canvas = document.createElement('canvas');
              canvas.width = 1;
              canvas.height = 1;
              const ctx = canvas.getContext('2d')!;
              const parseCssColor = (cssColor: string): [number, number, number, number] => {
                ctx.clearRect(0, 0, 1, 1);
                ctx.fillStyle = 'rgba(0,0,0,0)';
                ctx.fillStyle = cssColor;
                ctx.fillRect(0, 0, 1, 1);
                const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
                return [r, g, b, a / 255];
              };
              const blend = (
                fg: [number, number, number, number],
                bg: [number, number, number, number],
              ): [number, number, number, number] => {
                const a = fg[3] + bg[3] * (1 - fg[3]);
                if (a === 0) return [0, 0, 0, 0];
                return [
                  (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
                  (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
                  (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
                  a,
                ];
              };
              const layers: Array<[number, number, number, number]> = [];
              let cur: Element | null = sumEl;
              while (cur) {
                const bg = parseCssColor(getComputedStyle(cur).backgroundColor);
                if (bg[3] > 0) layers.push(bg);
                cur = cur.parentElement;
              }
              let bgAcc: [number, number, number, number] = [255, 255, 255, 1];
              for (let i = layers.length - 1; i >= 0; i -= 1) {
                bgAcc = blend(layers[i], bgAcc);
              }
              const fg = blend(parseCssColor(getComputedStyle(sumEl).color), bgAcc);
              const toLin = (c: number) => {
                const s = c / 255;
                return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
              };
              const lum = (col: [number, number, number, number]) =>
                0.2126 * toLin(col[0]) + 0.7152 * toLin(col[1]) + 0.0722 * toLin(col[2]);
              const ratio = (Math.max(lum(fg), lum(bgAcc)) + 0.05) / (Math.min(lum(fg), lum(bgAcc)) + 0.05);
              return {
                summaryHoverBg: `rgb(${Math.round(bgAcc[0])}, ${Math.round(bgAcc[1])}, ${Math.round(bgAcc[2])})`,
                summaryHoverFg: `rgb(${Math.round(fg[0])}, ${Math.round(fg[1])}, ${Math.round(fg[2])})`,
                summaryHoverContrast: ratio,
              };
            });

            // 3. Expand disclosure and measure body text contrast.
            await summary.click();
            await expect(details).toHaveAttribute('open', '');
            await expect(body).toBeVisible();
            const bodyEval = await body.evaluate((bodyEl) => {
              const canvas = document.createElement('canvas');
              canvas.width = 1;
              canvas.height = 1;
              const ctx = canvas.getContext('2d')!;
              const parseCssColor = (cssColor: string): [number, number, number, number] => {
                ctx.clearRect(0, 0, 1, 1);
                ctx.fillStyle = 'rgba(0,0,0,0)';
                ctx.fillStyle = cssColor;
                ctx.fillRect(0, 0, 1, 1);
                const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
                return [r, g, b, a / 255];
              };
              const blend = (
                fg: [number, number, number, number],
                bg: [number, number, number, number],
              ): [number, number, number, number] => {
                const a = fg[3] + bg[3] * (1 - fg[3]);
                if (a === 0) return [0, 0, 0, 0];
                return [
                  (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
                  (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
                  (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
                  a,
                ];
              };
              const layers: Array<[number, number, number, number]> = [];
              let cur: Element | null = bodyEl;
              while (cur) {
                const bg = parseCssColor(getComputedStyle(cur).backgroundColor);
                if (bg[3] > 0) layers.push(bg);
                cur = cur.parentElement;
              }
              let bgAcc: [number, number, number, number] = [255, 255, 255, 1];
              for (let i = layers.length - 1; i >= 0; i -= 1) {
                bgAcc = blend(layers[i], bgAcc);
              }
              const fg = blend(parseCssColor(getComputedStyle(bodyEl).color), bgAcc);
              const toLin = (c: number) => {
                const s = c / 255;
                return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
              };
              const lum = (col: [number, number, number, number]) =>
                0.2126 * toLin(col[0]) + 0.7152 * toLin(col[1]) + 0.0722 * toLin(col[2]);
              const ratio = (Math.max(lum(fg), lum(bgAcc)) + 0.05) / (Math.min(lum(fg), lum(bgAcc)) + 0.05);
              return {
                bodyBg: `rgb(${Math.round(bgAcc[0])}, ${Math.round(bgAcc[1])}, ${Math.round(bgAcc[2])})`,
                bodyFg: `rgb(${Math.round(fg[0])}, ${Math.round(fg[1])}, ${Math.round(fg[2])})`,
                bodyContrast: ratio,
              };
            });
            await expect(chevron).toBeVisible();

            const rawCombined: RawContrastMetrics = { ...baseEval, ...hoverEval, ...bodyEval };
            // Gate on RAW unrounded contrast values; round only for report display.
            expect(rawCombined.summaryNormalContrast).toBeGreaterThanOrEqual(4.5);
            expect(rawCombined.summaryHoverContrast).toBeGreaterThanOrEqual(4.5);
            expect(rawCombined.bodyContrast).toBeGreaterThanOrEqual(4.5);
            expect(rawCombined.chevronContrast).toBeGreaterThanOrEqual(3.0);
            expect(rawCombined.focusOutlineVsOuterContrast).toBeGreaterThanOrEqual(3.0);
            expect(rawCombined.focusOutlineVsSummaryContrast).toBeGreaterThanOrEqual(3.0);
            return formatContrastReportMetrics(rawCombined);
          };

          const mainContrast = await measureSurface('[data-testid="runtime-note-row"]');

          // Open Archived History modal and measure archived runtime-note contrast as well.
          await page.getByTestId('show-earlier-history-btn').click();
          await expect(page.getByRole('dialog')).toBeVisible();
          await expect(page.getByTestId('archived-runtime-note')).toBeVisible();
          const archiveContrast = await measureSurface('[data-testid="archived-runtime-note"]');

          (contrastReport.schemes as Record<string, unknown>)[colorScheme] = {
            main: mainContrast,
            archive: archiveContrast,
          };
        },
      );
    }

    fs.writeFileSync(
      path.join(artifactDir, 'contrast-report.json'),
      JSON.stringify(contrastReport, null, 2),
    );
    console.log(`CONTRAST_REPORT ${JSON.stringify(contrastReport)}`);
  } finally {
    await sseServer.close();
  }
});
