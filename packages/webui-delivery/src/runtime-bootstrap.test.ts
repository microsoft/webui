// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import './browser-shim.js';
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { loadRuntimeBootstrap } from './runtime-bootstrap.js';

test('loadRuntimeBootstrap losslessly merges pre-registered templates, inventory, and styles', () => {
  const prevWin = window.__webui;
  const origGetById = document.getElementById;
  let removed = 0;

  try {
    window.__webui = {
      buildId: 'b-1',
      inventory: '01',
      styleInventory: '04',
      templates: {
        'preloaded-card': { v: 8, h: '<article>Full</article>' },
        'preloaded-elided': { v: 8, h: '', se: 1 },
        'cached-only': { v: 8, h: '<aside></aside>' },
      },
      componentStyles: {
        version: 1,
        strategy: 'style',
        resources: { 'cached-only': { kind: 'style', css: '.c{}' } },
        closures: { 'cached-only': ['cached-only'] },
      },
    } as typeof window.__webui;

    document.getElementById = ((id: string) => {
      if (id !== 'webui-data') return null;
      return {
        textContent: JSON.stringify({
          buildId: 'b-1',
          inventory: '02',
          styleInventory: '08',
          state: { page: 'home' },
          templates: {
            'preloaded-card': { v: 8, h: '', se: 1 },
            'preloaded-elided': { v: 8, h: '<main>Upgraded</main>' },
            'ssr-card': { v: 8, h: '<p></p>' },
          },
          componentStyles: {
            version: 1,
            strategy: 'style',
            resources: { 'ssr-card': { kind: 'style', css: '.s{}' } },
            closures: { 'ssr-card': ['ssr-card'] },
          },
        }),
        remove() { removed++; },
      } as unknown as HTMLElement;
    }) as typeof document.getElementById;

    loadRuntimeBootstrap();

    assert.equal(removed, 1);
    assert.deepEqual(window.__webui?.state, { page: 'home' });
    const templates = (window.__webui as { templates?: Record<string, { h?: string; se?: number }> })?.templates;
    assert.equal(templates?.['cached-only']?.h, '<aside></aside>');
    assert.equal(templates?.['ssr-card']?.h, '<p></p>');
    assert.equal(templates?.['preloaded-card']?.h, '<article>Full</article>');
    assert.equal(templates?.['preloaded-card']?.se, undefined);
    assert.equal(templates?.['preloaded-elided']?.h, '<main>Upgraded</main>');
    assert.equal(window.__webui?.inventory, '03');
    assert.equal(window.__webui?.styleInventory, '0c');
    assert.ok(window.__webui?.componentStyles?.resources['cached-only']);
    assert.ok(window.__webui?.componentStyles?.resources['ssr-card']);
  } finally {
    document.getElementById = origGetById;
    window.__webui = prevWin;
  }
});
