// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { defineConfig, devices, type PlaywrightTestProject } from '@playwright/test';
import {
  CHROMIUM_ONLY_L1_SPECS,
  LEVEL2_WIRE_AND_INTERNAL_SPECS,
} from './tests/conformance-manifest.ts';

const port = 39101;
const level = (process.env.WEBUI_CONFORMANCE_LEVEL ?? 'all').toLowerCase();
const requestedBrowsers = (process.env.WEBUI_BROWSERS ?? 'chromium')
  .split(',')
  .map(entry => entry.trim().toLowerCase())
  .filter(Boolean);

const projects: PlaywrightTestProject[] = [];

if (requestedBrowsers.includes('chromium')) {
  const chromiumProject: PlaywrightTestProject = {
    name: 'chromium',
    use: {
      ...devices['Desktop Chrome'],
      launchOptions: {
        args: ['--enable-blink-features=DeclarativeCSSModules'],
      },
    },
  };
  if (level === 'level1') {
    chromiumProject.testIgnore = [...LEVEL2_WIRE_AND_INTERNAL_SPECS];
  } else if (level === 'level2') {
    chromiumProject.testMatch = [...LEVEL2_WIRE_AND_INTERNAL_SPECS];
  }
  projects.push(chromiumProject);
}

if (requestedBrowsers.includes('firefox') && level !== 'level2') {
  projects.push({
    name: 'firefox',
    use: { ...devices['Desktop Firefox'] },
    testIgnore: [...LEVEL2_WIRE_AND_INTERNAL_SPECS, ...CHROMIUM_ONLY_L1_SPECS],
  });
}

if (requestedBrowsers.includes('webkit') && level !== 'level2') {
  projects.push({
    name: 'webkit',
    use: { ...devices['Desktop Safari'] },
    testIgnore: [...LEVEL2_WIRE_AND_INTERNAL_SPECS, ...CHROMIUM_ONLY_L1_SPECS],
  });
}

if (projects.length === 0) {
  throw new Error(
    `No Playwright projects selected for WEBUI_BROWSERS="${process.env.WEBUI_BROWSERS ?? 'chromium'}" ` +
      `and WEBUI_CONFORMANCE_LEVEL="${level}" (expected chromium/firefox/webkit; level2 requires chromium).`,
  );
}

export default defineConfig({
  testDir: './tests/fixtures',
  testMatch: '**/*.spec.ts',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: process.env.CI ? 1 : undefined,
  timeout: 30_000,
  outputDir: 'test-results',
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    screenshot: 'only-on-failure',
  },
  projects,
  webServer: {
    command: 'node --experimental-strip-types ./tests/server.ts',
    port,
    reuseExistingServer: !process.env.CI,
  },
});
