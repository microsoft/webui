// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { defineConfig, devices, type PlaywrightTestProject } from '@playwright/test';

const requestedBrowsers = (process.env['WEBUI_BROWSERS'] ?? 'chromium')
  .split(',')
  .map(entry => entry.trim().toLowerCase())
  .filter(Boolean);

const projects: PlaywrightTestProject[] = [];
if (requestedBrowsers.includes('chromium')) {
  projects.push({ name: 'chromium', use: { ...devices['Desktop Chrome'] } });
}
if (requestedBrowsers.includes('firefox')) {
  projects.push({ name: 'firefox', use: { ...devices['Desktop Firefox'] } });
}
if (requestedBrowsers.includes('webkit')) {
  projects.push({ name: 'webkit', use: { ...devices['Desktop Safari'] } });
}

if (projects.length === 0) {
  throw new Error(
    `No Playwright projects selected for WEBUI_BROWSERS="${process.env['WEBUI_BROWSERS'] ?? 'chromium'}" ` +
      '(expected one or more of: chromium, firefox, webkit).',
  );
}

export default defineConfig({
  testDir: '..',
  testMatch: ['i18n-sw-navigation.spec.ts'],
  fullyParallel: false,
  workers: 1,
  retries: process.env['CI'] ? 1 : 0,
  expect: {
    timeout: 15_000,
  },
  use: {
    trace: 'on-first-retry',
  },
  projects,
});
