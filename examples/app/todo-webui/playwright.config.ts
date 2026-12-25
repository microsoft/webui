// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { defineConfig } from '@playwright/test';

const level = (process.env.WEBUI_CONFORMANCE_LEVEL ?? 'all').toLowerCase();

export default defineConfig({
  testDir: './tests',
  snapshotPathTemplate:
    '{snapshotDir}/{testFileDir}/{testFileName}-snapshots/{arg}-{projectName}{ext}',
  timeout: 30_000,
  ...(level === 'level1' ? { grepInvert: /@level2/ } : {}),
  ...(level === 'level2' ? { grep: /@level2/ } : {}),
  use: {
    baseURL: 'http://127.0.0.1:3006',
    screenshot: 'only-on-failure',
  },
  projects: [
    { name: 'chromium', use: { browserName: 'chromium' } },
  ],
});
