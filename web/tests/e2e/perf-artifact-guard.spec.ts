import { test, expect } from '@playwright/test';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {
  getInvocationMarkerPath,
  prepareBenchmarkArtifactDir,
  prepareContrastArtifactDir,
  RESERVED_PRESERVED_DIR_NAMES,
} from './perfArtifactDir';
import perfGlobalSetup from './perfGlobalSetup';

test.describe('R5 perf artifact directory preservation guard', () => {
  test('auto-generates unique fresh directories without deleting collisions or touching preserved dirs', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const stamp = '20261219T181500000Z';

      // Stand-in pre-existing capture matching the default timestamp name.
      const preExisting = path.join(artifactsRoot, `candidate-prod-order-${stamp}`);
      fs.mkdirSync(preExisting, { recursive: true });
      const sentinelTrace = path.join(preExisting, 'run-2-large-trace.json');
      const originalBytes = Buffer.from('{"preserved":true,"largeToggleMs":109.24}');
      fs.writeFileSync(sentinelTrace, originalBytes);

      const freshDir1 = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: stamp,
        invocationId: 'inv-1',
        markerDir,
      });

      expect(freshDir1).toBe(path.join(artifactsRoot, `candidate-prod-order-${stamp}-1`));
      expect(fs.existsSync(freshDir1)).toBe(true);
      expect(Buffer.compare(fs.readFileSync(sentinelTrace), originalBytes)).toBe(0);

      const freshDir2 = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: stamp,
        invocationId: 'inv-2',
        markerDir,
      });

      expect(freshDir2).toBe(path.join(artifactsRoot, `candidate-prod-order-${stamp}-2`));
      expect(Buffer.compare(fs.readFileSync(sentinelTrace), originalBytes)).toBe(0);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('refuses to overwrite or delete any pre-existing non-empty directory or reserved legacy dir', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');

      for (const dirName of [
        'candidate-prod-order',
        'baseline-prod-order',
        'atlas-r2-candidate',
        'crossover-b1',
      ]) {
        const standIn = path.join(artifactsRoot, dirName);
        fs.mkdirSync(standIn, { recursive: true });
        const summaryPath = path.join(standIn, 'summary.json');
        const tracePath = path.join(standIn, 'run-2-large-trace.json');
        const summaryBytes = Buffer.from(`{"dir":"${dirName}","gateStatus":"VERIFIED_FAIL"}`);
        const traceBytes = Buffer.from('{"traceEvents":[1,2,3]}');
        fs.writeFileSync(summaryPath, summaryBytes);
        fs.writeFileSync(tracePath, traceBytes);

        expect(() =>
          prepareBenchmarkArtifactDir({
            mode: 'candidate',
            explicitDir: standIn,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `bench-${dirName}`,
            markerDir,
          }),
        ).toThrow(/Refusing to (overwrite|reuse)/);

        expect(() =>
          prepareContrastArtifactDir({
            mode: 'candidate',
            explicitDir: standIn,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `contrast-${dirName}`,
            markerDir,
          }),
        ).toThrow(/Refusing to (overwrite|write)/);

        expect(Buffer.compare(fs.readFileSync(summaryPath), summaryBytes)).toBe(0);
        expect(Buffer.compare(fs.readFileSync(tracePath), traceBytes)).toBe(0);
      }

      // Even an empty directory with a reserved historical name must not be reused.
      for (const reservedName of RESERVED_PRESERVED_DIR_NAMES) {
        const emptyReserved = path.join(artifactsRoot, reservedName);
        fs.mkdirSync(emptyReserved, { recursive: true });
        expect(() =>
          prepareBenchmarkArtifactDir({
            mode: 'baseline',
            explicitDir: emptyReserved,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `reserved-empty-${reservedName}`,
            markerDir,
          }),
        ).toThrow(/preserved historical artifact directory/);
      }
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('refuses non-existing reserved historical basenames and nested descendants without creating them', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');

      for (const reservedName of RESERVED_PRESERVED_DIR_NAMES) {
        const missingReserved = path.join(tmpRoot, 'custom-parent', reservedName);
        expect(fs.existsSync(missingReserved)).toBe(false);

        expect(() =>
          prepareBenchmarkArtifactDir({
            mode: 'candidate',
            explicitDir: missingReserved,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `missing-bench-${reservedName}`,
            markerDir,
          }),
        ).toThrow(/preserved historical artifact directory/);
        expect(fs.existsSync(missingReserved)).toBe(false);

        expect(() =>
          prepareContrastArtifactDir({
            mode: 'candidate',
            explicitDir: missingReserved,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `missing-contrast-${reservedName}`,
            markerDir,
          }),
        ).toThrow(/preserved historical artifact directory/);
        expect(fs.existsSync(missingReserved)).toBe(false);

        const nestedReserved = path.join(artifactsRoot, reservedName, 'nested-run');
        expect(() =>
          prepareBenchmarkArtifactDir({
            mode: 'candidate',
            explicitDir: nestedReserved,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `nested-bench-${reservedName}`,
            markerDir,
          }),
        ).toThrow(/preserved historical artifact directory/);
        expect(fs.existsSync(nestedReserved)).toBe(false);
      }
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('refuses paths inside Playwright outputDir, test-results, and playwright-report', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const testResultsDir = path.join(tmpRoot, 'test-results');
      const reportDir = path.join(tmpRoot, 'playwright-report');
      const customOutputDir = path.join(tmpRoot, 'pw-custom-artifacts');
      fs.mkdirSync(testResultsDir, { recursive: true });
      fs.mkdirSync(reportDir, { recursive: true });
      fs.mkdirSync(customOutputDir, { recursive: true });

      const existingTestResultFile = path.join(testResultsDir, 'existing.txt');
      const existingBytes = Buffer.from('pw-output-sentinel');
      fs.writeFileSync(existingTestResultFile, existingBytes);

      const badTargets = [
        testResultsDir,
        path.join(testResultsDir, 'perf-sub'),
        path.join(reportDir, 'perf-sub'),
        path.join(tmpRoot, 'web', 'test-results', 'nested'),
        customOutputDir,
        path.join(customOutputDir, 'nested-run'),
      ];

      for (const [idx, badTarget] of badTargets.entries()) {
        expect(() =>
          prepareBenchmarkArtifactDir({
            mode: 'candidate',
            explicitDir: badTarget,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `pw-bench-${idx}`,
            markerDir,
            playwrightOutputDirs: [customOutputDir],
          }),
        ).toThrow(/Playwright output directory/);

        expect(() =>
          prepareContrastArtifactDir({
            mode: 'candidate',
            explicitDir: badTarget,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: `pw-contrast-${idx}`,
            markerDir,
            playwrightOutputDirs: [customOutputDir],
          }),
        ).toThrow(/Playwright output directory/);
      }

      // Also refuse auto-generated dirs if artifactsRoot itself points inside outputDir.
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot: path.join(customOutputDir, 'perf-runtime-notes'),
          runStamp: '20261219T182000Z',
          invocationId: 'pw-root-auto',
          markerDir,
          playwrightOutputDirs: [customOutputDir],
        }),
      ).toThrow(/Playwright output directory/);

      expect(Buffer.compare(fs.readFileSync(existingTestResultFile), existingBytes)).toBe(0);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('shares fresh directory within same invocationId and refuses report overwrite for same original invocationId', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const invocationId = 'inv-same-20261219T182000Z';

      const benchDir = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: '20261219T182000Z',
        runId: 'caller-label-1',
        invocationId,
        markerDir,
      });
      const summaryPath = path.join(benchDir, 'summary.json');
      const summaryBytes = Buffer.from('{"gateStatus":"VERIFIED_PASS"}');
      fs.writeFileSync(summaryPath, summaryBytes);

      // Re-running benchmark with the exact same invocationId refuses to overwrite marker/summary.
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot,
          runStamp: '20261219T182000Z',
          runId: 'caller-label-1',
          invocationId,
          markerDir,
        }),
      ).toThrow(/existing perf invocation marker/);
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: benchDir,
          cwd: tmpRoot,
          artifactsRoot,
          runId: 'caller-label-1',
          invocationId,
          markerDir,
        }),
      ).toThrow(/existing perf invocation marker/);
      expect(Buffer.compare(fs.readFileSync(summaryPath), summaryBytes)).toBe(0);

      // Companion contrast test in the same Playwright invocation resolves the exact same directory.
      const contrastDir = prepareContrastArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: '20261219T182000Z',
        runId: 'caller-label-1',
        invocationId,
        markerDir,
      });
      expect(contrastDir).toBe(benchDir);

      const contrastPath = path.join(contrastDir, 'contrast-report.json');
      const contrastBytes = Buffer.from('{"schemes":{"light":{"ok":true}}}');
      fs.writeFileSync(contrastPath, contrastBytes);

      // Same original invocationId attempting a second contrast write (implicit or explicit) fails closed.
      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot,
          runStamp: '20261219T182000Z',
          runId: 'caller-label-1',
          invocationId,
          markerDir,
        }),
      ).toThrow(/existing contrast-report\.json/);

      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          explicitDir: benchDir,
          cwd: tmpRoot,
          artifactsRoot,
          runId: 'caller-label-1',
          invocationId,
          markerDir,
        }),
      ).toThrow(/existing contrast-report\.json/);

      // Later invocation attempting explicit dir overwrite also fails closed.
      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          explicitDir: benchDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'later-invocation-id',
          markerDir,
        }),
      ).toThrow(/existing contrast-report\.json/);

      expect(Buffer.compare(fs.readFileSync(summaryPath), summaryBytes)).toBe(0);
      expect(Buffer.compare(fs.readFileSync(contrastPath), contrastBytes)).toBe(0);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('does not let a reused caller PERF_RUN_ID label mix a new invocation with an old benchmark', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    const prevRunId = process.env.PERF_RUN_ID;
    const prevInvId = process.env.HARNX_PERF_INVOCATION_ID;
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const reusedCallerLabel = 'ci-reusable-label';
      const stamp = '20261219T183000Z';

      // Invocation 1: benchmark runs with caller label and internal invocation 1.
      const benchDir = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: stamp,
        runId: reusedCallerLabel,
        invocationId: 'internal-inv-1',
        markerDir,
      });
      const summaryPath = path.join(benchDir, 'summary.json');
      const summaryBytes = Buffer.from('{"run":1,"gateStatus":"VERIFIED_PASS"}');
      fs.writeFileSync(summaryPath, summaryBytes);

      // Invocation 2: standalone contrast reuses the SAME caller PERF_RUN_ID label,
      // but has a distinct invocationId (or none). It must NOT reuse benchDir.
      const standaloneContrastDir = prepareContrastArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: stamp,
        runId: reusedCallerLabel,
        invocationId: 'internal-inv-2',
        markerDir,
      });
      expect(standaloneContrastDir).not.toBe(benchDir);
      expect(standaloneContrastDir).toBe(path.join(artifactsRoot, `candidate-prod-order-${stamp}-1`));
      expect(fs.existsSync(path.join(benchDir, 'contrast-report.json'))).toBe(false);
      expect(Buffer.compare(fs.readFileSync(summaryPath), summaryBytes)).toBe(0);

      // Calling without invocationId (only caller runId) also stays isolated.
      const noInvContrastDir = prepareContrastArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: stamp,
        runId: reusedCallerLabel,
        markerDir,
      });
      expect(noInvContrastDir).not.toBe(benchDir);
      expect(noInvContrastDir).not.toBe(standaloneContrastDir);

      // Verify perfGlobalSetup always mints a distinct HARNX_PERF_INVOCATION_ID even when PERF_RUN_ID repeats.
      process.env.PERF_RUN_ID = reusedCallerLabel;
      process.env.HARNX_PERF_INVOCATION_ID = 'stale-inherited-id';
      const teardown1 = perfGlobalSetup();
      const firstInv = process.env.HARNX_PERF_INVOCATION_ID;
      expect(firstInv).toBeTruthy();
      expect(firstInv).not.toBe('stale-inherited-id');
      expect(firstInv).not.toBe(reusedCallerLabel);
      expect(process.env.PERF_RUN_ID).toBe(reusedCallerLabel);

      const teardown2 = perfGlobalSetup();
      const secondInv = process.env.HARNX_PERF_INVOCATION_ID;
      expect(secondInv).toBeTruthy();
      expect(secondInv).not.toBe(firstInv);
      expect(process.env.PERF_RUN_ID).toBe(reusedCallerLabel);

      teardown1();
      teardown2();
    } finally {
      if (prevRunId === undefined) delete process.env.PERF_RUN_ID;
      else process.env.PERF_RUN_ID = prevRunId;
      if (prevInvId === undefined) delete process.env.HARNX_PERF_INVOCATION_ID;
      else process.env.HARNX_PERF_INVOCATION_ID = prevInvId;
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('fails closed on malformed, mismatched, missing-target, or symlinked invocation markers', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      fs.mkdirSync(artifactsRoot, { recursive: true });
      fs.mkdirSync(markerDir, { recursive: true });

      const cases: Array<{ id: string; setup: (markerPath: string) => void }> = [
        {
          id: 'inv-invalid-json',
          setup: (p) => fs.writeFileSync(p, '{not valid json'),
        },
        {
          id: 'inv-empty',
          setup: (p) => fs.writeFileSync(p, ''),
        },
        {
          id: 'inv-missing-dir-field',
          setup: (p) => fs.writeFileSync(p, JSON.stringify({ invocationId: 'inv-missing-dir-field' })),
        },
        {
          id: 'inv-relative-dir',
          setup: (p) =>
            fs.writeFileSync(
              p,
              JSON.stringify({ invocationId: 'inv-relative-dir', benchmarkArtifactDir: 'relative/dir' }),
            ),
        },
        {
          id: 'inv-mismatch-id',
          setup: (p) => {
            const validDir = path.join(artifactsRoot, 'valid-bench');
            fs.mkdirSync(validDir, { recursive: true });
            fs.writeFileSync(
              p,
              JSON.stringify({ invocationId: 'someone-else', benchmarkArtifactDir: validDir }),
            );
          },
        },
        {
          id: 'inv-missing-target-dir',
          setup: (p) =>
            fs.writeFileSync(
              p,
              JSON.stringify({
                invocationId: 'inv-missing-target-dir',
                benchmarkArtifactDir: path.join(artifactsRoot, 'does-not-exist'),
              }),
            ),
        },
        {
          id: 'inv-symlink-marker',
          setup: (p) => {
            const realMarker = path.join(tmpRoot, 'real-marker.json');
            const validDir = path.join(artifactsRoot, 'sym-target');
            fs.mkdirSync(validDir, { recursive: true });
            fs.writeFileSync(
              realMarker,
              JSON.stringify({ invocationId: 'inv-symlink-marker', benchmarkArtifactDir: validDir }),
            );
            fs.symlinkSync(realMarker, p);
          },
        },
        {
          id: 'inv-dir-marker',
          setup: (p) => fs.mkdirSync(p, { recursive: true }),
        },
      ];

      for (const c of cases) {
        const markerPath = getInvocationMarkerPath(c.id, markerDir);
        c.setup(markerPath);

        const beforeDirs = fs.readdirSync(artifactsRoot).sort();
        expect(() =>
          prepareContrastArtifactDir({
            mode: 'candidate',
            cwd: tmpRoot,
            artifactsRoot,
            runStamp: '20261219T184000Z',
            invocationId: c.id,
            markerDir,
          }),
        ).toThrow(/Malformed perf invocation marker/);
        expect(fs.readdirSync(artifactsRoot).sort()).toEqual(beforeDirs);
      }
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('refuses regular files, broken contrast-report symlinks, and directory symlinks as artifact paths', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      fs.mkdirSync(artifactsRoot, { recursive: true });

      const regularFile = path.join(tmpRoot, 'not-a-dir.txt');
      const originalBytes = Buffer.from('important');
      fs.writeFileSync(regularFile, originalBytes);
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: regularFile,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'file-run',
          markerDir,
        }),
      ).toThrow(/non-directory/);
      expect(Buffer.compare(fs.readFileSync(regularFile), originalBytes)).toBe(0);

      const realTarget = path.join(tmpRoot, 'real-target');
      fs.mkdirSync(realTarget, { recursive: true });
      const symlinkPath = path.join(tmpRoot, 'link-dir');
      fs.symlinkSync(realTarget, symlinkPath);
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: symlinkPath,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'symlink-run',
          markerDir,
        }),
      ).toThrow(/symlink/);

      const brokenReportDir = path.join(artifactsRoot, 'broken-report-link-dir');
      fs.mkdirSync(brokenReportDir, { recursive: true });
      fs.symlinkSync(
        path.join(tmpRoot, 'nonexistent-report.json'),
        path.join(brokenReportDir, 'contrast-report.json'),
      );
      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          explicitDir: brokenReportDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'broken-report-run',
          markerDir,
        }),
      ).toThrow(/existing contrast-report\.json/);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('does not misclassify ..-prefixed dir names and preserves eligible sibling dirs', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const customOutputDir = path.join(tmpRoot, 'pw-output');
      fs.mkdirSync(artifactsRoot, { recursive: true });
      fs.mkdirSync(customOutputDir, { recursive: true });

      // A "..capture" subdir inside Playwright outputDir must still be rejected.
      const dotDotInsideOutput = path.join(customOutputDir, '..capture');
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: dotDotInsideOutput,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'dotdot-pw-bench',
          markerDir,
          playwrightOutputDirs: [customOutputDir],
        }),
      ).toThrow(/Playwright output directory/);
      expect(fs.existsSync(dotDotInsideOutput)).toBe(false);

      // A "..staging/baseline-prod-order/run-1" descendant under artifactsRoot must still catch reserved segment.
      const dotDotReserved = path.join(artifactsRoot, '..staging', 'baseline-prod-order', 'run-1');
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: dotDotReserved,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'dotdot-reserved-bench',
          markerDir,
        }),
      ).toThrow(/preserved historical artifact directory/);
      expect(fs.existsSync(dotDotReserved)).toBe(false);

      // A sibling directory starting with outputDir's prefix remains eligible.
      const siblingDir = path.join(tmpRoot, 'pw-output-sibling', 'run-1');
      const createdSibling = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        explicitDir: siblingDir,
        cwd: tmpRoot,
        artifactsRoot,
        invocationId: 'pw-sibling-ok',
        markerDir,
        playwrightOutputDirs: [customOutputDir],
      });
      expect(createdSibling).toBe(siblingDir);
      expect(fs.existsSync(createdSibling)).toBe(true);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('blocks nearest-realpath symlink aliases into historical dirs while allowing safe sibling aliases', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const preservedDir = path.join(artifactsRoot, 'baseline-prod-order');
      const safeExternalDir = path.join(tmpRoot, 'safe-external');
      fs.mkdirSync(preservedDir, { recursive: true });
      fs.mkdirSync(markerDir, { recursive: true });
      fs.mkdirSync(safeExternalDir, { recursive: true });

      const sentinelPath = path.join(preservedDir, 'summary.json');
      const sentinelBytes = Buffer.from('{"gateStatus":"VERIFIED_BASELINE"}');
      fs.writeFileSync(sentinelPath, sentinelBytes);

      const aliasToPreserved = path.join(artifactsRoot, 'alias-to-baseline');
      fs.symlinkSync(preservedDir, aliasToPreserved);
      const nestedViaAlias = path.join(aliasToPreserved, 'new-capture');

      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: nestedViaAlias,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'alias-bench-bad',
          markerDir,
        }),
      ).toThrow(/preserved historical artifact directory/);
      expect(fs.existsSync(path.join(preservedDir, 'new-capture'))).toBe(false);

      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          explicitDir: nestedViaAlias,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'alias-contrast-bad',
          markerDir,
        }),
      ).toThrow(/preserved historical artifact directory/);
      expect(fs.existsSync(path.join(preservedDir, 'new-capture'))).toBe(false);

      // Even a tampered marker pointing through an alias into a historical dir must fail closed.
      const existingViaAlias = path.join(preservedDir, 'existing-child');
      fs.mkdirSync(existingViaAlias, { recursive: true });
      const markerPath = getInvocationMarkerPath('alias-marker-bad', markerDir);
      fs.writeFileSync(
        markerPath,
        JSON.stringify({
          invocationId: 'alias-marker-bad',
          benchmarkArtifactDir: path.join(aliasToPreserved, 'existing-child'),
        }),
      );
      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'alias-marker-bad',
          markerDir,
        }),
      ).toThrow(/preserved historical artifact directory/);

      expect(Buffer.compare(fs.readFileSync(sentinelPath), sentinelBytes)).toBe(0);

      // An alias resolving outside historical/Playwright directories remains allowed.
      const aliasToSafe = path.join(artifactsRoot, 'alias-to-safe');
      fs.symlinkSync(safeExternalDir, aliasToSafe);
      const allowedTarget = path.join(aliasToSafe, 'run-ok');
      const claimed = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        explicitDir: allowedTarget,
        cwd: tmpRoot,
        artifactsRoot,
        invocationId: 'alias-safe-bench',
        markerDir,
      });
      expect(claimed).toBe(allowedTarget);
      const companion = prepareContrastArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        invocationId: 'alias-safe-bench',
        markerDir,
      });
      expect(companion).toBe(allowedTarget);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('enforces exclusive ownership before summary or contrast-report exists', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-guard-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      fs.mkdirSync(artifactsRoot, { recursive: true });

      // Pre-existing empty dir (e.g. mktemp -d) can be claimed once, never twice, even before files are written.
      const emptyDir = fs.mkdtempSync(path.join(tmpRoot, 'precreated-empty-'));
      const claimedDir = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        explicitDir: emptyDir,
        cwd: tmpRoot,
        artifactsRoot,
        invocationId: 'claim-1',
        markerDir,
      });
      expect(claimedDir).toBe(emptyDir);

      // Second benchmark with a different invocationId cannot claim the same dir even though summary.json doesn't exist yet.
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: emptyDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'claim-2',
          markerDir,
        }),
      ).toThrow(/Refusing to (overwrite|reuse)/);

      // Standalone contrast with a different invocationId also cannot claim the already-claimed dir.
      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          explicitDir: emptyDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'claim-3',
          markerDir,
        }),
      ).toThrow(/Refusing to write contrast report/);

      // Same-invocation companion contrast can claim once, then a second same-invocation contrast fails closed even before contrast-report.json exists.
      const companion = prepareContrastArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        invocationId: 'claim-1',
        markerDir,
      });
      expect(companion).toBe(emptyDir);
      expect(() =>
        prepareContrastArtifactDir({
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'claim-1',
          markerDir,
        }),
      ).toThrow(/already-claimed contrast directory/);

      // Standalone contrast on its own fresh explicit dir also refuses a second benchmark/contrast claimant.
      const standaloneDir = path.join(tmpRoot, 'standalone-contrast-dir');
      expect(
        prepareContrastArtifactDir({
          mode: 'candidate',
          explicitDir: standaloneDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'standalone-c-1',
          markerDir,
        }),
      ).toBe(standaloneDir);
      expect(() =>
        prepareBenchmarkArtifactDir({
          mode: 'candidate',
          explicitDir: standaloneDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'standalone-b-2',
          markerDir,
        }),
      ).toThrow(/Refusing to (overwrite|reuse)/);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('resolves concurrent multi-process races atomically across explicit and auto-generated dirs', async () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-race-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      fs.mkdirSync(artifactsRoot, { recursive: true });
      const moduleUrl = new URL('./perfArtifactDir.ts', import.meta.url).href;

      const startSynchronizedWorkers = async (optsList: Array<Record<string, unknown>>) => {
        const children = optsList.map((opts) => {
          const script = `
            import { prepareBenchmarkArtifactDir } from ${JSON.stringify(moduleUrl)};
            process.stdout.write('READY\\n');
            process.stdin.once('data', () => {
              process.stdin.pause();
              const dir = prepareBenchmarkArtifactDir(${JSON.stringify(opts)});
              process.stdout.write('DIR:' + dir + '\\n');
            });
          `;
          const child = spawn(process.execPath, ['--input-type=module', '-e', script], {
            stdio: ['pipe', 'pipe', 'pipe'],
          });
          let stdout = '';
          let stderr = '';
          let readyResolved = false;
          let resolveReady!: () => void;
          const ready = new Promise<void>((resolve) => {
            resolveReady = resolve;
          });
          const done = new Promise<{ code: number | null; stdout: string; stderr: string }>(
            (resolve, reject) => {
              child.stdout.on('data', (chunk) => {
                stdout += String(chunk);
                if (!readyResolved && stdout.includes('READY\n')) {
                  readyResolved = true;
                  resolveReady();
                }
              });
              child.stderr.on('data', (chunk) => {
                stderr += String(chunk);
              });
              child.on('error', reject);
              child.on('close', (code) => {
                const dirLine = stdout
                  .split('\n')
                  .find((line) => line.startsWith('DIR:'))
                  ?.slice(4)
                  .trim();
                resolve({ code, stdout: dirLine ?? '', stderr: stderr.trim() });
              });
            },
          );
          return { child, ready, done };
        });

        await Promise.all(children.map((c) => c.ready));
        for (const c of children) {
          c.child.stdin.end('GO\n');
        }
        return Promise.all(children.map((c) => c.done));
      };

      // 1. Two synchronized workers racing on the exact same empty pre-existing explicitDir:
      // strictly 1 wins and 1 fails closed.
      const contestedDir = fs.mkdtempSync(path.join(tmpRoot, 'contested-empty-'));
      const [explicitA, explicitB] = await startSynchronizedWorkers([
        {
          mode: 'candidate',
          explicitDir: contestedDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'race-explicit-a',
          markerDir,
        },
        {
          mode: 'candidate',
          explicitDir: contestedDir,
          cwd: tmpRoot,
          artifactsRoot,
          invocationId: 'race-explicit-b',
          markerDir,
        },
      ]);
      const explicitResults = [explicitA, explicitB];
      const explicitSuccesses = explicitResults.filter((r) => r.code === 0);
      const explicitFailures = explicitResults.filter((r) => r.code !== 0);
      expect(explicitSuccesses).toHaveLength(1);
      expect(explicitSuccesses[0]!.stdout).toBe(contestedDir);
      expect(explicitFailures).toHaveLength(1);
      expect(explicitFailures[0]!.stderr).toMatch(/Refusing to (overwrite|reuse)/);

      // 2. Two synchronized workers racing on the exact same runStamp without explicitDir:
      // both succeed and receive distinct directories.
      const raceStamp = '20261220T020000000Z';
      const [autoA, autoB] = await startSynchronizedWorkers([
        {
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot,
          runStamp: raceStamp,
          invocationId: 'race-auto-a',
          markerDir,
        },
        {
          mode: 'candidate',
          cwd: tmpRoot,
          artifactsRoot,
          runStamp: raceStamp,
          invocationId: 'race-auto-b',
          markerDir,
        },
      ]);
      expect(autoA.code).toBe(0);
      expect(autoB.code).toBe(0);
      expect(autoA.stdout).not.toBe(autoB.stdout);
      expect(new Set([autoA.stdout, autoB.stdout])).toEqual(
        new Set([
          path.join(artifactsRoot, `candidate-prod-order-${raceStamp}`),
          path.join(artifactsRoot, `candidate-prod-order-${raceStamp}-1`),
        ]),
      );
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  test('retries next suffix without touching winner when explicit capture wins exclusive claim after generated mkdir', () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'harnx-perf-interleave-'));
    try {
      const artifactsRoot = path.join(tmpRoot, 'perf-runtime-notes');
      const markerDir = path.join(tmpRoot, 'markers');
      const stamp = '20261220T023500000Z';
      const expectedFirstDir = path.join(artifactsRoot, `candidate-prod-order-${stamp}`);
      const expectedRetryDir = path.join(artifactsRoot, `candidate-prod-order-${stamp}-1`);

      let hookHits = 0;
      let winnerClaimBytes: Buffer | null = null;
      let winnerSummaryBytes: Buffer | null = null;
      const winnerSummaryPath = path.join(expectedFirstDir, 'summary.json');
      const winnerClaimPath = path.join(expectedFirstDir, '.harnx-perf-claim.json');

      const generatedDir = prepareBenchmarkArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: stamp,
        invocationId: 'gen-interleaved-bench',
        markerDir,
        onBeforeDefaultDirClaim: (candidateDir) => {
          hookHits += 1;
          if (candidateDir !== expectedFirstDir) return;

          // Explicit capture arrives right after generated mkdir(expectedFirstDir) and wins exclusive wx claim.
          const explicitWinnerDir = prepareBenchmarkArtifactDir({
            mode: 'candidate',
            explicitDir: candidateDir,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: 'explicit-winner-bench',
            markerDir,
          });
          expect(explicitWinnerDir).toBe(expectedFirstDir);
          fs.writeFileSync(
            winnerSummaryPath,
            JSON.stringify({ winner: 'explicit-winner-bench', gateStatus: 'VERIFIED_PASS' }),
          );
          winnerClaimBytes = fs.readFileSync(winnerClaimPath);
          winnerSummaryBytes = fs.readFileSync(winnerSummaryPath);

          // A second explicit loser arriving on the claimed dir must still fail closed.
          expect(() =>
            prepareBenchmarkArtifactDir({
              mode: 'candidate',
              explicitDir: candidateDir,
              cwd: tmpRoot,
              artifactsRoot,
              invocationId: 'explicit-loser-bench',
              markerDir,
            }),
          ).toThrow(/Refusing to (overwrite|reuse)/);
          expect(() =>
            prepareContrastArtifactDir({
              mode: 'candidate',
              explicitDir: candidateDir,
              cwd: tmpRoot,
              artifactsRoot,
              invocationId: 'explicit-loser-contrast',
              markerDir,
            }),
          ).toThrow(/Refusing to write contrast report/);
        },
      });

      expect(hookHits).toBe(2);
      expect(generatedDir).toBe(expectedRetryDir);
      expect(Buffer.compare(fs.readFileSync(winnerClaimPath), winnerClaimBytes!)).toBe(0);
      expect(Buffer.compare(fs.readFileSync(winnerSummaryPath), winnerSummaryBytes!)).toBe(0);
      expect(
        JSON.parse(fs.readFileSync(path.join(expectedRetryDir, '.harnx-perf-claim.json'), 'utf8')),
      ).toMatchObject({ kind: 'benchmark', invocationId: 'gen-interleaved-bench' });
      expect(
        JSON.parse(
          fs.readFileSync(getInvocationMarkerPath('gen-interleaved-bench', markerDir), 'utf8'),
        ),
      ).toMatchObject({
        invocationId: 'gen-interleaved-bench',
        benchmarkArtifactDir: expectedRetryDir,
      });

      // Standalone generated contrast must likewise retry next suffix if explicit contrast wins after mkdir.
      const contrastStamp = '20261220T023600000Z';
      const expectedContrastFirst = path.join(artifactsRoot, `candidate-prod-order-${contrastStamp}`);
      const expectedContrastRetry = path.join(
        artifactsRoot,
        `candidate-prod-order-${contrastStamp}-1`,
      );
      let contrastClaimBytes: Buffer | null = null;
      let contrastReportBytes: Buffer | null = null;
      const contrastClaimPath = path.join(expectedContrastFirst, '.harnx-perf-claim.json');
      const contrastReportPath = path.join(expectedContrastFirst, 'contrast-report.json');

      const generatedContrastDir = prepareContrastArtifactDir({
        mode: 'candidate',
        cwd: tmpRoot,
        artifactsRoot,
        runStamp: contrastStamp,
        invocationId: 'gen-interleaved-contrast',
        markerDir,
        onBeforeDefaultDirClaim: (candidateDir) => {
          if (candidateDir !== expectedContrastFirst) return;
          const explicitContrastWinner = prepareContrastArtifactDir({
            mode: 'candidate',
            explicitDir: candidateDir,
            cwd: tmpRoot,
            artifactsRoot,
            invocationId: 'explicit-winner-contrast',
            markerDir,
          });
          expect(explicitContrastWinner).toBe(expectedContrastFirst);
          fs.writeFileSync(contrastReportPath, JSON.stringify({ winner: 'explicit-contrast' }));
          contrastClaimBytes = fs.readFileSync(contrastClaimPath);
          contrastReportBytes = fs.readFileSync(contrastReportPath);

          expect(() =>
            prepareContrastArtifactDir({
              mode: 'candidate',
              explicitDir: candidateDir,
              cwd: tmpRoot,
              artifactsRoot,
              invocationId: 'explicit-loser-contrast-2',
              markerDir,
            }),
          ).toThrow(/existing contrast-report\.json/);
        },
      });

      expect(generatedContrastDir).toBe(expectedContrastRetry);
      expect(Buffer.compare(fs.readFileSync(contrastClaimPath), contrastClaimBytes!)).toBe(0);
      expect(Buffer.compare(fs.readFileSync(contrastReportPath), contrastReportBytes!)).toBe(0);
      expect(
        JSON.parse(
          fs.readFileSync(path.join(expectedContrastRetry, '.harnx-perf-claim.json'), 'utf8'),
        ),
      ).toMatchObject({ kind: 'contrast-standalone', invocationId: 'gen-interleaved-contrast' });
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });
});
