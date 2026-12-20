// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { defineConfig, devices, type PlaywrightTestProject } from '@playwright/test';

const port = 39102;
const requestedBrowsers = (process.env.WEBUI_BROWSERS ?? 'chromium')
  .split(',')
  .map(entry => entry.trim().toLowerCase())
  .filter(Boolean);

const projects: PlaywrightTestProject[] = [];
if (requestedBrowsers.includes('chromium')) {
  projects.push({ name: 'chromium', use: { ...devices['Desktop Chrome'] } });
}
if (requestedBrowsers.includes('firefox')) {
  projects.push({
    name: 'firefox',
    use: { ...devices['Desktop Firefox'] },
    // Trusted Types & CDP heap specs target Chromium engine capabilities.
    testIgnore: ['router-trusted-types.spec.ts', 'router-memory-leak.spec.ts'],
  });
}
if (requestedBrowsers.includes('webkit')) {
  projects.push({
    name: 'webkit',
    use: { ...devices['Desktop Safari'] },
    testIgnore: ['router-trusted-types.spec.ts', 'router-memory-leak.spec.ts'],
  });
}

if (projects.length === 0) {
  throw new Error(
    `No Playwright projects selected for WEBUI_BROWSERS="${process.env.WEBUI_BROWSERS ?? 'chromium'}" ` +
      `(expected one or more of: chromium, firefox, webkit).`,
  );
}

export default defineConfig({
  testDir: './tests',
  fullyParallel: true,
  retries: process.env.CI ? 2 : 0,
  workers: process.env.CI ? 1 : undefined,
  expect: {
    timeout: 10_000,
  },
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    trace: 'on-first-retry',
  },
  projects,
  webServer: {
    command: `pnpm build:e2e && cargo run -p microsoft-webui-cli -- serve ./tests/fixtures/router-app/src --plugin=webui --servedir ./tests/fixtures/router-app/dist --state ./tests/fixtures/router-app/data/state.json --port ${port}`,
    port,
    reuseExistingServer: true,
  },
});
