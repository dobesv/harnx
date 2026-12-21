import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export type PerfMode = 'baseline' | 'candidate';

/**
 * Legacy and historical artifact directory names that must never be reused or
 * overwritten even if temporarily empty or not yet created.
 */
export const RESERVED_PRESERVED_DIR_NAMES = new Set([
  'baseline',
  'candidate',
  'atlas-candidate',
  'candidate-failed-20261219',
  'baseline-prod-order',
  'candidate-prod-order',
]);

const FORBIDDEN_PLAYWRIGHT_DIR_NAMES = new Set(['test-results', 'playwright-report']);
const DIR_CLAIM_FILENAME = '.harnx-perf-claim.json';
const CONTRAST_CLAIM_FILENAME = '.harnx-perf-contrast-claim.json';

export interface ArtifactDirOptions {
  mode: PerfMode;
  explicitDir?: string | undefined;
  cwd?: string | undefined;
  artifactsRoot?: string | undefined;
  runStamp?: string | undefined;
  /**
   * Caller-supplied run label (e.g. `PERF_RUN_ID`). Informational only; never
   * used as an invocation marker key so reused labels cannot mix runs.
   */
  runId?: string | undefined;
  /**
   * Internal per-invocation identity shared across workers of a single
   * Playwright invocation (`HARNX_PERF_INVOCATION_ID`).
   */
  invocationId?: string | undefined;
  markerDir?: string | undefined;
  /** Additional Playwright output/report directories that must remain off-limits. */
  playwrightOutputDirs?: string[] | undefined;
  /**
   * Optional hook invoked immediately after creating an auto-generated capture
   * directory and before writing its exclusive `.harnx-perf-claim.json` lock.
   */
  onBeforeDefaultDirClaim?: ((candidateDir: string) => void) | undefined;
}

export function formatPerfRunStamp(date = new Date()): string {
  return date.toISOString().replace(/[-:.]/g, '');
}

function getArtifactsRoot(cwd: string, artifactsRoot?: string): string {
  return path.resolve(artifactsRoot ?? path.join(cwd, '.perf-artifacts', 'perf-runtime-notes'));
}

export function getInvocationMarkerPath(invocationId: string, markerDir?: string): string {
  const safeId = invocationId.replace(/[^a-zA-Z0-9._-]/g, '_');
  return path.resolve(markerDir ?? os.tmpdir(), `harnx-perf-invocation-${safeId}.json`);
}

function pathExistsNoFollow(targetPath: string): boolean {
  try {
    fs.lstatSync(targetPath);
    return true;
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') {
      return false;
    }
    throw err;
  }
}

function resolveWithNearestRealpath(targetPath: string): string {
  const abs = path.resolve(targetPath);
  const trailing: string[] = [];
  let cur = abs;
  while (true) {
    try {
      fs.lstatSync(cur);
      const real = fs.realpathSync(cur);
      return trailing.length > 0 ? path.join(real, ...trailing.reverse()) : real;
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === 'ENOENT') {
        const parent = path.dirname(cur);
        if (parent === cur) {
          return abs;
        }
        trailing.push(path.basename(cur));
        cur = parent;
        continue;
      }
      return abs;
    }
  }
}

function isSameOrDescendant(candidate: string, root: string): boolean {
  const rel = path.relative(root, candidate);
  return (
    rel === '' ||
    (rel !== '..' && !rel.startsWith(`..${path.sep}`) && !path.isAbsolute(rel))
  );
}

function assertOutsidePlaywrightOutputDirs(
  targetPath: string,
  cwd: string,
  playwrightOutputDirs?: string[],
): void {
  const resolvedTarget = resolveWithNearestRealpath(targetPath);
  const segments = resolvedTarget.split(path.sep).filter(Boolean);
  for (const segment of segments) {
    if (FORBIDDEN_PLAYWRIGHT_DIR_NAMES.has(segment)) {
      throw new Error(
        `Refusing to write perf artifacts inside Playwright output directory segment '${segment}' (${targetPath}); normal Playwright runs clear test-results and playwright-report`,
      );
    }
  }

  const forbiddenRoots = [
    path.resolve(cwd, 'test-results'),
    path.resolve(cwd, 'playwright-report'),
    path.resolve(cwd, 'web', 'test-results'),
    path.resolve(cwd, 'web', 'playwright-report'),
    ...(playwrightOutputDirs ?? [])
      .map((dir) => dir.trim())
      .filter((dir) => dir.length > 0)
      .map((dir) => path.resolve(cwd, dir)),
  ];

  for (const root of forbiddenRoots) {
    const resolvedRoot = resolveWithNearestRealpath(root);
    if (isSameOrDescendant(resolvedTarget, resolvedRoot)) {
      throw new Error(
        `Refusing to write perf artifacts inside Playwright output directory ${root} (${targetPath}); normal Playwright runs clear output directories`,
      );
    }
  }
}

function assertNotReservedPath(
  targetPath: string,
  artifactsRoot: string,
  cwd: string,
): void {
  const resolvedTarget = resolveWithNearestRealpath(targetPath);
  const candidates = resolvedTarget === targetPath ? [targetPath] : [targetPath, resolvedTarget];
  const resolvedArtifactsRoot = resolveWithNearestRealpath(artifactsRoot);
  const resolvedCwd = resolveWithNearestRealpath(cwd);
  const bases = Array.from(new Set([artifactsRoot, cwd, resolvedArtifactsRoot, resolvedCwd]));

  for (const candidate of candidates) {
    const baseName = path.basename(candidate);
    if (RESERVED_PRESERVED_DIR_NAMES.has(baseName)) {
      throw new Error(
        `Refusing to overwrite, create, or reuse preserved historical artifact directory ${targetPath}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
      );
    }

    for (const base of bases) {
      if (!isSameOrDescendant(candidate, base)) continue;
      const rel = path.relative(base, candidate);
      if (rel === '') continue;
      for (const segment of rel.split(path.sep).filter(Boolean)) {
        if (RESERVED_PRESERVED_DIR_NAMES.has(segment)) {
          throw new Error(
            `Refusing to write inside preserved historical artifact directory '${segment}' (${targetPath}); pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
          );
        }
      }
    }
  }
}

function assertNotSymlinkOrNonDirectory(targetPath: string): fs.Stats | null {
  let lstat: fs.Stats;
  try {
    lstat = fs.lstatSync(targetPath);
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') {
      return null;
    }
    throw err;
  }
  if (lstat.isSymbolicLink()) {
    throw new Error(
      `Refusing to write perf artifacts into symlink path ${targetPath}; provide a fresh non-symlink directory`,
    );
  }
  if (!lstat.isDirectory()) {
    throw new Error(
      `Refusing to overwrite existing non-directory artifact path ${targetPath}; provide a fresh PERF_ARTIFACT_DIR`,
    );
  }
  return lstat;
}

function readRecordedBenchmarkDir(
  invocationId: string | undefined,
  artifactsRoot: string,
  cwd: string,
  markerDir?: string,
  playwrightOutputDirs?: string[],
): string | null {
  const trimmedId = invocationId?.trim();
  if (!trimmedId) return null;

  const markerPath = getInvocationMarkerPath(trimmedId, markerDir);
  let lstat: fs.Stats;
  try {
    lstat = fs.lstatSync(markerPath);
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') {
      return null;
    }
    throw err;
  }

  if (lstat.isSymbolicLink() || !lstat.isFile()) {
    throw new Error(
      `Malformed perf invocation marker at ${markerPath}: expected regular file`,
    );
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(fs.readFileSync(markerPath, 'utf8'));
  } catch (err) {
    throw new Error(
      `Malformed perf invocation marker at ${markerPath}: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new Error(`Malformed perf invocation marker at ${markerPath}: expected JSON object`);
  }

  const record = parsed as {
    invocationId?: unknown;
    benchmarkArtifactDir?: unknown;
  };
  if (record.invocationId !== trimmedId) {
    throw new Error(
      `Malformed perf invocation marker at ${markerPath}: invocationId mismatch (expected ${trimmedId}, got ${String(record.invocationId ?? null)})`,
    );
  }
  if (
    typeof record.benchmarkArtifactDir !== 'string' ||
    record.benchmarkArtifactDir.trim().length === 0 ||
    !path.isAbsolute(record.benchmarkArtifactDir)
  ) {
    throw new Error(
      `Malformed perf invocation marker at ${markerPath}: missing valid absolute benchmarkArtifactDir`,
    );
  }

  const recordedDir = path.resolve(record.benchmarkArtifactDir);
  assertOutsidePlaywrightOutputDirs(recordedDir, cwd, playwrightOutputDirs);
  assertNotReservedPath(recordedDir, artifactsRoot, cwd);
  const existingStat = assertNotSymlinkOrNonDirectory(recordedDir);
  if (existingStat === null) {
    throw new Error(
      `Malformed perf invocation marker at ${markerPath}: recorded benchmarkArtifactDir does not exist (${recordedDir})`,
    );
  }
  return recordedDir;
}

function assertNoExistingMarker(invocationId: string | undefined, markerDir?: string): void {
  const trimmedId = invocationId?.trim();
  if (!trimmedId) return;
  const markerPath = getInvocationMarkerPath(trimmedId, markerDir);
  if (pathExistsNoFollow(markerPath)) {
    throw new Error(
      `Refusing to overwrite existing perf invocation marker at ${markerPath} for invocationId=${trimmedId}`,
    );
  }
}

function writeExclusiveClaimFile(
  claimPath: string,
  payload: Record<string, unknown>,
  onExistsError: () => Error,
): void {
  try {
    fs.writeFileSync(claimPath, JSON.stringify(payload, null, 2), { flag: 'wx' });
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'EEXIST') {
      throw onExistsError();
    }
    throw err;
  }
}

function writeRecordedBenchmarkDir(
  invocationId: string | undefined,
  artifactDir: string,
  runId?: string,
  markerDir?: string,
): void {
  const trimmedId = invocationId?.trim();
  if (!trimmedId) return;
  const markerPath = getInvocationMarkerPath(trimmedId, markerDir);
  fs.mkdirSync(path.dirname(markerPath), { recursive: true });
  const payload = {
    invocationId: trimmedId,
    benchmarkArtifactDir: artifactDir,
    ...(runId?.trim() ? { callerRunLabel: runId.trim() } : {}),
  };
  try {
    fs.writeFileSync(markerPath, JSON.stringify(payload, null, 2), { flag: 'wx' });
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'EEXIST') {
      throw new Error(
        `Refusing to overwrite existing perf invocation marker at ${markerPath} for invocationId=${trimmedId}`,
      );
    }
    throw err;
  }
}

function claimFreshDefaultDir(
  mode: PerfMode,
  artifactsRoot: string,
  cwd: string,
  runStamp: string | undefined,
  playwrightOutputDirs: string[] | undefined,
  claimPayload: Record<string, unknown>,
  onBeforeDefaultDirClaim?: (candidateDir: string) => void,
): { artifactDir: string; claimPath: string } {
  assertOutsidePlaywrightOutputDirs(artifactsRoot, cwd, playwrightOutputDirs);
  assertNotReservedPath(artifactsRoot, artifactsRoot, cwd);
  assertNotSymlinkOrNonDirectory(artifactsRoot);
  fs.mkdirSync(artifactsRoot, { recursive: true });

  const rawStamp = runStamp && runStamp.trim() ? runStamp.trim() : formatPerfRunStamp();
  const safeStamp = rawStamp.replace(/[^a-zA-Z0-9._-]/g, '_');
  const baseName = `${mode}-prod-order-${safeStamp}`;

  let suffix = 0;
  while (true) {
    const candidate =
      suffix === 0
        ? path.join(artifactsRoot, baseName)
        : path.join(artifactsRoot, `${baseName}-${suffix}`);
    assertOutsidePlaywrightOutputDirs(candidate, cwd, playwrightOutputDirs);
    assertNotReservedPath(candidate, artifactsRoot, cwd);

    try {
      fs.mkdirSync(candidate);
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === 'EEXIST') {
        suffix += 1;
        continue;
      }
      throw err;
    }

    const claimPath = path.join(candidate, DIR_CLAIM_FILENAME);
    try {
      onBeforeDefaultDirClaim?.(candidate);
      fs.writeFileSync(claimPath, JSON.stringify(claimPayload, null, 2), { flag: 'wx' });
      return { artifactDir: candidate, claimPath };
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === 'EEXIST') {
        // Explicit claimant won the exclusive claim after our mkdir; leave winner untouched and retry next suffix.
        suffix += 1;
        continue;
      }
      try {
        fs.rmdirSync(candidate);
      } catch {
        // Best-effort rollback of freshly created directory if claim failed for another reason.
      }
      throw err;
    }
  }
}

function claimExplicitDir(
  artifactDir: string,
  claimPayload: Record<string, unknown>,
  alreadyClaimedMessage: string,
  nonEmptyMessage: string,
): { createdDir: boolean; claimPath: string } {
  assertNotSymlinkOrNonDirectory(artifactDir);
  fs.mkdirSync(path.dirname(artifactDir), { recursive: true });

  let createdDir = false;
  try {
    fs.mkdirSync(artifactDir);
    createdDir = true;
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code !== 'EEXIST') {
      throw err;
    }
    assertNotSymlinkOrNonDirectory(artifactDir);
    const entries = fs.readdirSync(artifactDir);
    if (entries.length > 0) {
      throw new Error(nonEmptyMessage);
    }
  }

  const claimPath = path.join(artifactDir, DIR_CLAIM_FILENAME);
  try {
    writeExclusiveClaimFile(claimPath, claimPayload, () => new Error(alreadyClaimedMessage));
    return { createdDir, claimPath };
  } catch (err) {
    if (createdDir) {
      try {
        fs.rmdirSync(artifactDir);
      } catch {
        // Best-effort rollback of freshly created directory if claim failed.
      }
    }
    throw err;
  }
}

/**
 * Resolves and creates a fresh artifact directory for the R5 benchmark run.
 * Never deletes, reuses, or overwrites any pre-existing capture directory,
 * reserved historical directory name, or Playwright output directory.
 */
export function prepareBenchmarkArtifactDir(options: ArtifactDirOptions): string {
  const cwd = path.resolve(options.cwd ?? process.cwd());
  const artifactsRoot = getArtifactsRoot(cwd, options.artifactsRoot);
  const explicit = options.explicitDir?.trim();
  const trimmedId = options.invocationId?.trim() || null;
  const claimPayload = {
    kind: 'benchmark',
    mode: options.mode,
    invocationId: trimmedId,
  };

  assertNoExistingMarker(options.invocationId, options.markerDir);

  let artifactDir: string;
  let claimPath: string;
  let createdDir: boolean;

  if (explicit) {
    artifactDir = path.resolve(cwd, explicit);
    assertOutsidePlaywrightOutputDirs(artifactDir, cwd, options.playwrightOutputDirs);
    assertNotReservedPath(artifactDir, artifactsRoot, cwd);
    const claimed = claimExplicitDir(
      artifactDir,
      claimPayload,
      `Refusing to overwrite or reuse already-claimed artifact directory ${artifactDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
      `Refusing to overwrite or delete non-empty existing artifact directory ${artifactDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
    );
    claimPath = claimed.claimPath;
    createdDir = claimed.createdDir;
  } else {
    const claimed = claimFreshDefaultDir(
      options.mode,
      artifactsRoot,
      cwd,
      options.runStamp,
      options.playwrightOutputDirs,
      claimPayload,
      options.onBeforeDefaultDirClaim,
    );
    artifactDir = claimed.artifactDir;
    claimPath = claimed.claimPath;
    createdDir = true;
  }

  try {
    writeRecordedBenchmarkDir(options.invocationId, artifactDir, options.runId, options.markerDir);
  } catch (err) {
    try {
      fs.unlinkSync(claimPath);
    } catch {
      // Best-effort rollback of claim file when marker registration fails.
    }
    if (createdDir) {
      try {
        fs.rmdirSync(artifactDir);
      } catch {
        // Best-effort rollback of freshly created directory.
      }
    }
    throw err;
  }

  return artifactDir;
}

/**
 * Resolves and prepares the artifact directory for the R5 contrast verification
 * test. Reuses the directory created by the benchmark test ONLY within the same
 * internal `invocationId` when safe, and refuses to overwrite an existing
 * `contrast-report.json`, reserved historical name, Playwright output dir, or
 * any pre-existing non-empty directory from another invocation.
 */
export function prepareContrastArtifactDir(options: ArtifactDirOptions): string {
  const cwd = path.resolve(options.cwd ?? process.cwd());
  const artifactsRoot = getArtifactsRoot(cwd, options.artifactsRoot);
  const explicit = options.explicitDir?.trim();
  const trimmedId = options.invocationId?.trim() || null;
  const recordedDir = readRecordedBenchmarkDir(
    options.invocationId,
    artifactsRoot,
    cwd,
    options.markerDir,
    options.playwrightOutputDirs,
  );

  if (explicit) {
    const artifactDir = path.resolve(cwd, explicit);
    assertOutsidePlaywrightOutputDirs(artifactDir, cwd, options.playwrightOutputDirs);
    assertNotReservedPath(artifactDir, artifactsRoot, cwd);
    assertNotSymlinkOrNonDirectory(artifactDir);

    const contrastReportPath = path.join(artifactDir, 'contrast-report.json');
    if (pathExistsNoFollow(contrastReportPath)) {
      throw new Error(
        `Refusing to overwrite existing contrast-report.json in ${artifactDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
      );
    }

    const createdInSameRun = recordedDir !== null && path.resolve(recordedDir) === artifactDir;
    if (createdInSameRun) {
      const contrastClaimPath = path.join(artifactDir, CONTRAST_CLAIM_FILENAME);
      writeExclusiveClaimFile(
        contrastClaimPath,
        { kind: 'contrast-companion', mode: options.mode, invocationId: trimmedId },
        () =>
          new Error(
            `Refusing to overwrite or reuse already-claimed contrast directory ${artifactDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
          ),
      );
      return artifactDir;
    }

    claimExplicitDir(
      artifactDir,
      { kind: 'contrast-standalone', mode: options.mode, invocationId: trimmedId },
      `Refusing to write contrast report into already-claimed artifact directory ${artifactDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
      `Refusing to write contrast report into pre-existing non-empty artifact directory ${artifactDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
    );
    return artifactDir;
  }

  if (recordedDir !== null) {
    assertOutsidePlaywrightOutputDirs(recordedDir, cwd, options.playwrightOutputDirs);
    assertNotReservedPath(recordedDir, artifactsRoot, cwd);
    assertNotSymlinkOrNonDirectory(recordedDir);

    const contrastReportPath = path.join(recordedDir, 'contrast-report.json');
    if (pathExistsNoFollow(contrastReportPath)) {
      throw new Error(
        `Refusing to overwrite existing contrast-report.json in ${recordedDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
      );
    }

    const contrastClaimPath = path.join(recordedDir, CONTRAST_CLAIM_FILENAME);
    writeExclusiveClaimFile(
      contrastClaimPath,
      { kind: 'contrast-companion', mode: options.mode, invocationId: trimmedId },
      () =>
        new Error(
          `Refusing to overwrite or reuse already-claimed contrast directory ${recordedDir}; pass a fresh PERF_ARTIFACT_DIR or omit it to create a fresh timestamped directory`,
        ),
    );
    return recordedDir;
  }

  const claimed = claimFreshDefaultDir(
    options.mode,
    artifactsRoot,
    cwd,
    options.runStamp,
    options.playwrightOutputDirs,
    { kind: 'contrast-standalone', mode: options.mode, invocationId: trimmedId },
    options.onBeforeDefaultDirClaim,
  );
  return claimed.artifactDir;
}
