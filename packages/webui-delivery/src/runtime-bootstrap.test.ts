// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import './browser-shim.js';
import { strict as assert } from 'node:assert';
import { afterEach, test } from 'node:test';
import {
  loadRuntimeBootstrap,
  resetRuntimeBootstrapForTests,
} from './runtime-bootstrap.js';

const origGetById = document.getElementById;
let mockDataEl: { textContent: string; removed: boolean; remove(): void } | null = null;

afterEach(() => {
  resetRuntimeBootstrapForTests();
  mockDataEl = null;
  document.getElementById = origGetById;
  delete (window as { __webui?: unknown }).__webui;
});

function installDataElement(json: unknown): { textContent: string; removed: boolean; remove(): void } {
  const el = {
    textContent: JSON.stringify(json),
    removed: false,
    remove() { el.removed = true; },
  };
  mockDataEl = el;
  (document as unknown as { getElementById: (id: string) => unknown }).getElementById =
    (id: string) => (id === 'webui-data' && mockDataEl && !mockDataEl.removed ? mockDataEl : null);
  return el;
}

test('loadRuntimeBootstrap merges pre-registered shared-module templates and preserves buildId', () => {
  const preRegisteredHome = { v: 8 as const, h: '<main>Cached</main>' };
  window.__webui = {
    buildId: 'sha256:warm-build',
    templates: {
      'shell-header': { v: 8, h: '<header>Warm</header>' },
      'route-home': preRegisteredHome,
    },
  };
  const el = installDataElement({
    state: { user: 'Ada' },
    chain: [{ component: 'route-home', path: '/', params: {} }],
    inventory: '03',
    templates: {
      'route-home': { v: 8, h: '<main>Duplicate</main>' },
      'uncached-leaf': { v: 8, h: '<span>Fresh</span>' },
    },
  });

  loadRuntimeBootstrap();

  assert.equal(window.__webui?.buildId, 'sha256:warm-build');
  assert.equal(
    window.__webui?.templates?.['route-home'],
    preRegisteredHome,
    'pre-registered TemplateMeta identity must win over duplicate #webui-data entry',
  );
  assert.deepEqual(Object.keys(window.__webui?.templates ?? {}).sort(), [
    'route-home',
    'shell-header',
    'uncached-leaf',
  ]);
  assert.equal(el.removed, true);
});

test('loadRuntimeBootstrap rejects mismatched buildId between shared module and #webui-data', () => {
  window.__webui = {
    buildId: 'sha256:old-build',
    templates: { 'shell-header': { v: 8, h: '<header></header>' } },
  };
  installDataElement({
    buildId: 'sha256:new-build',
    state: {},
    templates: {},
  });

  assert.throws(() => loadRuntimeBootstrap(), /Resources use different builds/);
});
