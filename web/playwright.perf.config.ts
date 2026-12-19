import { defineConfig, devices } from '@playwright/test';

const targetDir = process.env.PERF_TARGET_DIR || '.';

export default defineConfig({
  testDir: './tests/e2e',
  testMatch: /perf-runtime-notes\.spec\.ts/,
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [['list']],
  timeout: 240_000,

  use: {
    baseURL: 'http://127.0.0.1:4181',
    viewport: { width: 1440, height: 900 },
    animations: 'disabled',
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
