// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { defineConfig } from '@playwright/test';

const requestedBrowsers = (process.env.WEBUI_BROWSERS ?? 'chromium,firefox')
  .split(',')
  .map((b) => b.trim().toLowerCase())
  .filter(Boolean);

const allProjects = [
  { name: 'chromium', use: { browserName: 'chromium' as const } },
  { name: 'firefox', use: { browserName: 'firefox' as const } },
];

const projects = allProjects.filter((p) => requestedBrowsers.includes(p.name));
if (projects.length === 0) {
  throw new Error(
    `WEBUI_BROWSERS="${process.env.WEBUI_BROWSERS ?? ''}" matched no Playwright projects (expected chromium, firefox)`,
  );
}

export default defineConfig({
  testDir: './tests',
  timeout: 45_000,
  use: {
    baseURL: 'http://127.0.0.1:3024',
    screenshot: 'only-on-failure',
  },
  webServer: {
    command: 'pnpm run build && pnpm run start:server',
    url: 'http://127.0.0.1:3024/health',
    reuseExistingServer: true,
    timeout: 180_000,
  },
  projects,
});
