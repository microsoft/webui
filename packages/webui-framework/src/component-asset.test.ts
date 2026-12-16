// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

import { takeGeneratedComponentAssetStyles } from './component-asset/generated-manifest.js';
import { defineComponentAsset } from './component-asset-runtime.js';
import { getTemplate, type TemplateMeta } from './template.js';
import { defineComponentAssets } from './component-asset.js';
import { validateAsset, type ComponentAsset } from './component-asset/asset.js';
import {
  installComponentStyles,
  registerComponentStyles,
  type ComponentStyles,
} from './element/styles.js';
import { installLinkStylesRuntime } from './element/link-only-styles.js';
import { installInlineStylesRuntime } from './element/inline-styles.js';
import { installModuleStylesRuntime, setCssModuleLoaderForTests } from './element/module-styles.js';

installLinkStylesRuntime();
installInlineStylesRuntime();
installModuleStylesRuntime();

type GlobalName = 'window' | 'document';

interface ScriptMock {
  type: string;
  nonce: string;
  textContent: string;
}

function setGlobal(name: GlobalName, value: unknown): PropertyDescriptor | undefined {
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, {
    value,
    configurable: true,
    writable: true,
  });
  return previous;
}

function restoreGlobal(name: GlobalName, previous: PropertyDescriptor | undefined): void {
  if (previous) {
    Object.defineProperty(globalThis, name, previous);
  } else {
    Reflect.deleteProperty(globalThis, name);
  }
}

function assetModule(source: string): string {
  return `data:text/javascript,${encodeURIComponent(`export default ${source};`)}`;
}

function assetObjectModule(asset: unknown): string {
  return assetModule(JSON.stringify(asset));
}

function componentAsset(templates: Record<string, TemplateMeta>): ComponentAsset {
  const components = Object.keys(templates);
  return {
    type: 'webui-component-asset',
    version: 4,
    root: components[0],
    externalComponents: [],
    imports: components.map(tag => ({
      templates: { [tag]: templates[tag] },
      componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
    })),
    componentStyles: emptyComponentStyles(),
  };
}

function emptyComponentStyles(): ComponentStyles {
  return { version: 1, strategy: 'style', resources: {}, closures: {} };
}

describe('component asset helpers', () => {
  test('generated style metadata is a no-op without browser globals', () => {
    const previousWindow = setGlobal('window', undefined);
    const previousDocument = setGlobal('document', undefined);

    try {
      assert.equal(takeGeneratedComponentAssetStyles('server-card'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('loads compiler-generated style metadata beside the authored asset', async () => {
    const template: TemplateMeta = { v: 8, h: '<p>Generated</p>' };
    const asset = assetObjectModule(componentAsset({ 'generated-card': template }));
    let removed = false;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      getElementById(id: string) {
        if (id === 'webui-data') return null;
        assert.equal(id, 'webui-component-assets');
        return {
          textContent: JSON.stringify({
            'generated-card': ['/generated-card.css'],
          }),
          remove() {
            removed = true;
          },
        };
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'generated-card': { asset },
      });
      await assets.preload('generated-card').asset;

      assert.equal(removed, true);
      assert.deepEqual(window.__webui?.componentAssetStyles, {});
      assert.deepEqual(getTemplate('generated-card'), template);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('accepts a bundler-owned asset importer and invokes it once', async () => {
    const template: TemplateMeta = { v: 8, h: '<p>Bundled</p>' };
    let imports = 0;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'bundled-card': {
          asset: async () => {
            imports += 1;
            return {
              default: componentAsset({ 'bundled-card': template }),
            };
          },
        },
      });
      const first = assets.preload('bundled-card');
      const second = assets.preload('bundled-card');
      await Promise.all([first.asset, second.asset]);

      assert.equal(first, second);
      assert.equal(imports, 1);
      assert.deepEqual(getTemplate('bundled-card'), template);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('retries a rejected asset importer on the next preload', async () => {
    const template: TemplateMeta = { v: 8, h: '<p>Retry asset</p>' };
    let imports = 0;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'retry-asset-card': {
          asset: async () => {
            imports += 1;
            if (imports === 1) throw new Error('transient asset failure');
            return {
              default: componentAsset({ 'retry-asset-card': template }),
            };
          },
        },
      });
      const first = assets.preload('retry-asset-card');
      await assert.rejects(first.asset, /transient asset failure/);

      const second = assets.preload('retry-asset-card');
      assert.notEqual(second, first);
      await second.asset;

      assert.equal(imports, 2);
      assert.deepEqual(getTemplate('retry-asset-card'), template);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('retries a rejected authored module on the next preload', async () => {
    const template: TemplateMeta = { v: 8, h: '<p>Retry module</p>' };
    let moduleImports = 0;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'retry-module-card': {
          asset: assetObjectModule(componentAsset({ 'retry-module-card': template })),
          module: async () => {
            moduleImports += 1;
            if (moduleImports === 1) throw new Error('transient module failure');
          },
        },
      });
      const first = assets.preload('retry-module-card');
      await first.asset;
      assert.ok(first.module);
      await assert.rejects(first.module, /transient module failure/);

      const second = assets.preload('retry-module-card');
      assert.notEqual(second, first);
      await second.asset;
      assert.ok(second.module);
      await second.module;

      assert.equal(moduleImports, 2);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('enhanced asset styles install in closure order and deduplicate', async () => {
    class StyleElement {
      rel = '';
      href = '';
      textContent = '';
      private readonly attributes = new Map<string, string>();

      setAttribute(name: string, value: string): void {
        this.attributes.set(name, value);
      }

      getAttribute(name: string): string | null {
        return this.attributes.get(name) ?? null;
      }
    }

    const markers: StyleElement[] = [];
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      createElement() {
        return new StyleElement();
      },
      querySelectorAll() {
        return markers;
      },
      head: {
        children: markers,
        insertBefore(marker: StyleElement, before: StyleElement | null) {
          const index = before ? markers.indexOf(before) : -1;
          if (index === -1) markers.push(marker);
          else markers.splice(index, 0, marker);
          return marker;
        },
      },
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'asset-parent': {
          asset: assetObjectModule({
            ...componentAsset({
              'asset-parent': { v: 8, h: '<asset-child></asset-child>' },
              'asset-child': { v: 8, h: '<p>Child</p>' },
            }),
            version: 4,
            componentStyles: {
              version: 1,
              strategy: 'style',
              resources: {
                'asset-parent': { kind: 'style', css: '.parent{}' },
                'asset-child': { kind: 'style', css: '.child{}' },
              },
              closures: {
                'asset-parent': ['asset-parent', 'asset-child'],
                'asset-child': ['asset-child'],
              },
            },
          }),
        },
      });

      await assets.preload('asset-parent').asset;
      await installComponentStyles('asset-parent', document);
      await installComponentStyles('asset-parent', document);

      assert.deepEqual(
        markers.map(marker => marker.getAttribute('data-webui-resource')),
        ['asset-parent', 'asset-child'],
      );
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('validates the version boundary for componentStyles', () => {
    const asset = componentAsset({ 'version-card': { v: 8, h: '<p>Version</p>' } });
    validateAsset(asset);

    assert.throws(() => validateAsset({
      ...asset,
      version: 2,
    }), /Unsupported component asset version: 2/);

    assert.throws(() => validateAsset({
      ...asset,
      componentStyles: undefined,
    }), /Version 4 component assets require componentStyles/);

    assert.throws(() => validateAsset({
      ...asset,
      componentStyles: {
        version: 1,
        strategy: 'style',
        resources: {
          'version-card': { kind: 'link', css: '.wrong{}' } as never,
        },
        closures: {
          'version-card': ['version-card'],
        },
      },
    }), /Invalid component style resource/);
  });

  test('rejects invalid version 3 styles before registering templates', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'invalid-v3-card': {
          asset: assetObjectModule({
            ...componentAsset({
              'invalid-v3-card': { v: 8, h: '<p>Must not register</p>' },
            }),
            version: 4,
            componentStyles: {
              version: 1,
              strategy: 'style',
              resources: {
                'invalid-v3-card': { kind: 'link', css: '.wrong{}' } as never,
              },
              closures: {
                'invalid-v3-card': ['invalid-v3-card'],
              },
            },
          }),
        },
      });

      await assert.rejects(
        assets.preload('invalid-v3-card').asset,
        /Invalid component style resource/,
      );
      assert.equal(getTemplate('invalid-v3-card'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload registers templates and installs Module componentStyles with a nonce import map', async () => {
    const appended: ScriptMock[] = [];
    const template: TemplateMeta = { v: 8, h: '<p>Lazy</p>' };
    const previousWindow = setGlobal('window', { __webui: { nonce: 'abc123' } });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      adoptedStyleSheets: [] as CSSStyleSheet[],
      querySelectorAll() {
        return [];
      },
      createElement(tag: string) {
        assert.equal(tag, 'script');
        return { type: '', nonce: '', textContent: '' };
      },
      head: {
        children: [] as unknown[],
        appendChild(script: ScriptMock) {
          appended.push(script);
          return script;
        },
      },
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });
    setCssModuleLoaderForTests(() => Promise.resolve({ default: {} as CSSStyleSheet }));

    try {
      const assets = defineComponentAssets({
        'lazy-card': {
          asset: assetObjectModule({
            ...componentAsset({ 'lazy-card': template }),
            componentStyles: {
              version: 1,
              strategy: 'module',
              resources: {
                'lazy-card': { kind: 'module', specifier: 'lazy-card', css: 'body{}' },
              },
              closures: {
                'lazy-card': ['lazy-card'],
              },
            },
          }),
        },
      });
      await assets.preload('lazy-card').asset;
      await installComponentStyles('lazy-card', document);

      assert.equal(appended.length, 1);
      assert.equal(appended[0].type, 'importmap');
      assert.equal(appended[0].nonce, 'abc123');
      assert.equal(
        appended[0].textContent,
        '{"imports":{"lazy-card":"data:text/css,body%7B%7D"}}',
      );
      assert.deepEqual(getTemplate('lazy-card'), template);
    } finally {
      setCssModuleLoaderForTests();
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload rejects malformed Module componentStyles', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'invalid-style-card': {
          asset: assetObjectModule({
            ...componentAsset({
              'invalid-style-card': { v: 8, h: '<p>Invalid style</p>' },
            }),
            componentStyles: {
              version: 1,
              strategy: 'module',
              resources: {
                'invalid-style-card': { kind: 'module', specifier: 'invalid-style-card' },
              },
              closures: {
                'invalid-style-card': ['invalid-style-card'],
              },
            },
          }),
        },
      });

      await assert.rejects(
        assets.preload('invalid-style-card').asset,
        /Invalid component style resource/,
      );
      assert.equal(window.__webui?.templates, undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload embeds template functions without retaining the closure array', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'fn-card': {
          asset: assetModule(`{
            type: 'webui-component-asset',
            version: 4,
            root: 'fn-card',
            externalComponents: [],
            imports: [{
            componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
            templates: {
              'fn-card': {
                v: 8,
                h: '<!--wc:0--><!--/wc-->',
                b: [{ h: '<p>Fn</p>' }],
                c: [[[[0], ['ready']], 0, [0, 0]]]
              }
            }
            }],
            componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} }
          }`),
        },
      });

      await assets.preload('fn-card').asset;

      const template = getTemplate('fn-card');
      assert.deepEqual(template?.c?.[0][0][0], [0]);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload reuses in-flight work and starts module plus data', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      createElement() {
        return { type: '', nonce: '', textContent: '' };
      },
      head: {
        appendChild(script: ScriptMock) {
          return script;
        },
      },
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });
    let moduleCount = 0;
    let dataCount = 0;

    try {
      const assets = defineComponentAssets({
        'cached-card': {
          asset: assetObjectModule(componentAsset({ 'cached-card': { v: 8, h: '<p>Cached</p>' } })),
          module: async () => {
            moduleCount += 1;
          },
          data: async () => {
            dataCount += 1;
            return { title: 'Cached data' };
          },
        },
      });

      const first = assets.preload<{ title: string }>('cached-card');
      const second = assets.preload<{ title: string }>('cached-card');
      assert.equal(first, second);
      await first.asset;
      if (first.module) await first.module;
      const data = first.data ? await first.data : undefined;

      assert.equal(moduleCount, 1);
      assert.equal(dataCount, 1);
      assert.deepEqual(data, { title: 'Cached data' });
      assert.equal(getTemplate('cached-card')?.h, '<p>Cached</p>');
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest create applies data asynchronously by default', async () => {
    let applied: Record<string, unknown> | undefined;
    let resolveData!: (state: Record<string, unknown>) => void;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      createElement(tag: string) {
        if (tag === 'state-card') {
          return {
            setState(state: Record<string, unknown>) {
              applied = state;
            },
          };
        }
        return { type: '', nonce: '', textContent: '' };
      },
      head: {
        appendChild(script: ScriptMock) {
          return script;
        },
      },
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'state-card': {
          asset: assetObjectModule(componentAsset({ 'state-card': { v: 8, h: '<p>State</p>' } })),
          data: () => new Promise(resolve => {
            resolveData = resolve;
          }),
        },
      });

      const element = await assets.create('state-card');

      assert.ok(element);
      assert.equal(applied, undefined);
      resolveData({ title: 'Loaded state' });
      await Promise.resolve();
      assert.deepEqual(applied, { title: 'Loaded state' });
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest create can wait for data before returning', async () => {
    let applied: Record<string, unknown> | undefined;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      createElement(tag: string) {
        if (tag === 'blocking-card') {
          return {
            setState(state: Record<string, unknown>) {
              applied = state;
            },
          };
        }
        return { type: '', nonce: '', textContent: '' };
      },
      head: {
        appendChild(script: ScriptMock) {
          return script;
        },
      },
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'blocking-card': {
          asset: assetObjectModule(componentAsset({ 'blocking-card': { v: 8, h: '<p>State</p>' } })),
          data: async () => ({ title: 'Blocking state' }),
        },
      });

      const element = await assets.create('blocking-card', { awaitData: true });

      assert.ok(element);
      assert.deepEqual(applied, { title: 'Blocking state' });
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest create data timeout returns element and applies data later', async () => {
    let applied: Record<string, unknown> | undefined;
    let resolveData!: (state: Record<string, unknown>) => void;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      createElement(tag: string) {
        if (tag === 'timeout-card') {
          return {
            setState(state: Record<string, unknown>) {
              applied = state;
            },
          };
        }
        return { type: '', nonce: '', textContent: '' };
      },
      head: {
        appendChild(script: ScriptMock) {
          return script;
        },
      },
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'timeout-card': {
          asset: assetObjectModule(componentAsset({ 'timeout-card': { v: 8, h: '<p>State</p>' } })),
          data: () => new Promise(resolve => {
            resolveData = resolve;
          }),
        },
      });

      const element = await assets.create('timeout-card', {
        awaitData: true,
        dataTimeoutMs: 0,
      });

      assert.ok(element);
      assert.equal(applied, undefined);
      resolveData({ title: 'Late state' });
      await Promise.resolve();
      assert.deepEqual(applied, { title: 'Late state' });
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload imports the root graph when its root template is already registered', async () => {
    const previousWindow = setGlobal('window', {
      __webui: {
        styles: ['already-loaded'],
        templates: { 'already-loaded': { v: 8, h: '<p>Already loaded</p>' } },
      },
    });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      getElementById() {
        return null;
      },
    });

    try {
      const asset = JSON.stringify(componentAsset({
        'already-loaded': { v: 8, h: '<p>Already loaded</p>' },
      }));
      const assets = defineComponentAssets({
        'already-loaded': {
          asset: assetModule(
            `(globalThis.__componentAssetImportCount = (globalThis.__componentAssetImportCount ?? 0) + 1, ${asset})`,
          ),
        },
      });
      await assets.preload('already-loaded').asset;

      assert.equal(getTemplate('already-loaded')?.h, '<p>Already loaded</p>');
      assert.equal(
        (globalThis as typeof globalThis & { __componentAssetImportCount?: number })
          .__componentAssetImportCount,
        1,
      );
    } finally {
      Reflect.deleteProperty(globalThis, '__componentAssetImportCount');
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload rejects version 1 assets', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
    });

    try {
      const assets = defineComponentAssets({
        'legacy-card': {
          asset: assetObjectModule({
            type: 'webui-component-asset',
            version: 1,
            components: ['legacy-card'],
            templates: { 'legacy-card': { h: '<p>Legacy</p>' } },
          }),
        },
      });

      await assert.rejects(
        assets.preload('legacy-card').asset,
        /Unsupported component asset version: 1/,
      );
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload rejects an empty root graph', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
    });

    try {
      const assets = defineComponentAssets({
        'empty-card': {
          asset: assetObjectModule({
            type: 'webui-component-asset',
            version: 4,
            root: 'empty-card',
            externalComponents: [],
            imports: [],
            componentStyles: emptyComponentStyles(),
          }),
        },
      });

      await assert.rejects(
        assets.preload('empty-card').asset,
        /root <empty-card> has no imported payload or external prerequisite/,
      );
      assert.equal(getTemplate('empty-card'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload rejects assets of one graph that disagree on a resource', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    });

    try {
      const assets = defineComponentAssets({
        'graph-conflict-root': {
          asset: assetObjectModule({
            type: 'webui-component-asset',
            version: 4,
            root: 'graph-conflict-root',
            externalComponents: [],
            imports: [
              {
                componentStyles: {
                  version: 1,
                  strategy: 'style',
                  resources: {
                    'graph-conflict-style': { kind: 'style', css: '.child{}' },
                  },
                  closures: { 'graph-conflict-child': ['graph-conflict-style'] },
                },
                templates: { 'graph-conflict-child': { h: '<p>Child</p>' } },
              },
              {
                componentStyles: emptyComponentStyles(),
                templates: { 'graph-conflict-root': { h: '<p>Root</p>' } },
              },
            ],
            componentStyles: {
              version: 1,
              strategy: 'style',
              resources: {
                'graph-conflict-style': { kind: 'style', css: '.root{}' },
              },
              closures: { 'graph-conflict-root': ['graph-conflict-style'] },
            },
          }),
        },
      });

      await assert.rejects(
        assets.preload('graph-conflict-root').asset,
        /Conflicting component style resource "graph-conflict-style"/,
      );
      assert.equal(getTemplate('graph-conflict-root'), undefined);
      assert.equal(getTemplate('graph-conflict-child'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('manifest preload rejects a root without its template provider before registration', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
    });

    try {
      const assets = defineComponentAssets({
        'declared-card': {
          asset: assetObjectModule({
            type: 'webui-component-asset',
            version: 4,
            root: 'declared-card',
            externalComponents: [],
            imports: [{
              componentStyles: emptyComponentStyles(),
              templates: { 'undeclared-card': { h: '<p>Wrong</p>' } },
            }],
            componentStyles: emptyComponentStyles(),
          }),
        },
      });

      await assert.rejects(
        assets.preload('declared-card').asset,
        /root <declared-card> has no imported payload or external prerequisite/,
      );
      assert.equal(getTemplate('undeclared-card'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('obsolete template metadata leaves the whole template batch unregistered', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
    });

    try {
      const assets = defineComponentAssets({
        'condition-card': {
          asset: assetModule(`{
            type: 'webui-component-asset',
            version: 4,
            root: 'condition-card',
            externalComponents: [],
            imports: [{
            componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
            templates: {
              'condition-card': {
                v: 3,
                h: '<valid-child></valid-child>',
                c: [[[1, ['ready']], 0, [0, 0]]]
              }
            }
            }, {
              componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
              templates: { 'valid-child': { v: 8, h: '<p>Valid</p>' } }
            }],
            componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} }
          }`),
        },
      });

      await assert.rejects(
        assets.preload('condition-card').asset,
        /Unsupported template metadata version for <condition-card>/,
      );
      assert.equal(window.__webui?.templates, undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('asset conditions cannot reuse stale global closure arrays', async () => {
    const previousWindow = setGlobal('window', {
      __webui: {
        templateFns: {
          'stale-condition-card': [() => true],
        },
      },
    });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
    });

    try {
      const assets = defineComponentAssets({
        'stale-condition-card': {
          asset: assetObjectModule({
            type: 'webui-component-asset',
            version: 4,
            root: 'stale-condition-card',
            externalComponents: [],
            imports: [{
            componentStyles: emptyComponentStyles(),
            templates: {
              'stale-condition-card': {
                v: 3,
                h: '<!--wc:0--><!--/wc-->',
                b: [{ h: '<p>Ready</p>' }],
                c: JSON.parse(`[[[0,["ready"]],0,[0,0]]]`),
              },
            },
            }],
            componentStyles: emptyComponentStyles(),
          }),
        },
      });

      await assert.rejects(
        assets.preload('stale-condition-card').asset,
        /Unsupported template metadata version for <stale-condition-card>/,
      );
      assert.equal(window.__webui?.templates, undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('concurrent manifest tags validate a shared asset URL independently', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    });
    const sharedAssetUrl = assetObjectModule(componentAsset({
      'first-url-panel': { v: 8, h: '<p>First</p>' },
    }));

    try {
      const first = defineComponentAssets({
        'first-url-panel': { asset: sharedAssetUrl },
      });
      const second = defineComponentAssets({
        'second-url-panel': { asset: sharedAssetUrl },
      });
      const results = await Promise.allSettled([
        first.preload('first-url-panel').asset,
        second.preload('second-url-panel').asset,
      ]);

      assert.equal(results[0].status, 'fulfilled');
      assert.equal(results[1].status, 'rejected');
      if (results[1].status === 'rejected') {
        assert.match(
          String(results[1].reason),
          /expected <second-url-panel>.*exports <first-url-panel>/,
        );
      }
      assert.equal(getTemplate('second-url-panel'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('concurrent roots register one statically imported shared payload', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    });

    const shared = {
      componentStyles: emptyComponentStyles(),
      templates: { 'shared-detail': { v: 8, h: '<p>Shared</p>' } },
    };
    const rootModule = (root: string) => assetObjectModule({
      type: 'webui-component-asset',
      version: 4,
      root,
      externalComponents: [],
      imports: [shared, {
        componentStyles: emptyComponentStyles(),
        templates: { [root]: { v: 8, h: '<shared-detail></shared-detail>' } },
      }],
      componentStyles: emptyComponentStyles(),
    });

    try {
      const first = defineComponentAssets({
        'first-panel': { asset: rootModule('first-panel') },
      });
      const second = defineComponentAssets({
        'second-panel': { asset: rootModule('second-panel') },
      });

      await Promise.all([
        first.preload('first-panel').asset,
        second.preload('second-panel').asset,
      ]);

      assert.equal(getTemplate('shared-detail')?.h, '<p>Shared</p>');
      assert.equal(getTemplate('first-panel')?.h, '<shared-detail></shared-detail>');
      assert.equal(getTemplate('second-panel')?.h, '<shared-detail></shared-detail>');
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('generated asset facade preloads once and creates its root element', async () => {
    let createCount = 0;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
      createElement(tag: string) {
        createCount += 1;
        return { tagName: tag };
      },
    });

    try {
      const root = componentAsset({ 'generated-root': { v: 8, h: '<p>Generated</p>' } });
      const generated = defineComponentAsset(root);
      assert.equal(defineComponentAsset(root), generated);
      const first = generated.preload();
      const second = generated.preload();
      assert.equal(first, second);
      await first;

      const element = await generated.create();
      assert.equal(
        (element as unknown as { tagName: string }).tagName,
        'generated-root',
      );
      assert.equal(createCount, 1);
      assert.equal(getTemplate('generated-root')?.h, '<p>Generated</p>');

      const { preload, create } = generated;
      assert.equal(preload(), first, 'successful registration stays cached without a receiver');
      await create();
      assert.equal(createCount, 2, 'detached create uses the same registered graph');
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('generated asset registration is atomic and retries after rejection', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });
    let includeMissing = true;
    let registrations = 0;
    const asset = {
      ...componentAsset({
        'generated-retry-root': { v: 8, h: '<missing-generated-entry></missing-generated-entry>' },
      }),
      get externalComponents() {
        registrations += 1;
        return includeMissing
          ? ['missing-generated-entry']
          : [];
      },
    };

    try {
      const generated = defineComponentAsset(asset);
      const first = generated.preload();
      assert.equal(generated.preload(), first);
      await Promise.all([
        assert.rejects(first, /requires entry template <missing-generated-entry>/),
        assert.rejects(generated.create(), /requires entry template <missing-generated-entry>/),
      ]);
      assert.equal(registrations, 1, 'concurrent preload and create share the rejected attempt');
      assert.equal(getTemplate('generated-retry-root'), undefined);

      includeMissing = false;
      const retry = generated.preload();
      assert.notEqual(retry, first);
      assert.equal(generated.preload(), retry);
      await retry;
      assert.equal(generated.preload(), retry, 'rejection cleanup cannot clear the successful retry');
      assert.equal(registrations, 2, 'only one fresh registration follows rejection');
      assert.equal(
        getTemplate('generated-retry-root')?.h,
        '<missing-generated-entry></missing-generated-entry>',
      );
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('strict asset loader rejects missing style closure resources atomically', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      getElementById() {
        return null;
      },
      querySelector() {
        return null;
      },
    });
    const asset = {
      ...componentAsset({
        'generated-style-root': { v: 8, h: '<p>Generated styles</p>' },
      }),
      componentStyles: {
        version: 1,
        strategy: 'style',
        resources: {},
        closures: {
          'generated-style-root': ['missing-generated-style'],
        },
      },
    } as unknown as ComponentAsset;

    try {
      await assert.rejects(
        defineComponentAssets({
          'generated-style-root': { asset: assetObjectModule(asset) },
        }).preload('generated-style-root').asset,
        /references missing resource "missing-generated-style"/,
      );
      assert.equal(getTemplate('generated-style-root'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('generated asset rejects conflicting registered resources atomically', async () => {
    const document = {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    } as unknown as Document;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', document);
    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: {
        'generated-conflict-style': {
          kind: 'style',
          css: '.before{}',
        },
      },
      closures: {},
    }, document);
    const asset = {
      ...componentAsset({
        'generated-conflict-root': { v: 8, h: '<p>Generated conflict</p>' },
      }),
      componentStyles: {
        version: 1,
        strategy: 'style',
        resources: {
          'generated-conflict-style': {
            kind: 'style',
            css: '.after{}',
          },
        },
        closures: {
          'generated-conflict-root': ['generated-conflict-style'],
        },
      },
    } as unknown as ComponentAsset;

    try {
      await assert.rejects(
        defineComponentAsset(asset).preload(),
        /Conflicting component style resource "generated-conflict-style"/,
      );
      assert.equal(getTemplate('generated-conflict-root'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('generated imports check live style conflicts even for registered templates', async () => {
    const previousWindow = setGlobal('window', {
      __webui: { templates: { 'existing-import': { v: 8, h: '<p>Existing</p>' } } },
    });
    const previousDocument = setGlobal('document', {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      querySelector() { return null; },
    });
    try {
      registerComponentStyles({
        version: 1, strategy: 'style',
        resources: { 'existing-import': { kind: 'style', css: '.before{}' } },
        closures: {},
      }, document);
      const asset = componentAsset({
        'new-generation-root': { v: 8, h: '<existing-import></existing-import>' },
        'existing-import': { v: 8, h: '<p>New generation</p>' },
      });
      asset.imports[1].componentStyles = {
        version: 1, strategy: 'style',
        resources: { 'existing-import': { kind: 'style', css: '.after{}' } },
        closures: { 'existing-import': ['existing-import'] },
      };
      await assert.rejects(
        defineComponentAsset(asset).preload(),
        /Conflicting component style resource "existing-import"/,
      );
      assert.equal(getTemplate('new-generation-root'), undefined);
      assert.equal(getTemplate('existing-import')?.h, '<p>Existing</p>');
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('strict roots reject duplicate imported or external providers', () => {
    const asset = componentAsset({ 'duplicate-root': { v: 8, h: '<p>Root</p>' } });
    assert.throws(() => validateAsset({
      ...asset, imports: [asset.imports[0], asset.imports[0]],
    }), /more than one import or external prerequisite/);
    assert.throws(() => validateAsset({
      ...asset, externalComponents: ['duplicate-root'],
    }), /more than one import or external prerequisite/);
    assert.throws(() => validateAsset({
      ...asset,
      imports: [{
        componentStyles: emptyComponentStyles(),
        templates: { 'duplicate-root': { h: '' }, 'another-root': { h: '' } },
      }],
    }), /exactly one template/);
  });

  test('accepts deferred closures with an exact external resource', async () => {
    const document = {
      nodeType: 9,
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    } as unknown as Document;
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', document);

    try {
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: {
          'entry-bundle': {
            kind: 'style',
            css: '.entry{}',
            members: ['entry-card', 'shared-card'],
          },
        },
        closures: {
          'index.html': ['entry-bundle'],
        },
      }, document);
      const incomplete = {
        ...componentAsset({ 'incomplete-lazy-card': { v: 8, h: '<entry-card></entry-card>' } }),
        componentStyles: {
          version: 1,
          strategy: 'style',
          resources: {
            'incomplete-lazy-card': { kind: 'style', css: '.lazy{}' },
          },
          closures: {
            'incomplete-lazy-card': ['incomplete-lazy-card', 'entry-card'],
          },
        },
      };
      const incompleteAssets = defineComponentAssets({
        'incomplete-lazy-card': { asset: assetObjectModule(incomplete) },
      });
      await assert.rejects(
        incompleteAssets.preload('incomplete-lazy-card').asset,
        /references missing resource "entry-card"/,
      );

      const asset = {
        ...componentAsset({ 'lazy-card': { v: 8, h: '<entry-card></entry-card>' } }),
        componentStyles: {
          version: 1,
          strategy: 'style',
          resources: {
            'lazy-card': { kind: 'style', css: '.lazy{}' },
            'entry-card': { kind: 'style', css: '.entry{}' },
          },
          closures: {
            'lazy-card': ['lazy-card', 'entry-card'],
          },
        },
      };
      const assets = defineComponentAssets({
        'lazy-card': { asset: assetObjectModule(asset) },
      });

      await assets.preload('lazy-card').asset;

      assert.equal(getTemplate('lazy-card')?.h, '<entry-card></entry-card>');
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });

  test('missing entry prerequisites fail before root registration', async () => {
    const previousWindow = setGlobal('window', { __webui: {} });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      querySelector() {
        return null;
      },
    });
    const root = {
      ...componentAsset({ 'external-root': { v: 8, h: '<entry-owned></entry-owned>' } }),
      externalComponents: ['entry-owned'],
    };

    try {
      const assets = defineComponentAssets({
        'external-root': { asset: assetObjectModule(root) },
      });

      await assert.rejects(
        assets.preload('external-root').asset,
        /requires entry template <entry-owned>/,
      );
      assert.equal(getTemplate('external-root'), undefined);
    } finally {
      restoreGlobal('window', previousWindow);
      restoreGlobal('document', previousDocument);
    }
  });
});
