import type { BrowserContextOptions, CDPSession, Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import type { PerfManifest } from './perfRuntimeNotesFixture';

export const EXPECTED_BASELINE_GIT_HEAD = '0fbba17d68723973564b10044b2bd44d86c2d52a';
export const INITIAL_REGRESSION_MAX_RATIO = 1.1; // Canonical +10% provisional threshold
export const TOGGLE_THRESHOLD_MAX_MS = 150;

export interface TraceEvent {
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

export interface CpuProfileNode {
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

export interface CpuProfile {
  nodes?: CpuProfileNode[];
  samples?: number[];
  timeDeltas?: number[];
  startTime?: number;
  endTime?: number;
}

export interface ControlledSseServer {
  origin: string;
  resetForRun: () => void;
  waitForStreamReady: () => Promise<void>;
  releaseSnapshotUnit: (payload: string) => void;
  getOpenStreamCount: () => number;
  close: () => Promise<void>;
}

export interface TargetVisualRegion {
  x: number;
  y: number;
  width: number;
  height: number;
  viewportWidth: number;
  viewportHeight: number;
}

export interface PixelDiffResult {
  full: { changedPixels: number; totalPixels: number };
  target: { changedPixels: number; totalPixels: number } | null;
}

export interface CorrelationResult {
  correlated: boolean;
  unverifiedReason: string | null;
  rendererPid: number | null;
  layerTreeId: number | null;
  startTs: number | null;
  settledTs: number | null;
  domSettledMs: number | null;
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

export interface TimingStats {
  samples: number[];
  median: number | null;
  rawMedian: number | null;
  mean: number | null;
  stdev: number | null;
  min: number | null;
  max: number | null;
}

export interface RawContrastMetrics {
  summaryBg: string;
  summaryFg: string;
  summaryNormalContrast: number;
  chevronFg: string;
  chevronContrast: number;
  outerBg: string;
  outlineColor: string;
  focusOutlineVsOuterContrast: number;
  focusOutlineVsSummaryContrast: number;
  summaryHoverBg: string;
  summaryHoverFg: string;
  summaryHoverContrast: number;
  bodyBg: string;
  bodyFg: string;
  bodyContrast: number;
}

export function getBuildIdentity(targetDir: string) {
  let gitHead = 'unknown';
  let gitDirty = 'unknown';
  try {
    gitHead = execFileSync('git', ['-C', targetDir, 'rev-parse', 'HEAD'], {
      encoding: 'utf8',
    }).trim();
    gitDirty = execFileSync('git', ['-C', targetDir, 'status', '--short'], {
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

export async function startControlledSseServer(options?: {
  compaction?: Record<string, unknown> | null;
  archiveResult?: Record<string, unknown>;
}): Promise<ControlledSseServer> {
  const openStreams = new Set<http.ServerResponse>();
  let activePostRes: http.ServerResponse | null = null;
  let streamReadyResolve: (() => void) | null = null;
  let streamReadyPromise = new Promise<void>((resolve) => {
    streamReadyResolve = resolve;
  });

  const trackOpenResponse = (res: http.ServerResponse, isPostStream = false) => {
    openStreams.add(res);
    res.on('close', () => {
      openStreams.delete(res);
      if (isPostStream && activePostRes === res) {
        activePostRes = null;
      }
    });
  };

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
      trackOpenResponse(res, false);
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
        if (res.writableEnded || res.destroyed) return;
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
        trackOpenResponse(res, true);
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
      for (const stream of [...openStreams]) {
        if (!stream.destroyed) {
          stream.end();
          stream.destroy();
        }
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
    getOpenStreamCount() {
      return openStreams.size;
    },
    async close() {
      for (const stream of [...openStreams]) {
        if (!stream.destroyed) {
          stream.end();
          stream.destroy();
        }
      }
      openStreams.clear();
      activePostRes = null;
      server.closeAllConnections?.();
      await new Promise<void>((resolve, reject) => {
        server.close((err) => (err ? reject(err) : resolve()));
      });
    },
  };
}

export interface PerfBrowserContextLike {
  newPage: () => Promise<Page>;
  newCDPSession: (page: Page) => Promise<CDPSession>;
  close: () => Promise<void>;
}

export interface PerfBrowserLike<TContext extends PerfBrowserContextLike = PerfBrowserContextLike> {
  newContext: (options?: BrowserContextOptions) => Promise<TContext>;
}

export async function withIsolatedPerfContext<T, TContext extends PerfBrowserContextLike>(
  browser: PerfBrowserLike<TContext>,
  contextOptions: BrowserContextOptions,
  options: { withCdp?: boolean },
  fn: (resources: { context: TContext; page: Page; cdp: CDPSession | null }) => Promise<T>,
): Promise<T> {
  const context = await browser.newContext(contextOptions);
  let cdp: CDPSession | null = null;
  try {
    const page = await context.newPage();
    if (options.withCdp) {
      cdp = await context.newCDPSession(page);
    }
    return await fn({ context, page, cdp });
  } finally {
    try {
      await cdp?.detach();
    } catch {
      // Ignore detach failures when the page/target has already closed.
    }
    await context.close();
  }
}

export function isValidTargetVisualRegion(
  region: TargetVisualRegion | null | undefined,
): region is TargetVisualRegion {
  return (
    region !== null &&
    region !== undefined &&
    Number.isFinite(region.x) &&
    Number.isFinite(region.y) &&
    Number.isFinite(region.width) &&
    Number.isFinite(region.height) &&
    Number.isFinite(region.viewportWidth) &&
    Number.isFinite(region.viewportHeight) &&
    region.width > 0 &&
    region.height > 0 &&
    region.viewportWidth > 0 &&
    region.viewportHeight > 0
  );
}

export function clipRegionToViewport(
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

export async function computeJpegPixelDiff(
  diffPage: Page,
  beforeB64: string,
  afterB64: string,
  targetRegion?: TargetVisualRegion | null,
): Promise<PixelDiffResult> {
  const validRegion = isValidTargetVisualRegion(targetRegion) ? targetRegion : null;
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
      if (
        region &&
        region.width > 0 &&
        region.height > 0 &&
        region.viewportWidth > 0 &&
        region.viewportHeight > 0
      ) {
        const scaleX = width / region.viewportWidth;
        const scaleY = height / region.viewportHeight;
        const x0 = Math.max(0, Math.floor(region.x * scaleX));
        const y0 = Math.max(0, Math.floor(region.y * scaleY));
        const x1 = Math.min(width, Math.ceil((region.x + region.width) * scaleX));
        const y1 = Math.min(height, Math.ceil((region.y + region.height) * scaleY));
        if (x1 > x0 && y1 > y0) {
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
      }

      return {
        full: { changedPixels, totalPixels },
        target,
      };
    },
    { b64A: beforeB64, b64B: afterB64, region: validRegion },
  );
}

export async function correlatePresentedFrame(
  events: TraceEvent[],
  startMarkName: string,
  settledMarkName: string,
  raf2MarkName: string | null,
  preScreenshotB64: string,
  diffPage: Page,
  targetRegion: TargetVisualRegion | null | undefined,
  diffRunner?: (
    beforeB64: string,
    afterB64: string,
    region: TargetVisualRegion | null | undefined,
  ) => Promise<PixelDiffResult>,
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
  if (
    typeof startEv?.ts !== 'number' ||
    !Number.isFinite(startEv.ts) ||
    typeof settledEv?.ts !== 'number' ||
    !Number.isFinite(settledEv.ts)
  ) {
    return {
      correlated: false,
      unverifiedReason: `Missing trace marks: start=${Boolean(startEv)} settled=${Boolean(settledEv)}`,
      rendererPid: typeof startEv?.pid === 'number' ? startEv.pid : null,
      layerTreeId: null,
      startTs: typeof startEv?.ts === 'number' && Number.isFinite(startEv.ts) ? startEv.ts : null,
      settledTs:
        typeof settledEv?.ts === 'number' && Number.isFinite(settledEv.ts) ? settledEv.ts : null,
      domSettledMs: null,
      raf2Ms: null,
      correlatedPresentationMs: null,
      correlatedScreenshotMs: null,
      commitSeqId: null,
      mainFrameId: null,
      presentedSeq: null,
      presentedSourceId: null,
      pipelineState: null,
      pipelineHasMissingContent: null,
      pipelineCheckerboardedRaster: null,
      pipelineCheckerboardedRecord: null,
      pixelDiff: null,
      targetPixelDiff: null,
      presentedScreenshotB64: null,
      layoutCount: 0,
      layoutDurMs: 0,
      layoutDirtyObjects: [],
      layoutTotalObjects: [],
      updateLayoutTreeCount: 0,
      updateLayoutTreeDurMs: 0,
      paintCount: 0,
      paintDurMs: 0,
      jsDurMs: 0,
      topJs: [],
    };
  }

  const rendererPid = typeof startEv.pid === 'number' ? startEv.pid : null;
  const startTs = startEv.ts;
  const settledTs = settledEv.ts;
  const domSettledMs = (settledTs - startTs) / 1000;
  const raf2Ms =
    typeof raf2Ev?.ts === 'number' && Number.isFinite(raf2Ev.ts)
      ? (raf2Ev.ts - startTs) / 1000
      : null;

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
    typeof commitArgs?.frameSeqId === 'number' && Number.isFinite(commitArgs.frameSeqId)
      ? commitArgs.frameSeqId
      : null;
  const layerTreeId =
    typeof commitArgs?.layerTreeId === 'number' && Number.isFinite(commitArgs.layerTreeId)
      ? commitArgs.layerTreeId
      : null;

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

  // Step 5: Pair PipelineReporter b/e spans by (pid, id2.local) in chronological order.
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
    presentedSeq !== null &&
    presentedSourceId !== null &&
    layerTreeId !== null &&
    presentationEv?.ts !== undefined
      ? closedSpans.filter((span) => {
          if (span.fr.frame_source !== presentedSourceId) return false;
          if (span.fr.layer_tree_host_id !== layerTreeId) return false;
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

  // Step 7: Visual pixel change check against pre-action screenshot (full frame + required target region).
  const hasValidTargetRegion = isValidTargetVisualRegion(targetRegion);
  let pixelDiff: { changedPixels: number; totalPixels: number } | null = null;
  let targetPixelDiff: { changedPixels: number; totalPixels: number } | null = null;
  if (presentedScreenshotB64) {
    const diffRes = diffRunner
      ? await diffRunner(preScreenshotB64, presentedScreenshotB64, targetRegion)
      : await computeJpegPixelDiff(diffPage, preScreenshotB64, presentedScreenshotB64, targetRegion);
    pixelDiff = diffRes.full;
    targetPixelDiff = diffRes.target;
  }

  let unverifiedReason: string | null = null;
  if (rendererPid === null) {
    unverifiedReason = `Missing renderer pid on ${startMarkName}`;
  } else if (!commitEv || commitSeqId === null || layerTreeId === null) {
    unverifiedReason = `No Commit event with frameSeqId and layerTreeId on pid=${rendererPid} after ${settledMarkName} (frameSeqId=${String(commitSeqId)} layerTreeId=${String(layerTreeId)})`;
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
  } else if (!hasValidTargetRegion) {
    unverifiedReason = `Missing or empty targetRegion for source_id=${presentedSourceId} sequence=${presentedSeq}; refusing full-frame-only visual proof`;
  } else if (
    !targetPixelDiff ||
    targetPixelDiff.totalPixels <= 0 ||
    targetPixelDiff.changedPixels <= 0
  ) {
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
      .map(
        (e) =>
          (e.args as { beginData?: { dirtyObjects?: number } } | undefined)?.beginData?.dirtyObjects,
      )
      .filter((v): v is number => typeof v === 'number'),
    layoutTotalObjects: windowLayouts
      .map(
        (e) =>
          (e.args as { beginData?: { totalObjects?: number } } | undefined)?.beginData?.totalObjects,
      )
      .filter((v): v is number => typeof v === 'number'),
    updateLayoutTreeCount: windowUpdateLayoutTrees.length,
    updateLayoutTreeDurMs: windowUpdateLayoutTrees.reduce(
      (sum, e) => sum + (e.dur ?? 0) / 1000,
      0,
    ),
    paintCount: windowPaints.length,
    paintDurMs: windowPaints.reduce((sum, e) => sum + (e.dur ?? 0) / 1000, 0),
    jsDurMs: windowJs.reduce((sum, e) => sum + (e.dur ?? 0) / 1000, 0),
    topJs,
  };
}

export function computeTimingStats(values: number[]): TimingStats {
  if (values.length === 0) {
    return {
      samples: [],
      median: null,
      rawMedian: null,
      mean: null,
      stdev: null,
      min: null,
      max: null,
    };
  }
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const rawMedian =
    sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
  const mean = values.reduce((a, b) => a + b, 0) / values.length;
  const variance = values.reduce((acc, v) => acc + (v - mean) ** 2, 0) / values.length;
  return {
    samples: values.map((v) => Number(v.toFixed(2))),
    median: Number(rawMedian.toFixed(2)),
    rawMedian,
    mean: Number(mean.toFixed(2)),
    stdev: Number(Math.sqrt(variance).toFixed(2)),
    min: Number(sorted[0].toFixed(2)),
    max: Number(sorted[sorted.length - 1].toFixed(2)),
  };
}

export function areToggleTimingsUnderLimit(
  ordinaryRawMs: number[],
  largeRawMs: number[],
  expectedWarmRuns: number,
  maxMs = TOGGLE_THRESHOLD_MAX_MS,
): boolean {
  return (
    ordinaryRawMs.length === expectedWarmRuns &&
    largeRawMs.length === expectedWarmRuns &&
    ordinaryRawMs.every((v) => Number.isFinite(v) && v < maxMs) &&
    largeRawMs.every((v) => Number.isFinite(v) && v < maxMs)
  );
}

export interface BaselineComparisonEvaluation {
  baselineComparison: {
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
  };
  rawBaselineInitialMedianMs: number | null;
  errors: string[];
}

export function evaluateBaselineComparison(params: {
  baselineSummaryPath: string;
  environment: {
    browserVersion: string;
    cpuModel: string;
    cpuCount: number;
    viewport: string;
    cpuThrottle: string;
  };
  manifest: Pick<
    PerfManifest,
    'rowManifestSha256' | 'totalRows' | 'runtimeNoteCount' | 'largeNoteBytes'
  >;
  expectedBaselineOrder: string[];
  initialStats: TimingStats;
  initialCorrelatedCount: number;
  ordinaryCorrelatedMs: number[];
  largeCorrelatedMs: number[];
  expectedWarmRuns: number;
  expectedBaselineGitHead?: string;
}): BaselineComparisonEvaluation {
  const {
    baselineSummaryPath,
    environment,
    manifest,
    expectedBaselineOrder,
    initialStats,
    initialCorrelatedCount,
    ordinaryCorrelatedMs,
    largeCorrelatedMs,
    expectedWarmRuns,
    expectedBaselineGitHead = EXPECTED_BASELINE_GIT_HEAD,
  } = params;

  const errors: string[] = [];
  let baselineValidated = false;
  let rawBaselineInitialMedianMs: number | null = null;
  let baselineTimestampUtc: string | null = null;
  let baselineGitHead: string | null = null;
  let baselineRowManifestSha256: string | null = null;
  let baselineSnapshotUnitOrder: string[] | null = null;

  if (!fs.existsSync(baselineSummaryPath)) {
    errors.push(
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
        initialRenderCorrelatedPresentationMs?: { median?: unknown; rawMedian?: unknown };
      };
      const rawMedianField = parsedBaseline.initialRenderCorrelatedPresentationMs?.rawMedian;
      const baselineErrors: string[] = [];

      if (parsedBaseline.mode !== 'baseline') {
        baselineErrors.push(`baseline mode=${String(parsedBaseline.mode)} !== baseline`);
      }
      if (
        parsedBaseline.gateStatus !== 'VERIFIED_BASELINE' ||
        typeof rawMedianField !== 'number' ||
        !Number.isFinite(rawMedianField) ||
        rawMedianField <= 0
      ) {
        baselineErrors.push(
          `baseline gateStatus=${String(parsedBaseline.gateStatus)} or missing/invalid rawMedian=${String(rawMedianField)} (recapture baseline summary with rawMedian; rounded median fallback is disallowed)`,
        );
      }
      if (parsedBaseline.buildIdentity?.gitHead !== expectedBaselineGitHead) {
        baselineErrors.push(
          `baseline gitHead=${String(parsedBaseline.buildIdentity?.gitHead)} !== ${expectedBaselineGitHead}`,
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
        errors.push(
          `baseline summary at ${baselineSummaryPath} failed compatibility checks: ${baselineErrors.join('; ')}`,
        );
      } else {
        baselineValidated = true;
        rawBaselineInitialMedianMs = rawMedianField as number;
      }
    } catch (err) {
      errors.push(
        `failed to parse baseline summary at ${baselineSummaryPath}: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  const rawCandidateInitialMedianMs = initialStats.rawMedian;
  const rawReady =
    baselineValidated &&
    rawBaselineInitialMedianMs !== null &&
    rawCandidateInitialMedianMs !== null &&
    initialCorrelatedCount === expectedWarmRuns;

  const initialThresholdMaxMs =
    baselineValidated && rawBaselineInitialMedianMs !== null
      ? Number((rawBaselineInitialMedianMs * INITIAL_REGRESSION_MAX_RATIO).toFixed(2))
      : null;
  const initialDeltaMs = rawReady
    ? Number((rawCandidateInitialMedianMs! - rawBaselineInitialMedianMs!).toFixed(2))
    : null;
  const initialDeltaPct = rawReady
    ? Number(
        (
          ((rawCandidateInitialMedianMs! - rawBaselineInitialMedianMs!) /
            rawBaselineInitialMedianMs!) *
          100
        ).toFixed(2),
      )
    : null;
  const initialThresholdPassed =
    rawReady &&
    rawCandidateInitialMedianMs! <= rawBaselineInitialMedianMs! * INITIAL_REGRESSION_MAX_RATIO;
  const toggleThresholdPassed = areToggleTimingsUnderLimit(
    ordinaryCorrelatedMs,
    largeCorrelatedMs,
    expectedWarmRuns,
    TOGGLE_THRESHOLD_MAX_MS,
  );

  return {
    baselineComparison: {
      baselineSummaryPath,
      baselineValidated,
      baselineTimestampUtc,
      baselineGitHead,
      baselineRowManifestSha256,
      baselineSnapshotUnitOrder,
      baselineInitialMedianMs:
        rawBaselineInitialMedianMs !== null
          ? Number(rawBaselineInitialMedianMs.toFixed(2))
          : null,
      candidateInitialMedianMs: initialStats.median,
      initialDeltaMs,
      initialDeltaPct,
      initialThresholdMaxPct: 10,
      initialThresholdMaxMs,
      initialThresholdPassed,
      toggleThresholdMaxMs: TOGGLE_THRESHOLD_MAX_MS,
      toggleThresholdPassed,
    },
    rawBaselineInitialMedianMs,
    errors,
  };
}

export function computeRawContrastRatioFromRgba(
  a: [number, number, number, number],
  b: [number, number, number, number],
): number {
  const relLum = ([r, g, bChannel]: [number, number, number, number]) => {
    const toLin = (c: number) => {
      const s = c / 255;
      return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
    };
    return 0.2126 * toLin(r) + 0.7152 * toLin(g) + 0.0722 * toLin(bChannel);
  };
  const la = relLum(a);
  const lb = relLum(b);
  const lighter = Math.max(la, lb);
  const darker = Math.min(la, lb);
  return (lighter + 0.05) / (darker + 0.05);
}

export function getRawContrastFailures(metrics: RawContrastMetrics): string[] {
  const failures: string[] = [];
  if (!(metrics.summaryNormalContrast >= 4.5)) {
    failures.push(`summaryNormalContrast=${metrics.summaryNormalContrast} < 4.5`);
  }
  if (!(metrics.summaryHoverContrast >= 4.5)) {
    failures.push(`summaryHoverContrast=${metrics.summaryHoverContrast} < 4.5`);
  }
  if (!(metrics.bodyContrast >= 4.5)) {
    failures.push(`bodyContrast=${metrics.bodyContrast} < 4.5`);
  }
  if (!(metrics.chevronContrast >= 3.0)) {
    failures.push(`chevronContrast=${metrics.chevronContrast} < 3.0`);
  }
  if (!(metrics.focusOutlineVsOuterContrast >= 3.0)) {
    failures.push(`focusOutlineVsOuterContrast=${metrics.focusOutlineVsOuterContrast} < 3.0`);
  }
  if (!(metrics.focusOutlineVsSummaryContrast >= 3.0)) {
    failures.push(
      `focusOutlineVsSummaryContrast=${metrics.focusOutlineVsSummaryContrast} < 3.0`,
    );
  }
  return failures;
}

export function formatContrastReportMetrics(metrics: RawContrastMetrics): RawContrastMetrics {
  return {
    ...metrics,
    summaryNormalContrast: Number(metrics.summaryNormalContrast.toFixed(2)),
    summaryHoverContrast: Number(metrics.summaryHoverContrast.toFixed(2)),
    bodyContrast: Number(metrics.bodyContrast.toFixed(2)),
    chevronContrast: Number(metrics.chevronContrast.toFixed(2)),
    focusOutlineVsOuterContrast: Number(metrics.focusOutlineVsOuterContrast.toFixed(2)),
    focusOutlineVsSummaryContrast: Number(metrics.focusOutlineVsSummaryContrast.toFixed(2)),
  };
}
