import { test, expect, type CDPSession, type Page } from '@playwright/test';
import { execSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import {
  buildPerfManifest,
  buildPerfSnapshotUnitSse,
  getPerfSnapshotUnitOrder,
  type PerfManifest,
} from './perfRuntimeNotesFixture';

type PerfMode = 'baseline' | 'candidate';

const EXPECTED_BASELINE_GIT_HEAD = '0fbba17d68723973564b10044b2bd44d86c2d52a';

interface TraceEvent {
  cat?: string;
  name?: string;
  ph?: string;
  ts?: number;
  dur?: number;
  pid?: number;
  tid?: number;
  id?: string;
  id2?: { local?: string; global?: string };
  args?: Record<string, unknown>;
}

interface CpuProfileNode {
  id: number;
  callFrame?: {
    functionName?: string;
    url?: string;
    lineNumber?: number;
    columnNumber?: number;
  };
  hitCount?: number;
  children?: number[];
}

interface CpuProfile {
  nodes?: CpuProfileNode[];
  samples?: number[];
  timeDeltas?: number[];
  startTime?: number;
  endTime?: number;
}

interface ControlledSseServer {
  origin: string;
  resetForRun: () => void;
  waitForStreamReady: () => Promise<void>;
  releaseSnapshotUnit: (payload: string) => void;
  close: () => Promise<void>;
}

interface TargetVisualRegion {
  x: number;
  y: number;
  width: number;
  height: number;
  viewportWidth: number;
  viewportHeight: number;
}

interface CorrelationResult {
  correlated: boolean;
  unverifiedReason: string | null;
  rendererPid: number | null;
  layerTreeId: number | null;
  startTs: number;
  settledTs: number;
  domSettledMs: number;
  raf2Ms: number | null;
  correlatedPresentationMs: number | null;
  correlatedScreenshotMs: number | null;
  commitSeqId: number | null;
  mainFrameId: string | null;
  presentedSeq: number | null;
  presentedSourceId: number | null;
  pipelineState: string | null;
  pipelineHasMissingContent: boolean | null;
  pipelineCheckerboardedRaster: boolean | null;
  pipelineCheckerboardedRecord: boolean | null;
  pixelDiff: { changedPixels: number; totalPixels: number } | null;
  targetPixelDiff: { changedPixels: number; totalPixels: number } | null;
  presentedScreenshotB64: string | null;
  layoutCount: number;
  layoutDurMs: number;
  layoutDirtyObjects: number[];
  layoutTotalObjects: number[];
  updateLayoutTreeCount: number;
  updateLayoutTreeDurMs: number;
  paintCount: number;
  paintDurMs: number;
  jsDurMs: number;
  topJs: Array<{ fn: string | undefined; durMs: number }>;
}

function getBuildIdentity(targetDir: string) {
  let gitHead = 'unknown';
  let gitDirty = 'unknown';
  try {
    gitHead = execSync(`git -C ${JSON.stringify(targetDir)} rev-parse HEAD`, {
      encoding: 'utf8',
    }).trim();
    gitDirty = execSync(`git -C ${JSON.stringify(targetDir)} status --short`, {
      encoding: 'utf8',
    }).trim();
  } catch {
    // Ignore when targetDir is outside a git worktree.
  }
  const assetsDir = path.join(targetDir, 'dist', 'assets');
  const distAssets = fs.existsSync(assetsDir) ? fs.readdirSync(assetsDir).sort() : [];
  return {
    targetDir,
    gitHead,
    gitDirtyLines: gitDirty ? gitDirty.split('\n') : [],
    distAssets,
  };
}

async function startControlledSseServer(options?: {
  compaction?: Record<string, unknown> | null;
  archiveResult?: Record<string, unknown>;
}): Promise<ControlledSseServer> {
  const openStreams = new Set<http.ServerResponse>();
  let activePostRes: http.ServerResponse | null = null;
  let streamReadyResolve: (() => void) | null = null;
  let streamReadyPromise = new Promise<void>((resolve) => {
    streamReadyResolve = resolve;
  });

  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
    res.setHeader('Access-Control-Allow-Origin', '*');
    res.setHeader('Access-Control-Allow-Headers', 'content-type, x-harnx-snapshot-features');
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, OPTIONS');

    if (req.method === 'OPTIONS') {
      res.writeHead(204);
      res.end();
      return;
    }

    if (req.method === 'GET' && reqUrl.pathname === '/v1/agents') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          data: [{ name: 'coding/coder', description: 'Perf coding agent' }],
        }),
      );
      return;
    }

    if (req.method === 'GET' && reqUrl.pathname === '/v1/agents/coding%2Fcoder/sessions') {
      const sessions = [
        {
          session_id: 'perf-session',
          title: 'Perf 1000',
          repository: 'dobesv/harnx',
          branch: 'perf',
          updated_at: '2026-12-19T00:00:00.000Z',
          unread: false,
        },
      ];
      res.writeHead(200, { 'Content-Type': 'application/json' });
      if (reqUrl.searchParams.has('limit') || reqUrl.searchParams.has('cursor')) {
        res.end(JSON.stringify({ sessions, next_cursor: null }));
      } else {
        res.end(JSON.stringify(sessions));
      }
      return;
    }

    if (
      req.method === 'GET' &&
      reqUrl.pathname === '/v1/agents/coding%2Fcoder/sessions/perf-session/events'
    ) {
      res.writeHead(200, {
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      res.write(': connected\n\n');
      openStreams.add(res);
      req.on('close', () => openStreams.delete(res));
      return;
    }

    if (
      req.method === 'POST' &&
      reqUrl.pathname === '/v1/agents/coding%2Fcoder/sessions/perf-session'
    ) {
      let body = '';
      req.on('data', (chunk) => {
        body += chunk;
      });
      req.on('end', () => {
        if (body.includes('"session/history"') && options?.archiveResult) {
          const parsed = JSON.parse(body) as { id?: number | string };
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(
            JSON.stringify({
              jsonrpc: '2.0',
              id: parsed.id ?? 1,
              result: options.archiveResult,
            }),
          );
          return;
        }

        res.writeHead(200, {
          'Content-Type': 'text/event-stream',
          'Cache-Control': 'no-cache',
          Connection: 'keep-alive',
        });
        res.write(
          `data: ${JSON.stringify({
            type: 'RUN_STARTED',
            threadId: 'perf-session',
            runId: 'run-perf-1',
          })}\n\n`,
        );
        activePostRes = res;
        openStreams.add(res);
        req.on('close', () => openStreams.delete(res));
        streamReadyResolve?.();
      });
      return;
    }

    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => {
    server.listen(0, '127.0.0.1', () => resolve());
  });
  const addr = server.address();
  if (!addr || typeof addr === 'string') {
    throw new Error('Failed to bind local mock SSE server');
  }

  return {
    origin: `http://127.0.0.1:${addr.port}`,
    resetForRun() {
      for (const stream of openStreams) {
        if (!stream.destroyed) stream.end();
      }
      openStreams.clear();
      activePostRes = null;
      streamReadyPromise = new Promise<void>((resolve) => {
        streamReadyResolve = resolve;
      });
    },
    waitForStreamReady() {
      return streamReadyPromise;
    },
    releaseSnapshotUnit(payload: string) {
      if (!activePostRes || activePostRes.destroyed) {
        throw new Error('No active POST SSE stream to release snapshot unit');
      }
      activePostRes.write(payload);
      activePostRes.end();
      activePostRes = null;
    },
    async close() {
      for (const stream of openStreams) {
        if (!stream.destroyed) stream.end();
      }
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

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

async function computeJpegPixelDiff(
  diffPage: Page,
  beforeB64: string,
  afterB64: string,
  targetRegion?: TargetVisualRegion | null,
): Promise<{
  full: { changedPixels: number; totalPixels: number };
  target: { changedPixels: number; totalPixels: number } | null;
}> {
  return diffPage.evaluate(
    async ({ b64A, b64B, region }) => {
      const decode = (b64: string) =>
        new Promise<HTMLImageElement>((resolve, reject) => {
          const img = new Image();
          img.onload = () => resolve(img);
          img.onerror = () => reject(new Error('Failed to decode trace screenshot JPEG'));
          img.src = `data:image/jpeg;base64,${b64}`;
        });
      const [imgA, imgB] = await Promise.all([decode(b64A), decode(b64B)]);
      const width = Math.min(imgA.width, imgB.width);
      const height = Math.min(imgA.height, imgB.height);
      const canvas = document.createElement('canvas');
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext('2d')!;
      ctx.drawImage(imgA, 0, 0, width, height);
      const dataA = ctx.getImageData(0, 0, width, height).data;
      ctx.clearRect(0, 0, width, height);
      ctx.drawImage(imgB, 0, 0, width, height);
      const dataB = ctx.getImageData(0, 0, width, height).data;

      let changedPixels = 0;
      const totalPixels = width * height;
      for (let i = 0; i < dataA.length; i += 4) {
        const diff =
          Math.abs(dataA[i] - dataB[i]) +
          Math.abs(dataA[i + 1] - dataB[i + 1]) +
          Math.abs(dataA[i + 2] - dataB[i + 2]);
        if (diff > 18) {
          changedPixels += 1;
        }
      }

      let target: { changedPixels: number; totalPixels: number } | null = null;
      if (region && region.viewportWidth > 0 && region.viewportHeight > 0) {
        const scaleX = width / region.viewportWidth;
        const scaleY = height / region.viewportHeight;
        const x0 = Math.max(0, Math.min(width - 1, Math.floor(region.x * scaleX)));
        const y0 = Math.max(0, Math.min(height - 1, Math.floor(region.y * scaleY)));
        const x1 = Math.max(
          x0 + 1,
          Math.min(width, Math.ceil((region.x + region.width) * scaleX)),
        );
        const y1 = Math.max(
          y0 + 1,
          Math.min(height, Math.ceil((region.y + region.height) * scaleY)),
        );
        let targetChanged = 0;
        let targetTotal = 0;
        for (let py = y0; py < y1; py += 1) {
          for (let px = x0; px < x1; px += 1) {
            const idx = (py * width + px) * 4;
            const diff =
              Math.abs(dataA[idx] - dataB[idx]) +
              Math.abs(dataA[idx + 1] - dataB[idx + 1]) +
              Math.abs(dataA[idx + 2] - dataB[idx + 2]);
            targetTotal += 1;
            if (diff > 18) {
              targetChanged += 1;
            }
          }
        }
        target = { changedPixels: targetChanged, totalPixels: targetTotal };
      }

      return {
        full: { changedPixels, totalPixels },
        target,
      };
    },
    { b64A: beforeB64, b64B: afterB64, region: targetRegion ?? null },
  );
}

async function correlatePresentedFrame(
  events: TraceEvent[],
  startMarkName: string,
  settledMarkName: string,
  raf2MarkName: string | null,
  preScreenshotB64: string,
  diffPage: Page,
  targetRegion?: TargetVisualRegion | null,
): Promise<CorrelationResult> {
  const marks = events.filter(
    (e) =>
      e.cat?.includes('blink.user_timing') &&
      (e.name === startMarkName || e.name === settledMarkName || e.name === raf2MarkName) &&
      typeof e.ts === 'number',
  );
  const startEv = marks.find((e) => e.name === startMarkName);
  const settledEv = marks.find((e) => e.name === settledMarkName);
  const raf2Ev = raf2MarkName ? marks.find((e) => e.name === raf2MarkName) : undefined;
  if (!startEv?.ts || !settledEv?.ts) {
    throw new Error(`Missing trace marks: start=${Boolean(startEv)} settled=${Boolean(settledEv)}`);
  }

  const rendererPid = typeof startEv.pid === 'number' ? startEv.pid : null;
  const startTs = startEv.ts;
  const settledTs = settledEv.ts;
  const domSettledMs = (settledTs - startTs) / 1000;
  const raf2Ms = raf2Ev?.ts ? (raf2Ev.ts - startTs) / 1000 : null;

  // Step 1: Earliest Commit on the marked renderer process after DOM settled.
  const commitsAfter =
    rendererPid !== null
      ? events
          .filter(
            (e) =>
              e.ph === 'X' &&
              e.name === 'Commit' &&
              e.pid === rendererPid &&
              typeof e.ts === 'number' &&
              e.ts >= settledTs,
          )
          .sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0))
      : [];
  const commitEv = commitsAfter[0];
  const commitArgs = commitEv?.args as
    | { frameSeqId?: unknown; layerTreeId?: unknown }
    | undefined;
  const commitSeqId =
    typeof commitArgs?.frameSeqId === 'number' ? commitArgs.frameSeqId : null;
  const layerTreeId =
    typeof commitArgs?.layerTreeId === 'number' ? commitArgs.layerTreeId : null;

  // Step 2: Matching ProxyMain::BeginMainFrame on the same renderer process -> main_frame_id.
  const beginMainFrameCandidates =
    commitEv && commitSeqId !== null && rendererPid !== null
      ? events
          .filter(
            (e) =>
              e.ph === 'X' &&
              e.name === 'ProxyMain::BeginMainFrame' &&
              e.pid === rendererPid &&
              typeof e.ts === 'number' &&
              e.ts <= commitEv.ts! &&
              (e.args as { begin_frame_id?: number } | undefined)?.begin_frame_id === commitSeqId,
          )
          .sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0))
      : [];
  const beginMainFrameEv =
    beginMainFrameCandidates.length > 0
      ? beginMainFrameCandidates[beginMainFrameCandidates.length - 1]
      : undefined;
  const mainFrameIdRaw = (
    beginMainFrameEv?.args as { main_frame_pipeline?: { main_frame_id?: unknown } } | undefined
  )?.main_frame_pipeline?.main_frame_id;
  const mainFrameId = mainFrameIdRaw !== undefined ? String(mainFrameIdRaw) : null;

  // Step 3: Earliest MainFrame.Draw on the same renderer process for that main_frame_id
  // carrying both sequence_number and source_id of first draw.
  const drawEv =
    commitEv && mainFrameId !== null && rendererPid !== null
      ? events
          .filter((e) => {
            if (
              e.ph !== 'X' ||
              e.name !== 'MainFrame.Draw' ||
              e.pid !== rendererPid ||
              typeof e.ts !== 'number'
            ) {
              return false;
            }
            if (e.ts < commitEv.ts!) return false;
            const pipeline = (
              e.args as
                | {
                    main_frame_pipeline?: {
                      main_frame_id?: unknown;
                      last_begin_frame_id_during_first_draw?: {
                        sequence_number?: number;
                        source_id?: number;
                      };
                    };
                  }
                | undefined
            )?.main_frame_pipeline;
            if (!pipeline || String(pipeline.main_frame_id) !== mainFrameId) return false;
            const lbf = pipeline.last_begin_frame_id_during_first_draw;
            return (
              typeof lbf?.sequence_number === 'number' &&
              lbf.sequence_number > 0 &&
              typeof lbf?.source_id === 'number'
            );
          })
          .sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0))[0]
      : undefined;
  const firstDrawId = (
    drawEv?.args as
      | {
          main_frame_pipeline?: {
            last_begin_frame_id_during_first_draw?: {
              sequence_number?: number;
              source_id?: number;
            };
          };
        }
      | undefined
  )?.main_frame_pipeline?.last_begin_frame_id_during_first_draw;
  const presentedSeq =
    typeof firstDrawId?.sequence_number === 'number' ? firstDrawId.sequence_number : null;
  const presentedSourceId =
    typeof firstDrawId?.source_id === 'number' ? firstDrawId.source_id : null;

  // Step 4: AnimationFrame::Presentation matching full {source_id, sequence_number} on renderer.
  const presentationEv =
    drawEv && presentedSeq !== null && presentedSourceId !== null && rendererPid !== null
      ? events
          .filter((e) => {
            if (
              e.name !== 'AnimationFrame::Presentation' ||
              e.pid !== rendererPid ||
              typeof e.ts !== 'number'
            ) {
              return false;
            }
            if (e.ts < drawEv.ts!) return false;
            const bfi = (
              e.args as
                | { begin_frame_id?: { sequence_number?: number; source_id?: number } }
                | undefined
            )?.begin_frame_id;
            return bfi?.sequence_number === presentedSeq && bfi?.source_id === presentedSourceId;
          })
          .sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0))[0]
      : undefined;

  // Step 5: Pair PipelineReporter b/e spans by (pid, id2.local) in chronological order, then
  // match frame_source + layer_tree_host_id + presentation timestamp (allowing commitSeqId
  // high-latency fallback ONLY when that span closes at the matched presentation timestamp).
  interface PipelineFrameReporter {
    frame_sequence?: number;
    frame_source?: number;
    layer_tree_host_id?: number;
    state?: string;
    has_missing_content?: boolean;
    checkerboarded_needs_raster?: boolean;
    checkerboarded_needs_record?: boolean;
  }
  const closedSpans: Array<{ beginTs: number; endTs: number; fr: PipelineFrameReporter }> = [];
  if (rendererPid !== null) {
    const openSpans = new Map<string, TraceEvent>();
    const reporterEvents = events
      .filter(
        (e) =>
          e.name === 'PipelineReporter' &&
          e.pid === rendererPid &&
          typeof e.ts === 'number' &&
          (e.ph === 'b' || e.ph === 'e'),
      )
      .sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0));
    for (const ev of reporterEvents) {
      const spanId = ev.id2?.local ?? ev.id2?.global ?? ev.id ?? '';
      const key = `${ev.pid}:${spanId}`;
      if (ev.ph === 'b') {
        openSpans.set(key, ev);
      } else if (ev.ph === 'e') {
        const beginEv = openSpans.get(key);
        if (beginEv && typeof beginEv.ts === 'number') {
          openSpans.delete(key);
          const fr = (beginEv.args as { frame_reporter?: PipelineFrameReporter } | undefined)
            ?.frame_reporter;
          if (fr) {
            closedSpans.push({ beginTs: beginEv.ts, endTs: ev.ts!, fr });
          }
        }
      }
    }
  }

  const matchingSpans =
    presentedSeq !== null && presentedSourceId !== null && presentationEv?.ts !== undefined
      ? closedSpans.filter((span) => {
          if (span.fr.frame_source !== presentedSourceId) return false;
          if (layerTreeId !== null && span.fr.layer_tree_host_id !== layerTreeId) return false;
          if (Math.abs(span.endTs - presentationEv.ts!) > 1000) return false;
          return (
            span.fr.frame_sequence === presentedSeq || span.fr.frame_sequence === commitSeqId
          );
        })
      : [];
  const presentedSpan =
    matchingSpans.find(
      (s) => s.fr.frame_sequence === presentedSeq && s.fr.state === 'STATE_PRESENTED_ALL',
    ) ??
    matchingSpans.find(
      (s) => s.fr.frame_sequence === commitSeqId && s.fr.state === 'STATE_PRESENTED_ALL',
    ) ??
    matchingSpans[0];
  const pipelineReporter = presentedSpan?.fr;

  // Step 6: Screenshot event matching full {source_id, frame_sequence}.
  const screenshotEv =
    drawEv && presentedSeq !== null && presentedSourceId !== null
      ? events
          .filter((e) => {
            if (e.name !== 'Screenshot' || typeof e.ts !== 'number' || e.ts < drawEv.ts!) {
              return false;
            }
            const args = e.args as
              | { frame_sequence?: number; source_id?: number; snapshot?: unknown }
              | undefined;
            return (
              args?.frame_sequence === presentedSeq &&
              args?.source_id === presentedSourceId &&
              typeof args?.snapshot === 'string'
            );
          })
          .sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0))[0]
      : undefined;
  const presentedScreenshotB64 =
    typeof (screenshotEv?.args as { snapshot?: unknown } | undefined)?.snapshot === 'string'
      ? ((screenshotEv!.args as { snapshot: string }).snapshot as string)
      : null;

  // Step 7: Visual pixel change check against pre-action screenshot (full frame + target region).
  let pixelDiff: { changedPixels: number; totalPixels: number } | null = null;
  let targetPixelDiff: { changedPixels: number; totalPixels: number } | null = null;
  if (presentedScreenshotB64) {
    const diffRes = await computeJpegPixelDiff(
      diffPage,
      preScreenshotB64,
      presentedScreenshotB64,
      targetRegion,
    );
    pixelDiff = diffRes.full;
    targetPixelDiff = diffRes.target;
  }

  let unverifiedReason: string | null = null;
  if (rendererPid === null) {
    unverifiedReason = `Missing renderer pid on ${startMarkName}`;
  } else if (!commitEv || commitSeqId === null) {
    unverifiedReason = `No Commit event on pid=${rendererPid} after ${settledMarkName}`;
  } else if (!beginMainFrameEv || mainFrameId === null) {
    unverifiedReason = `No ProxyMain::BeginMainFrame matching Commit frameSeqId=${commitSeqId} on pid=${rendererPid}`;
  } else if (!drawEv || presentedSeq === null || presentedSourceId === null) {
    unverifiedReason = `No MainFrame.Draw with first-draw sequence/source for main_frame_id=${mainFrameId}`;
  } else if (!presentationEv?.ts) {
    unverifiedReason = `No AnimationFrame::Presentation for source_id=${presentedSourceId} sequence=${presentedSeq}`;
  } else if (
    !pipelineReporter ||
    pipelineReporter.state !== 'STATE_PRESENTED_ALL' ||
    pipelineReporter.has_missing_content !== false ||
    pipelineReporter.checkerboarded_needs_raster !== false ||
    pipelineReporter.checkerboarded_needs_record !== false
  ) {
    unverifiedReason = `PipelineReporter incomplete for source_id=${presentedSourceId} layerTreeId=${layerTreeId} sequence=${presentedSeq}: ${JSON.stringify(pipelineReporter ?? null)}`;
  } else if (!screenshotEv?.ts || !presentedScreenshotB64) {
    unverifiedReason = `No Screenshot event matching source_id=${presentedSourceId} sequence=${presentedSeq}`;
  } else if (!pixelDiff || pixelDiff.changedPixels <= 0) {
    unverifiedReason = `Screenshot source_id=${presentedSourceId} sequence=${presentedSeq} showed 0 changed pixels vs pre-action frame`;
  } else if (targetRegion && (!targetPixelDiff || targetPixelDiff.changedPixels <= 0)) {
    unverifiedReason = `Screenshot source_id=${presentedSourceId} sequence=${presentedSeq} showed 0 changed pixels in target region ${JSON.stringify(targetRegion)}`;
  }

  const correlated = unverifiedReason === null;
  const windowEndTs = correlated
    ? Math.max(presentationEv!.ts!, screenshotEv!.ts!)
    : settledTs;

  const isRendererWindowEvent = (e: TraceEvent, name: string) =>
    e.ph === 'X' &&
    e.name === name &&
    (rendererPid === null || e.pid === rendererPid) &&
    typeof e.ts === 'number' &&
    e.ts >= startTs &&
    e.ts <= windowEndTs;

  const windowLayouts = events.filter((e) => isRendererWindowEvent(e, 'Layout'));
  const windowUpdateLayoutTrees = events.filter((e) =>
    isRendererWindowEvent(e, 'UpdateLayoutTree'),
  );
  const windowPaints = events.filter((e) => isRendererWindowEvent(e, 'Paint'));
  const windowJs = events.filter((e) => isRendererWindowEvent(e, 'FunctionCall'));
  const topJs = [...windowJs]
    .sort((a, b) => (b.dur ?? 0) - (a.dur ?? 0))
    .slice(0, 5)
    .map((e) => ({
      fn: (e.args as { data?: { functionName?: string } } | undefined)?.data?.functionName,
      durMs: Number(((e.dur ?? 0) / 1000).toFixed(2)),
    }));

  return {
    correlated,
    unverifiedReason,
    rendererPid,
    layerTreeId,
    startTs,
    settledTs,
    domSettledMs,
    raf2Ms,
    correlatedPresentationMs: correlated ? (presentationEv!.ts! - startTs) / 1000 : null,
    correlatedScreenshotMs: correlated ? (screenshotEv!.ts! - startTs) / 1000 : null,
    commitSeqId,
    mainFrameId,
    presentedSeq,
    presentedSourceId,
    pipelineState: pipelineReporter?.state ?? null,
    pipelineHasMissingContent: pipelineReporter?.has_missing_content ?? null,
    pipelineCheckerboardedRaster: pipelineReporter?.checkerboarded_needs_raster ?? null,
    pipelineCheckerboardedRecord: pipelineReporter?.checkerboarded_needs_record ?? null,
    pixelDiff,
    targetPixelDiff,
    presentedScreenshotB64,
    layoutCount: windowLayouts.length,
    layoutDurMs: windowLayouts.reduce((sum, e) => sum + (e.dur ?? 0) / 1000, 0),
    layoutDirtyObjects: windowLayouts
      .map((e) => (e.args as { beginData?: { dirtyObjects?: number } } | undefined)?.beginData?.dirtyObjects)
      .filter((v): v is number => typeof v === 'number'),
    layoutTotalObjects: windowLayouts
      .map((e) => (e.args as { beginData?: { totalObjects?: number } } | undefined)?.beginData?.totalObjects)
      .filter((v): v is number => typeof v === 'number'),
    updateLayoutTreeCount: windowUpdateLayoutTrees.length,
    updateLayoutTreeDurMs: windowUpdateLayoutTrees.reduce((sum, e) => sum + (e.dur ?? 0) / 1000, 0),
    paintCount: windowPaints.length,
    paintDurMs: windowPaints.reduce((sum, e) => sum + (e.dur ?? 0) / 1000, 0),
    jsDurMs: windowJs.reduce((sum, e) => sum + (e.dur ?? 0) / 1000, 0),
    topJs,
  };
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
  const reparsePattern = /marked|remark|micromark|mdast|dompurify|markdown|RuntimeNoteBlock|MessageTextPart/i;
  return {
    observationScope:
      'sampled_v8_cpu_profile_only_not_strict_profiler_render_assertion' as const,
    totalSamples: (profile.samples ?? []).length,
    activeSamples,
    topFunctions: sorted.slice(0, 10),
    markdownOrReactHits: sorted.filter((entry) => reparsePattern.test(entry.fn) || reparsePattern.test(entry.url)),
  };
}

function stats(values: number[]) {
  if (values.length === 0) {
    return {
      samples: [],
      median: null,
      mean: null,
      stdev: null,
      min: null,
      max: null,
    };
  }
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const median =
    sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
  const mean = values.reduce((a, b) => a + b, 0) / values.length;
  const variance =
    values.reduce((acc, v) => acc + (v - mean) ** 2, 0) / values.length;
  return {
    samples: values.map((v) => Number(v.toFixed(2))),
    median: Number(median.toFixed(2)),
    mean: Number(mean.toFixed(2)),
    stdev: Number(Math.sqrt(variance).toFixed(2)),
    min: Number(sorted[0].toFixed(2)),
    max: Number(sorted[sorted.length - 1].toFixed(2)),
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

function getDefaultArtifactDir(mode: PerfMode): string {
  return path.resolve(
    process.env.PERF_ARTIFACT_DIR ||
      path.join(process.cwd(), '.perf-artifacts', 'perf-runtime-notes', `${mode}-prod-order`),
  );
}

function clipRegionToViewport(
  boxes: Array<{ x: number; y: number; width: number; height: number } | null>,
  viewportWidth = 1440,
  viewportHeight = 900,
): TargetVisualRegion | null {
  const valid = boxes.filter(
    (b): b is { x: number; y: number; width: number; height: number } =>
      b !== null && b.width > 0 && b.height > 0,
  );
  if (valid.length === 0) return null;
  const minX = Math.max(0, Math.min(...valid.map((b) => b.x)));
  const minY = Math.max(0, Math.min(...valid.map((b) => b.y)));
  const maxX = Math.min(viewportWidth, Math.max(...valid.map((b) => b.x + b.width)));
  const maxY = Math.min(viewportHeight, Math.max(...valid.map((b) => b.y + b.height)));
  if (maxX <= minX || maxY <= minY) return null;
  return {
    x: minX,
    y: minY,
    width: maxX - minX,
    height: maxY - minY,
    viewportWidth,
    viewportHeight,
  };
}

test('R5 runtime-notes performance benchmark with retained traces, compositor correlation, and toggle profiling', async ({
  browser,
}) => {
  const mode = (process.env.PERF_MODE ?? 'candidate') as PerfMode;
  expect(['baseline', 'candidate']).toContain(mode);

  const targetDir = path.resolve(process.env.PERF_TARGET_DIR || '.');
  const artifactDir = getDefaultArtifactDir(mode);
  const archivedDirs = new Set([
    path.resolve(process.cwd(), '.perf-artifacts', 'perf-runtime-notes', 'baseline'),
    path.resolve(process.cwd(), '.perf-artifacts', 'perf-runtime-notes', 'candidate'),
    path.resolve(process.cwd(), '.perf-artifacts', 'perf-runtime-notes', 'atlas-candidate'),
    path.resolve(
      process.cwd(),
      '.perf-artifacts',
      'perf-runtime-notes',
      'candidate-failed-20261219',
    ),
  ]);
  if (archivedDirs.has(artifactDir)) {
    throw new Error(
      `Refusing to overwrite preserved artifact directory ${artifactDir}; use *-prod-order or a fresh PERF_ARTIFACT_DIR`,
    );
  }
  fs.rmSync(artifactDir, { recursive: true, force: true });
  fs.mkdirSync(artifactDir, { recursive: true });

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
  const diffPage = await browser.newPage();
  await diffPage.goto('about:blank');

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

  try {
    const totalIterations = 6; // 1 warmup + 5 measured warm runs
    for (let runIdx = 0; runIdx < totalIterations; runIdx += 1) {
      sseServer.resetForRun();
      let recordToggleNetwork = false;
      const toggleNetworkRequests: string[] = [];

      const context = await browser.newContext({
        viewport: { width: 1440, height: 900 },
        colorScheme: 'light',
      });
      const page = await context.newPage();
      const cdp = await context.newCDPSession(page);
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
                  const notes = document.querySelectorAll('[data-testid="runtime-note-row"]').length;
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
        diffPage,
        initialTargetRegion,
      );
      if (initialCorrelation.presentedScreenshotB64) {
        fs.writeFileSync(
          path.join(artifactDir, `run-${runIdx}-initial-presented.jpg`),
          Buffer.from(initialCorrelation.presentedScreenshotB64, 'base64'),
        );
      }

      let ordinaryRecord: Record<string, unknown> | null = null;
      let largeRecord: Record<string, unknown> | null = null;

      if (mode === 'candidate') {
        const measureToggle = async (
          label: 'ordinary' | 'large',
          wireId: string,
          expectedMinHeight: number,
        ) => {
          const row = page.locator(`[data-testid="runtime-note-row"][data-wire-id="${wireId}"]`);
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
          fs.writeFileSync(path.join(artifactDir, `run-${runIdx}-${label}-pre.jpg`), preToggleBuf);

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
                  tag: (rec.target as Element).tagName ?? '',
                });
              }
            });
            mo.observe(viewport, {
              childList: true,
              subtree: true,
              attributes: true,
            });
            (window as unknown as Record<string, unknown>).__perfToggleMutations = mutations;

            targetSummary.addEventListener(
              'click',
              () => {
                performance.mark('perf:toggle-input');
              },
              { capture: true, once: true },
            );

            (window as unknown as Record<string, unknown>).__perfTogglePromise = new Promise<void>(
              (resolve) => {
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
                  openObs.observe(targetDetails, { attributes: true, attributeFilter: ['open'] });
                }
              },
            );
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
          expect(mutationList).toEqual([{ type: 'attributes', attr: 'open', tag: 'DETAILS' }]);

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
            diffPage,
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
            wireId,
            correlated: toggleCorrelation.correlated,
            unverifiedReason: toggleCorrelation.unverifiedReason,
            rendererPid: toggleCorrelation.rendererPid,
            layerTreeId: toggleCorrelation.layerTreeId,
            correlatedPresentationMs: toggleCorrelation.correlatedPresentationMs
              ? Number(toggleCorrelation.correlatedPresentationMs.toFixed(2))
              : null,
            correlatedScreenshotMs: toggleCorrelation.correlatedScreenshotMs
              ? Number(toggleCorrelation.correlatedScreenshotMs.toFixed(2))
              : null,
            domSettledMs: Number(toggleCorrelation.domSettledMs.toFixed(2)),
            raf2Ms: toggleCorrelation.raf2Ms ? Number(toggleCorrelation.raf2Ms.toFixed(2)) : null,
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
          };
        };

        ordinaryRecord = await measureToggle('ordinary', manifest.ordinaryNoteId, 20);
        largeRecord = await measureToggle('large', manifest.largeNoteId, 200);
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
          correlatedPresentationMs: initialCorrelation.correlatedPresentationMs
            ? Number(initialCorrelation.correlatedPresentationMs.toFixed(2))
            : null,
          correlatedScreenshotMs: initialCorrelation.correlatedScreenshotMs
            ? Number(initialCorrelation.correlatedScreenshotMs.toFixed(2))
            : null,
          domSettledMs: Number(initialCorrelation.domSettledMs.toFixed(2)),
          raf2Ms: initialCorrelation.raf2Ms ? Number(initialCorrelation.raf2Ms.toFixed(2)) : null,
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
        ...(ordinaryRecord ? { ordinaryToggle: ordinaryRecord } : {}),
        ...(largeRecord ? { largeToggle: largeRecord } : {}),
      };
      runDetails.push(runRecord);
      console.log(`PERF_RUN ${JSON.stringify(runRecord)}`);

      if (!isWarmup) {
        initialDomSettledMs.push(initialCorrelation.domSettledMs);
        if (initialCorrelation.correlated && initialCorrelation.correlatedPresentationMs !== null) {
          initialCorrelatedMs.push(initialCorrelation.correlatedPresentationMs);
        } else {
          unverifiedReasons.push(
            `run-${runIdx} initial: ${initialCorrelation.unverifiedReason ?? 'uncorrelated'}`,
          );
        }

        if (ordinaryRecord) {
          if (
            ordinaryRecord.correlated &&
            typeof ordinaryRecord.correlatedPresentationMs === 'number'
          ) {
            ordinaryCorrelatedMs.push(ordinaryRecord.correlatedPresentationMs);
          } else {
            unverifiedReasons.push(
              `run-${runIdx} ordinary: ${String(ordinaryRecord.unverifiedReason ?? 'uncorrelated')}`,
            );
          }
        }
        if (largeRecord) {
          if (largeRecord.correlated && typeof largeRecord.correlatedPresentationMs === 'number') {
            largeCorrelatedMs.push(largeRecord.correlatedPresentationMs);
          } else {
            unverifiedReasons.push(
              `run-${runIdx} large: ${String(largeRecord.unverifiedReason ?? 'uncorrelated')}`,
            );
          }
        }
      }

      await cdp.detach();
      await context.close();
    }

    const expectedWarmRuns = 5;
    const initialStats = stats(initialCorrelatedMs);
    const initialDomStats = stats(initialDomSettledMs);
    const ordinaryStats = stats(ordinaryCorrelatedMs);
    const largeStats = stats(largeCorrelatedMs);

    const INITIAL_REGRESSION_MAX_RATIO = 1.1; // Canonical +10% provisional threshold
    const baselineSummaryPath = path.resolve(
      process.env.PERF_BASELINE_SUMMARY ||
        path.join(path.dirname(artifactDir), 'baseline-prod-order', 'summary.json'),
    );

    let baselineComparison: {
      baselineSummaryPath: string;
      baselineValidated: boolean;
      baselineTimestampUtc: string | null;
      baselineGitHead: string | null;
      baselineRowManifestSha256: string | null;
      baselineSnapshotUnitOrder: string[] | null;
      baselineInitialMedianMs: number | null;
      candidateInitialMedianMs: number | null;
      initialDeltaMs: number | null;
      initialDeltaPct: number | null;
      initialThresholdMaxPct: number;
      initialThresholdMaxMs: number | null;
      initialThresholdPassed: boolean;
      toggleThresholdMaxMs: number;
      toggleThresholdPassed: boolean;
    } | null = null;

    if (mode === 'candidate') {
      let baselineValidated = false;
      let baselineInitialMedianMs: number | null = null;
      let baselineTimestampUtc: string | null = null;
      let baselineGitHead: string | null = null;
      let baselineRowManifestSha256: string | null = null;
      let baselineSnapshotUnitOrder: string[] | null = null;

      if (!fs.existsSync(baselineSummaryPath)) {
        unverifiedReasons.push(
          `baseline summary missing at ${baselineSummaryPath}; cannot verify initial <= +10% threshold`,
        );
      } else {
        try {
          const parsedBaseline = JSON.parse(fs.readFileSync(baselineSummaryPath, 'utf8')) as {
            mode?: unknown;
            gateStatus?: unknown;
            timestampUtc?: unknown;
            buildIdentity?: { gitHead?: unknown; gitDirtyLines?: unknown };
            environment?: {
              browserVersion?: unknown;
              cpuModel?: unknown;
              cpuCount?: unknown;
              viewport?: unknown;
              cpuThrottle?: unknown;
            };
            fixture?: {
              totalRows?: unknown;
              runtimeNoteCount?: unknown;
              largeNoteBytes?: unknown;
              rowManifestSha256?: unknown;
              snapshotUnitOrder?: unknown;
            };
            initialRenderCorrelatedPresentationMs?: { median?: unknown };
          };
          const medianVal = parsedBaseline.initialRenderCorrelatedPresentationMs?.median;
          const expectedBaselineOrder = getPerfSnapshotUnitOrder('baseline');
          const baselineErrors: string[] = [];

          if (parsedBaseline.mode !== 'baseline') {
            baselineErrors.push(`baseline mode=${String(parsedBaseline.mode)} !== baseline`);
          }
          if (
            parsedBaseline.gateStatus !== 'VERIFIED_BASELINE' ||
            typeof medianVal !== 'number' ||
            !Number.isFinite(medianVal) ||
            medianVal <= 0
          ) {
            baselineErrors.push(
              `baseline gateStatus=${String(parsedBaseline.gateStatus)} or invalid median=${String(medianVal)}`,
            );
          }
          if (parsedBaseline.buildIdentity?.gitHead !== EXPECTED_BASELINE_GIT_HEAD) {
            baselineErrors.push(
              `baseline gitHead=${String(parsedBaseline.buildIdentity?.gitHead)} !== ${EXPECTED_BASELINE_GIT_HEAD}`,
            );
          }
          if (
            !Array.isArray(parsedBaseline.buildIdentity?.gitDirtyLines) ||
            parsedBaseline.buildIdentity.gitDirtyLines.length > 0
          ) {
            baselineErrors.push('baseline buildIdentity.gitDirtyLines is non-empty or missing');
          }
          if (
            parsedBaseline.environment?.browserVersion !== environment.browserVersion ||
            parsedBaseline.environment?.cpuModel !== environment.cpuModel ||
            parsedBaseline.environment?.cpuCount !== environment.cpuCount ||
            parsedBaseline.environment?.viewport !== environment.viewport ||
            parsedBaseline.environment?.cpuThrottle !== environment.cpuThrottle
          ) {
            baselineErrors.push(
              `baseline environment mismatch: ${JSON.stringify(parsedBaseline.environment ?? null)} vs ${JSON.stringify(environment)}`,
            );
          }
          if (
            parsedBaseline.fixture?.rowManifestSha256 !== manifest.rowManifestSha256 ||
            parsedBaseline.fixture?.totalRows !== manifest.totalRows ||
            parsedBaseline.fixture?.runtimeNoteCount !== manifest.runtimeNoteCount ||
            parsedBaseline.fixture?.largeNoteBytes !== manifest.largeNoteBytes
          ) {
            baselineErrors.push(
              `baseline rowManifestSha256/fixture mismatch: ${String(parsedBaseline.fixture?.rowManifestSha256 ?? null)} vs ${manifest.rowManifestSha256}`,
            );
          }
          if (
            !Array.isArray(parsedBaseline.fixture?.snapshotUnitOrder) ||
            JSON.stringify(parsedBaseline.fixture.snapshotUnitOrder) !==
              JSON.stringify(expectedBaselineOrder)
          ) {
            baselineErrors.push(
              `baseline snapshotUnitOrder=${JSON.stringify(parsedBaseline.fixture?.snapshotUnitOrder ?? null)} !== ${JSON.stringify(expectedBaselineOrder)}`,
            );
          }

          baselineTimestampUtc =
            typeof parsedBaseline.timestampUtc === 'string' ? parsedBaseline.timestampUtc : null;
          baselineGitHead =
            typeof parsedBaseline.buildIdentity?.gitHead === 'string'
              ? parsedBaseline.buildIdentity.gitHead
              : null;
          baselineRowManifestSha256 =
            typeof parsedBaseline.fixture?.rowManifestSha256 === 'string'
              ? parsedBaseline.fixture.rowManifestSha256
              : null;
          baselineSnapshotUnitOrder = Array.isArray(parsedBaseline.fixture?.snapshotUnitOrder)
            ? parsedBaseline.fixture.snapshotUnitOrder.map((v) => String(v))
            : null;

          if (baselineErrors.length > 0) {
            unverifiedReasons.push(
              `baseline summary at ${baselineSummaryPath} failed compatibility checks: ${baselineErrors.join('; ')}`,
            );
          } else {
            baselineValidated = true;
            baselineInitialMedianMs = medianVal as number;
          }
        } catch (err) {
          unverifiedReasons.push(
            `failed to parse baseline summary at ${baselineSummaryPath}: ${err instanceof Error ? err.message : String(err)}`,
          );
        }
      }

      const initialThresholdMaxMs =
        baselineValidated && baselineInitialMedianMs !== null
          ? Number((baselineInitialMedianMs * INITIAL_REGRESSION_MAX_RATIO).toFixed(2))
          : null;
      const initialDeltaMs =
        baselineValidated &&
        baselineInitialMedianMs !== null &&
        initialStats.median !== null &&
        initialCorrelatedMs.length === expectedWarmRuns
          ? Number((initialStats.median - baselineInitialMedianMs).toFixed(2))
          : null;
      const initialDeltaPct =
        baselineValidated &&
        baselineInitialMedianMs !== null &&
        initialStats.median !== null &&
        initialCorrelatedMs.length === expectedWarmRuns
          ? Number(
              (
                ((initialStats.median - baselineInitialMedianMs) / baselineInitialMedianMs) *
                100
              ).toFixed(2),
            )
          : null;
      const initialThresholdPassed =
        baselineValidated &&
        baselineInitialMedianMs !== null &&
        initialStats.median !== null &&
        initialCorrelatedMs.length === expectedWarmRuns &&
        initialStats.median <= baselineInitialMedianMs * INITIAL_REGRESSION_MAX_RATIO;
      const toggleThresholdPassed =
        ordinaryCorrelatedMs.length === expectedWarmRuns &&
        largeCorrelatedMs.length === expectedWarmRuns &&
        ordinaryCorrelatedMs.every((v) => v < 100) &&
        largeCorrelatedMs.every((v) => v < 100);

      baselineComparison = {
        baselineSummaryPath,
        baselineValidated,
        baselineTimestampUtc,
        baselineGitHead,
        baselineRowManifestSha256,
        baselineSnapshotUnitOrder,
        baselineInitialMedianMs,
        candidateInitialMedianMs: initialStats.median,
        initialDeltaMs,
        initialDeltaPct,
        initialThresholdMaxPct: 10,
        initialThresholdMaxMs,
        initialThresholdPassed,
        toggleThresholdMaxMs: 100,
        toggleThresholdPassed,
      };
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
        zeroUnrelatedNoteRendersSource: 'web/src/__tests__/RuntimeNoteProfiler.test.tsx (React.Profiler + Markdown parser counts)',
        productionToggleObservation: 'sampled V8 CPU profile (non-empty sample count), zero all-page network requests, and strict DOM attribute-only mutation check on details[open]',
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

    // Never allow an unverified, initial > +10%, or >=100ms toggle gate to pass silently.
    expect(unverifiedReasons).toEqual([]);
    expect(initialCorrelatedMs).toHaveLength(expectedWarmRuns);
    if (mode === 'candidate') {
      expect(baselineComparison?.baselineInitialMedianMs).not.toBeNull();
      expect(initialStats.median).toBeLessThanOrEqual(
        baselineComparison!.baselineInitialMedianMs! * INITIAL_REGRESSION_MAX_RATIO,
      );
      expect(ordinaryCorrelatedMs).toHaveLength(expectedWarmRuns);
      expect(largeCorrelatedMs).toHaveLength(expectedWarmRuns);
      for (const ms of ordinaryCorrelatedMs) expect(ms).toBeLessThan(100);
      for (const ms of largeCorrelatedMs) expect(ms).toBeLessThan(100);
    }
  } finally {
    await diffPage.close();
    await sseServer.close();
  }
});

test('R5 production light/dark contrast verification (main transcript & archived history modal)', async ({
  browser,
}) => {
  const mode = (process.env.PERF_MODE ?? 'candidate') as PerfMode;
  test.skip(mode === 'baseline', 'Contrast test targets candidate runtime-note disclosures only');

  const targetDir = path.resolve(process.env.PERF_TARGET_DIR || '.');
  const artifactDir = getDefaultArtifactDir(mode);
  fs.mkdirSync(artifactDir, { recursive: true });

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

  const sseServer = await startControlledSseServer({ compaction, archiveResult });
  const contrastReport: Record<string, unknown> = {
    timestampUtc: new Date().toISOString(),
    buildIdentity: getBuildIdentity(targetDir),
    schemes: {},
  };

  try {
    for (const colorScheme of ['light', 'dark'] as const) {
      sseServer.resetForRun();
      const context = await browser.newContext({
        viewport: { width: 1440, height: 900 },
        colorScheme,
      });
      const page = await context.newPage();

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
            return Number(((lighter + 0.05) / (darker + 0.05)).toFixed(2));
          };
          const fmt = ([r, g, b]: [number, number, number, number]) =>
            `rgb(${Math.round(r)}, ${Math.round(g)}, ${Math.round(b)})`;

          const sumEl = el.querySelector('summary.aui-runtime-note-summary')!;
          const chevEl = el.querySelector('.aui-runtime-note-chevron')!;
          const sumBg = resolveEffectiveBg(sumEl);
          const outerBg = resolveEffectiveBg(el);
          const sumFg = blend(parseCssColor(getComputedStyle(sumEl).color), sumBg);
          const chevFg = blend(parseCssColor(getComputedStyle(chevEl).color), sumBg);
          const outlineColor = blend(parseCssColor(getComputedStyle(sumEl).outlineColor), outerBg);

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
          const ratio = Number(
            ((Math.max(lum(fg), lum(bgAcc)) + 0.05) / (Math.min(lum(fg), lum(bgAcc)) + 0.05)).toFixed(
              2,
            ),
          );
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
          const ratio = Number(
            ((Math.max(lum(fg), lum(bgAcc)) + 0.05) / (Math.min(lum(fg), lum(bgAcc)) + 0.05)).toFixed(
              2,
            ),
          );
          return {
            bodyBg: `rgb(${Math.round(bgAcc[0])}, ${Math.round(bgAcc[1])}, ${Math.round(bgAcc[2])})`,
            bodyFg: `rgb(${Math.round(fg[0])}, ${Math.round(fg[1])}, ${Math.round(fg[2])})`,
            bodyContrast: ratio,
          };
        });
        await expect(chevron).toBeVisible();

        const combined = { ...baseEval, ...hoverEval, ...bodyEval };
        expect(combined.summaryNormalContrast).toBeGreaterThanOrEqual(4.5);
        expect(combined.summaryHoverContrast).toBeGreaterThanOrEqual(4.5);
        expect(combined.bodyContrast).toBeGreaterThanOrEqual(4.5);
        expect(combined.chevronContrast).toBeGreaterThanOrEqual(3.0);
        expect(combined.focusOutlineVsOuterContrast).toBeGreaterThanOrEqual(3.0);
        expect(combined.focusOutlineVsSummaryContrast).toBeGreaterThanOrEqual(3.0);
        return combined;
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
      await context.close();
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
