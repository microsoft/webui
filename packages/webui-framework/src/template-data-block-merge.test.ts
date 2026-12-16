// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { describe, test } from 'node:test';
import assert from 'node:assert/strict';

import { getSSRState, getTemplate, registerTemplateData } from './template.js';

// Runs in its own process so `loadWebUIDataBlock`'s one-shot latch starts clean.
describe('SSR data block lossless merge', () => {
  test('rejects mismatched buildId before mutating window.__webui', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    let removed = 0;

    try {
      const preloaded = { v: 8, h: '<div>Stale</div>', p: ['oldPath'] };
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: { buildId: 'build-old', templates: { 'conflict-card': preloaded } } },
        configurable: true,
        writable: true,
      });
      Object.defineProperty(globalThis, 'document', {
        value: {
          readyState: 'complete',
          getElementById(id: string) {
            if (id !== 'webui-data') return null;
            return {
              textContent: JSON.stringify({
                buildId: 'build-new',
                state: { title: 'Mismatch' },
                templates: {
                  'conflict-card': { v: 8, h: '', se: 1, p: ['newPath'] },
                },
              }),
              remove() { removed++; },
            };
          },
        },
        configurable: true,
        writable: true,
      });

      assert.throws(() => getSSRState('title'), /Resources use different builds/);
      assert.equal(removed, 0, 'failed bootstrap merge must not remove #webui-data');
      assert.equal(window.__webui!.state, undefined, 'failed merge must not mutate state');
      assert.equal(window.__webui!.templates!['conflict-card'], preloaded);
    } finally {
      if (previousWindow) Object.defineProperty(globalThis, 'window', previousWindow);
      else Reflect.deleteProperty(globalThis, 'window');
      if (previousDocument) Object.defineProperty(globalThis, 'document', previousDocument);
      else Reflect.deleteProperty(globalThis, 'document');
    }
  });

  test('merges pre-registered templates, preserves full client HTML over se:1, and ORs inventory bits', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    let removed = 0;

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            buildId: 'build-42',
            inventory: '01',
            styleInventory: '04',
            componentStyles: {
              version: 1,
              strategy: 'style',
              resources: {
                'preloaded-card': { kind: 'style', css: '.preloaded{}' },
                'preloaded-null': { kind: 'style', css: null },
                'ssr-null': { kind: 'style', css: '.keep-preloaded{}' },
              },
              closures: {
                'preloaded-card': ['preloaded-card'],
                'preloaded-null': ['preloaded-null'],
                'ssr-null': ['ssr-null'],
              },
            },
          },
        },
        configurable: true,
        writable: true,
      });
      Object.defineProperty(globalThis, 'document', {
        value: {
          readyState: 'complete',
          getElementById(id: string) {
            if (id !== 'webui-data') return null;
            return {
              textContent: JSON.stringify({
                buildId: 'build-42',
                inventory: '02',
                styleInventory: '08',
                state: { title: 'Merged SSR' },
                componentStyles: {
                  version: 1,
                  strategy: 'style',
                  resources: {
                    'ssr-card': { kind: 'style', css: '.ssr{}' },
                    'preloaded-null': { kind: 'style', css: '.from-ssr{}' },
                    'ssr-null': { kind: 'style', css: null },
                  },
                  closures: {
                    'ssr-card': ['ssr-card'],
                    'preloaded-null': ['preloaded-null'],
                    'ssr-null': ['ssr-null'],
                  },
                },
                templates: {
                  'shared-card': { v: 8, h: '', se: 1 },
                  'upgraded-card': { v: 8, h: '<section>Full From SSR</section>' },
                  'ssr-only-card': { v: 8, h: '<article></article>' },
                },
              }),
              remove() { removed++; },
            };
          },
        },
        configurable: true,
        writable: true,
      });

      registerTemplateData({
        'shared-card': { v: 8, h: '<div>Preloaded Full HTML</div>' },
        'upgraded-card': { v: 8, h: '', se: 1 },
        'preloaded-only': { v: 8, h: '<dialog></dialog>' },
      });

      assert.equal(getSSRState<string>('title'), 'Merged SSR');
      assert.equal(removed, 1);

      assert.equal(getTemplate('preloaded-only')?.h, '<dialog></dialog>');
      assert.equal(getTemplate('ssr-only-card')?.h, '<article></article>');
      assert.equal(getTemplate('shared-card')?.h, '<div>Preloaded Full HTML</div>');
      assert.equal(getTemplate('shared-card')?.se, undefined);
      assert.equal(getTemplate('upgraded-card')?.h, '<section>Full From SSR</section>');
      assert.equal(getTemplate('upgraded-card')?.se, undefined);
      assert.equal(window.__webui!.inventory, '03');
      assert.equal(window.__webui!.styleInventory, '0c');
      assert.ok(window.__webui!.componentStyles?.resources['preloaded-card']);
      assert.ok(window.__webui!.componentStyles?.resources['ssr-card']);
      assert.equal(
        (window.__webui!.componentStyles?.resources['preloaded-null'] as { css?: string | null })?.css,
        '.from-ssr{}',
        'concrete SSR CSS must win over pre-registered null CSS',
      );
      assert.equal(
        (window.__webui!.componentStyles?.resources['ssr-null'] as { css?: string | null })?.css,
        '.keep-preloaded{}',
        'concrete pre-registered CSS must not be clobbered by SSR null CSS',
      );
    } finally {
      if (previousWindow) Object.defineProperty(globalThis, 'window', previousWindow);
      else Reflect.deleteProperty(globalThis, 'window');
      if (previousDocument) Object.defineProperty(globalThis, 'document', previousDocument);
      else Reflect.deleteProperty(globalThis, 'document');
    }
  });
});
