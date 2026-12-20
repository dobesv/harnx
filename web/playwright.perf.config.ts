import { defineConfig, devices } from '@playwright/test';

const targetDir = process.env.PERF_TARGET_DIR || '.';

if (!process.env.PERF_RUN_STAMP) {
  process.env.PERF_RUN_STAMP = new Date().toISOString().replace(/[-:.]/g, '');
}

export default defineConfig({
  testDir: './tests/e2e',
  testMatch: /perf-runtime-notes\.spec\.ts/,
  globalSetup: './tests/e2e/perfGlobalSetup.ts',
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [['list']],
  timeout: 240_000,

  use: {
    baseURL: 'http://127.0.0.1:4181',
    viewport: { width: 1440, height: 900 },
    // Omit unsupported `animations` option: Playwright `UseOptions` does not
    // accept it (it only applies to screenshot helpers) and prior runs kept
    // default motion settings when creating explicit contexts.
    timezoneId: 'UTC',
  },

  projects: [
    {
      name: 'chromium-perf',
      use: { ...devices['Desktop Chrome'], colorScheme: 'light' },
    },
  ],

  webServer: {
    command: 'pnpm preview --host 127.0.0.1 --port 4181 --strictPort',
    cwd: targetDir,
    url: 'http://127.0.0.1:4181',
    reuseExistingServer: false,
  },
});
