import crypto from 'node:crypto';
import fs from 'node:fs';
import { formatPerfRunStamp, getInvocationMarkerPath } from './perfArtifactDir';

export function mintPerfInvocationId(): string {
  return `${formatPerfRunStamp()}-pid${process.pid}-${crypto.randomUUID()}`;
}

export default function perfGlobalSetup() {
  // Always mint a fresh internal invocation identity once in the Playwright
  // coordinator process before workers spawn, ignoring any reused caller
  // PERF_RUN_ID or inherited HARNX_PERF_INVOCATION_ID.
  const invocationId = mintPerfInvocationId();
  process.env.HARNX_PERF_INVOCATION_ID = invocationId;

  return () => {
    const markerPath = getInvocationMarkerPath(invocationId);
    try {
      fs.rmSync(markerPath, { force: true });
    } catch {
      // Best-effort cleanup of the invocation-scoped marker file.
    }
  };
}
