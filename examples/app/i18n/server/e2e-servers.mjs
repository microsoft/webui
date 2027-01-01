// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { spawn, spawnSync } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';

const pnpm = process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm';

function runStep(args) {
  const result = spawnSync(pnpm, args, { stdio: 'inherit', shell: process.platform === 'win32' });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`pnpm ${args.join(' ')} exited with status ${result.status ?? 'null'}`);
  }
}

async function waitForUrl(url, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      if (response.ok) return;
    } catch {
      // Server not listening yet.
    }
    await delay(150);
  }
  throw new Error(`Timed out waiting for ${url}`);
}

// Build first so the server packs, release selector and default state are ready.
runStep(['run', 'build']);

const children = [];
const shutdown = () => {
  for (const child of children) {
    if (!child.killed) child.kill();
  }
};
for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    shutdown();
    process.exit(0);
  });
}

const api = spawn(process.execPath, ['server/index.mjs', '--port', '3025'], {
  stdio: 'inherit',
});
children.push(api);
api.once('exit', code => {
  if (code && code !== 0) {
    shutdown();
    process.exit(code);
  }
});

await waitForUrl('http://127.0.0.1:3025/health', 30_000);

const server = spawn(
  process.execPath,
  [
    '../../native-build.mjs',
    'cli',
    'serve',
    './src',
    '--state',
    './.i18n-server/default-state.json',
    '--locale-pack',
    './.i18n-server/en/server.json',
    '--locale-pack',
    './.i18n-server/es/server.json',
    '--plugin=webui',
    '--theme=@microsoft/webui-examples-theme',
    '--servedir',
    './dist',
    '--port',
    '3015',
    '--api-port',
    '3025',
    '--minify',
    '--watch',
  ],
  {
    stdio: 'inherit',
    env: { ...process.env, WEBUI_NO_WATCH: '1' },
  },
);
children.push(server);
server.once('exit', code => {
  shutdown();
  process.exit(code ?? 0);
});
