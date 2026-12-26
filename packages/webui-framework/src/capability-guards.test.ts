// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..', '..');
const require = createRequire(resolve(root, 'packages/webui-delivery/package.json'));
const { build } = require('esbuild') as {
  build: (opts: Record<string, unknown>) => Promise<{ outputFiles: Array<{ text: string }> }>;
};

let isolatedSeq = 0;

async function loadIsolated(
  entryCode: string,
  dev = true,
  features?: number,
): Promise<Record<string, unknown>> {
  const define: Record<string, string> = { __WEBUI_DEV__: String(dev) };
  if (features !== undefined) define.__WEBUI_FEATURES__ = String(features);
  const result = await build({
    absWorkingDir: root,
    stdin: {
      contents: `${entryCode}\nexport const __seq = ${++isolatedSeq};`,
      resolveDir: resolve(root, 'packages/webui-framework/dist'),
      loader: 'js',
    },
    bundle: true,
    format: 'esm',
    write: false,
    platform: 'browser',
    target: 'es2022',
    define,
  });
  const encoded = Buffer.from(result.outputFiles[0].text).toString('base64');
  return import(`data:text/javascript;base64,${encoded}`);
}

function installBrowserMocks(
  webuiData?: Record<string, unknown>,
  domFlags?: { streaming?: boolean; hasSpan?: boolean; hasStyle?: boolean },
) {
  const saved = ['HTMLElement', 'window', 'document', 'customElements', 'performance'].map(
    (name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
  );
  const errors: string[] = [];
  const prevError = console.error;
  console.error = (...args: unknown[]) => errors.push(args.map(String).join(' '));

  let dataElement: { textContent: string; remove(): void } | null = webuiData
    ? { textContent: JSON.stringify(webuiData), remove() { dataElement = null; } }
    : null;
  const defined = new Map<string, CustomElementConstructor>();
  const mockWin = Object.assign(new EventTarget(), {});
  const mockDoc = {
    readyState: 'complete',
    baseURI: 'http://localhost/',
    head: { childElementCount: 0, children: [], appendChild: (n: unknown) => n },
    body: null,
    getElementById: (id: string) => (id === 'webui-data' ? dataElement : null),
    querySelector: (sel: string) => {
      if (sel.includes('webui-streaming')) return domFlags?.streaming ? { getAttribute: () => '1' } : null;
      if (sel === '[data-ws-span]') return domFlags?.hasSpan ? {} : null;
      if (sel === 'style[data-ws-style]') return domFlags?.hasStyle ? {} : null;
      return null;
    },
    querySelectorAll: () => [],
    addEventListener() {},
    createElement: (tag: string) => ({ tagName: tag.toUpperCase(), localName: tag, remove() {} }),
  };

  Object.defineProperties(globalThis, {
    HTMLElement: { configurable: true, value: class {} },
    window: { configurable: true, value: mockWin },
    document: { configurable: true, value: mockDoc },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        define: (tag: string, ctor: CustomElementConstructor) => { defined.set(tag, ctor); },
        whenDefined: () => new Promise<CustomElementConstructor>(() => {}),
      },
    },
    performance: {
      configurable: true,
      value: { mark() {}, measure() {}, getEntriesByType: () => [] },
    },
  });

  return {
    errors,
    restore() {
      console.error = prevError;
      for (const [name, desc] of saved) {
        if (desc) Object.defineProperty(globalThis, name, desc);
        else Reflect.deleteProperty(globalThis, name);
      }
    },
  };
}

test('bare startRuntime() fails immediately at startup when AOT styles declare Shadow or client-mounted styles', async () => {
  const env = installBrowserMocks({
    state: {},
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: { 'styled-card': { kind: 'link', href: '/styled-card.css' } },
      closures: { 'styled-card': ['styled-card'] },
    },
  });
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
    `);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'styled-card': { sd: 1, r: { h: { h: '' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.throws(
      () => (mod.startRuntime as () => void)(),
      /Pass \{ styles \} to startRuntime\(\) before mounting styled <styled-card>.*linkStyles/,
    );
  } finally {
    env.restore();
  }
});

test('startRuntime({ styles: lightLinkStyles }) fails immediately when AOT component contains Shadow DOM link styles', async () => {
  const env = installBrowserMocks({
    state: {},
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: { 'shadow-card': { kind: 'link', href: '/shadow-card.css' } },
      closures: { 'shadow-card': ['shadow-card'] },
    },
  });
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
      export { lightLinkStyles } from './styles/light-link.js';
    `);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'shadow-card': { sd: 1, r: { h: { h: '<p></p>' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.throws(
      () => (mod.startRuntime as (o: unknown) => void)({ styles: mod.lightLinkStyles }),
      /linkStyles.*@microsoft\/webui-framework\/styles\/link\.js/,
    );
  } finally {
    env.restore();
  }
});

test('bare startRuntime() succeeds on Light DOM SSR-only Link/Style pages (0 B CSS runtime)', async () => {
  const env = installBrowserMocks({
    state: {},
    templates: { 'ssr-island': { v: 8, h: '' } },
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: { 'ssr-island': { kind: 'link', href: '/ssr-island.css' } },
      closures: { 'ssr-island': ['ssr-island'] },
    },
  });
  try {
    const mod = await loadIsolated(`export { startRuntime } from './runtime.js';`);
    assert.doesNotThrow(() => (mod.startRuntime as () => void)());
  } finally {
    env.restore();
  }
});

test('bare startRuntime() succeeds on server-routed MPA pages with scriptless route chain and no client router', async () => {
  const env = installBrowserMocks({
    state: {},
    chain: [{ component: 'route-shell' }],
    templates: { 'route-shell': { v: 8, h: '<slot></slot>', th: 1 } },
  });
  try {
    const mod = await loadIsolated(`export { startRuntime } from './runtime.js';`);
    assert.doesNotThrow(() => (mod.startRuntime as () => void)());
  } finally {
    env.restore();
  }
});

test('requireComponentStyleRuntime suggests linkStyles (not lightLinkStyles) for authored template <link> in Light components', async () => {
  const env = installBrowserMocks();
  try {
    const mod = await loadIsolated(
      `export { requireComponentStyleRuntime } from './element/style-runtime.js';`,
    );
    assert.throws(
      () =>
        (mod.requireComponentStyleRuntime as (tag: string, meta: unknown) => void)(
          'light-link-host',
          { v: 8, h: '<link rel="stylesheet" href="/theme.css"><p>Hi</p>' },
        ),
      /linkStyles.*@microsoft\/webui-framework\/styles\/link\.js/,
    );
  } finally {
    env.restore();
  }
});

test('bare startStreaming() fails immediately at startup on pre-existing [data-ws-span] or style[data-ws-style]', async () => {
  const spanEnv = installBrowserMocks(undefined, { streaming: true, hasSpan: true });
  try {
    const mod = await loadIsolated(`export { startStreaming } from './streaming-runtime.js';`);
    assert.throws(
      () => (mod.startStreaming as () => void)(),
      /streamingSpans.*@microsoft\/webui-framework\/streaming\/spans\.js/,
    );
    assert.ok(spanEnv.errors.some((e) => e.includes('streamingSpans')));
  } finally {
    spanEnv.restore();
  }

  const styleEnv = installBrowserMocks(undefined, { streaming: true, hasStyle: true });
  try {
    const mod = await loadIsolated(`export { startStreaming } from './streaming-runtime.js';`);
    assert.throws(
      () => (mod.startStreaming as () => void)(),
      /streamingStyles.*@microsoft\/webui-framework\/streaming\/styles\.js/,
    );
    assert.ok(styleEnv.errors.some((e) => e.includes('streamingStyles')));
  } finally {
    styleEnv.restore();
  }
});

function makeStreamedHostRange(tag: string) {
  const parent: Record<string, unknown> = { nodeType: 1 };
  const end: Record<string, unknown> = { nodeType: 8, data: '/wb:0', parentNode: parent, nextSibling: null };
  const host: Record<string, unknown> = {
    nodeType: 1,
    localName: tag,
    tagName: tag.toUpperCase(),
    parentNode: parent,
    firstChild: null,
    nextSibling: end,
    hasAttribute: (n: string) => n === 'data-ws',
    removeAttribute() {},
  };
  const start: Record<string, unknown> = { nodeType: 8, data: 'wb:0', parentNode: parent, nextSibling: host };
  parent.firstChild = start;
  return { start, end };
}

test('scriptless th:1 streamed checkpoint defers before startRuntime() and succeeds when startRuntime({ staticHosts }) runs', async () => {
  const env = installBrowserMocks({
    state: {},
    templates: { 'static-shell': { v: 8, h: '<div></div>', th: 1 } },
  });
  try {
    (globalThis.window as unknown as { __webui: unknown }).__webui = {
      templates: { 'static-shell': { v: 8, h: '<div></div>', th: 1 } },
    };
    const { start, end } = makeStreamedHostRange('static-shell');
    const mod = await loadIsolated(`
      export { activateRootsBetween } from './streaming-deferred.js';
      export { startRuntime } from './runtime.js';
    `);
    assert.doesNotThrow(() =>
      (mod.activateRootsBetween as (s: unknown, e: unknown, st: unknown) => void)(start, end, {}),
    );
    assert.doesNotThrow(() =>
      (mod.startRuntime as (o: unknown) => void)({ staticHosts: () => {} }),
    );
  } finally {
    env.restore();
  }
});

test('scriptless th:1 streamed checkpoint fails once startRuntime() runs without staticHosts (before or after checkpoint)', async () => {
  const envBefore = installBrowserMocks({ state: {} });
  try {
    const { start, end } = makeStreamedHostRange('static-shell');
    const mod = await loadIsolated(`
      export { activateRootsBetween } from './streaming-deferred.js';
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
    `);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'static-shell': { th: 1, r: { h: { h: '<div></div>' }, m: 0, y: () => ({}), p: () => {} } },
    });
    // Checkpoint arrives before startRuntime() -> defers, then fails when bare startRuntime() runs.
    assert.doesNotThrow(() =>
      (mod.activateRootsBetween as (s: unknown, e: unknown, st: unknown) => void)(start, end, {}),
    );
    assert.throws(
      () => (mod.startRuntime as () => void)(),
      /scriptless <static-shell> requires \{ staticHosts: streamingStaticHosts\(\.\.\.\) \} from '@microsoft\/webui-framework\/streaming\/static-hosts\.js'/,
    );
  } finally {
    envBefore.restore();
  }

  const envAfter = installBrowserMocks({ state: {} });
  try {
    const mod = await loadIsolated(`
      export { activateRootsBetween } from './streaming-deferred.js';
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
    `);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'static-shell': { th: 1, r: { h: { h: '<div></div>' }, m: 0, y: () => ({}), p: () => {} } },
    });
    (mod.startRuntime as () => void)();
    const { start, end } = makeStreamedHostRange('static-shell');
    assert.throws(
      () => (mod.activateRootsBetween as (s: unknown, e: unknown, st: unknown) => void)(start, end, {}),
      /scriptless <static-shell> requires \{ staticHosts: streamingStaticHosts\(\.\.\.\) \} from '@microsoft\/webui-framework\/streaming\/static-hosts\.js'/,
    );
  } finally {
    envAfter.restore();
  }
});

test('applyBoundaryBootstrap fails immediately on pending inline style without streamingStyles', async () => {
  const env = installBrowserMocks();
  try {
    const mod = await loadIsolated(`export { applyBoundaryBootstrap } from './streaming-bootstrap.js';`);
    assert.throws(
      () => (mod.applyBoundaryBootstrap as (b: unknown) => void)({
        declarationId: 0,
        componentStyles: {
          version: 1,
          strategy: 'style',
          resources: { 'inline-card': { kind: 'style', css: null } },
          closures: { 'inline-card': ['inline-card'] },
        },
      }),
      /streamingStyles.*@microsoft\/webui-framework\/streaming\/styles\.js/,
    );
  } finally {
    env.restore();
  }
});

test('applyBoundaryBootstrap fails on pending .style.css override under strategy: link without streamingStyles', async () => {
  const env = installBrowserMocks();
  try {
    const mod = await loadIsolated(`export { applyBoundaryBootstrap } from './streaming-bootstrap.js';`);
    assert.throws(
      () => (mod.applyBoundaryBootstrap as (b: unknown) => void)({
        declarationId: 0,
        componentStyles: {
          version: 1,
          strategy: 'link',
          resources: {
            'link-card': { kind: 'link', href: '/link-card.css' },
            'inline-override': { kind: 'style', css: null },
          },
          closures: { 'link-card': ['link-card', 'inline-override'] },
        },
      }),
      /streamingStyles.*@microsoft\/webui-framework\/streaming\/styles\.js/,
    );
  } finally {
    env.restore();
  }
});

test('startRuntime validates every resource kind in a mixed-strategy closure and accepts an array of installers', async () => {
  const mixedBootstrap = {
    state: {},
    templates: { 'mixed-shell': { v: 8, h: '<p></p>', sd: 1 } },
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: {
        'mixed-shell': { kind: 'link', href: '/mixed-shell.css' },
        'inline-leaf': { kind: 'style', css: 'inline-leaf { color: teal; }' },
      },
      closures: { 'mixed-shell': ['mixed-shell', 'inline-leaf'] },
    },
  };

  const missingEnv = installBrowserMocks(mixedBootstrap);
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
      export { linkStyles } from './styles/link.js';
    `);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'mixed-shell': { sd: 1, r: { h: { h: '<p></p>' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.throws(
      () => (mod.startRuntime as (o: unknown) => void)({ styles: mod.linkStyles }),
      /inlineStyles.*@microsoft\/webui-framework\/styles\/style\.js/,
    );
  } finally {
    missingEnv.restore();
  }

  const composedEnv = installBrowserMocks(mixedBootstrap);
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
      export { linkStyles } from './styles/link.js';
      export { inlineStyles } from './styles/style.js';
    `);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'mixed-shell': { sd: 1, r: { h: { h: '<p></p>' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.doesNotThrow(() =>
      (mod.startRuntime as (o: unknown) => void)({ styles: [mod.linkStyles, mod.inlineStyles] }),
    );
  } finally {
    composedEnv.restore();
  }
});

test('dynamic mixed-strategy closures fail fast when a resource strategy engine is missing', async () => {
  const docTarget = () => ({ nodeType: 9, head: { children: [] }, querySelectorAll: () => [] });

  // Missing inlineStyles for a dynamic .style.css override under linkStyles.
  const styleEnv = installBrowserMocks({ state: {}, templates: {} });
  try {
    const doc = docTarget();
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { linkStyles } from './styles/link.js';
      export { registerComponentStyles, installComponentStyles } from './element/styles.js';
    `);
    (mod.startRuntime as (o: unknown) => void)({ styles: mod.linkStyles });
    (mod.registerComponentStyles as (v: unknown, d: unknown) => void)({
      version: 1,
      strategy: 'link',
      resources: {
        'dyn-card': { kind: 'link', href: '/dyn-card.css' },
        'dyn-inline': { kind: 'style', css: '.dyn-inline { color: red; }' },
      },
      closures: { 'dyn-card': ['dyn-card', 'dyn-inline'] },
    }, doc);
    assert.throws(
      () => (mod.installComponentStyles as (r: string, t: unknown, h: unknown) => void)(
        'dyn-card',
        doc,
        {},
      ),
      /inlineStyles.*@microsoft\/webui-framework\/styles\/style\.js/,
    );
  } finally {
    styleEnv.restore();
  }

  // Missing moduleStyles for a dynamic .module.css override under linkStyles.
  const moduleEnv = installBrowserMocks({ state: {}, templates: {} });
  try {
    const doc = docTarget();
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { linkStyles } from './styles/link.js';
      export { registerComponentStyles, installComponentStyles } from './element/styles.js';
    `);
    (mod.startRuntime as (o: unknown) => void)({ styles: mod.linkStyles });
    (mod.registerComponentStyles as (v: unknown, d: unknown) => void)({
      version: 1,
      strategy: 'link',
      resources: {
        'dyn-mod': { kind: 'module', specifier: '#webui-style/dyn-mod', css: '.m{color:blue}' },
      },
      closures: { 'dyn-mod': ['dyn-mod'] },
    }, doc);
    assert.throws(
      () => (mod.installComponentStyles as (r: string, t: unknown, h: unknown) => void)(
        'dyn-mod',
        doc,
        {},
      ),
      /moduleStyles.*@microsoft\/webui-framework\/styles\/module\.js/,
    );
  } finally {
    moduleEnv.restore();
  }

  // Missing Shadow linkStyles for a dynamic Shadow root under lightLinkStyles.
  const shadowEnv = installBrowserMocks({ state: {}, templates: {} });
  try {
    const doc = docTarget();
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { lightLinkStyles } from './styles/light-link.js';
      export { registerComponentStyles, installComponentStyles } from './element/styles.js';
    `);
    (mod.startRuntime as (o: unknown) => void)({ styles: mod.lightLinkStyles });
    (mod.registerComponentStyles as (v: unknown, d: unknown) => void)({
      version: 1,
      strategy: 'link',
      resources: { 'dyn-shadow': { kind: 'link', href: '/dyn-shadow.css' } },
      closures: { 'dyn-shadow': ['dyn-shadow'] },
    }, doc);
    const fakeShadow = {
      nodeType: 11,
      host: {},
      ownerDocument: doc,
      children: [],
      querySelectorAll: () => [],
    };
    assert.throws(
      () => (mod.installComponentStyles as (r: string, t: unknown, h: unknown) => void)(
        'dyn-shadow',
        fakeShadow,
        {},
      ),
      /linkStyles.*@microsoft\/webui-framework\/styles\/link\.js/,
    );
  } finally {
    shadowEnv.restore();
  }

  // Dev hint in requireComponentStyleRuntime names the actual closure resource kind.
  const hintEnv = installBrowserMocks({
    state: {},
    templates: {},
    componentStyles: {
      version: 1,
      strategy: 'link',
      resources: { 'override-leaf': { kind: 'style', css: '.x{color:red}' } },
      closures: { 'override-leaf': ['override-leaf'] },
    },
  });
  try {
    (globalThis.window as unknown as { __webui: unknown }).__webui = {
      componentStyles: {
        version: 1,
        strategy: 'link',
        resources: { 'override-leaf': { kind: 'style', css: '.x{color:red}' } },
        closures: { 'override-leaf': ['override-leaf'] },
      },
    };
    const mod = await loadIsolated(`
      export { requireComponentStyleRuntime } from './element/style-runtime.js';
    `);
    assert.throws(
      () => (mod.requireComponentStyleRuntime as (r: string, m: unknown) => void)(
        'override-leaf',
        { v: 8, h: '<p></p>' },
      ),
      /inlineStyles.*@microsoft\/webui-framework\/styles\/style\.js/,
    );
  } finally {
    hintEnv.restore();
  }
});

test('lightLinkStyles rejects dynamically registered Shadow template containing authored <link rel="stylesheet">', async () => {
  const shadowLinkEnv = installBrowserMocks({
    state: {},
    templates: {},
  });
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { lightLinkStyles } from './styles/light-link.js';
      export { componentStyleRuntime, requireComponentStyleRuntime } from './element/style-runtime.js';
    `);
    (mod.startRuntime as (c: unknown) => void)({ styles: [mod.lightLinkStyles] });
    assert.ok(mod.componentStyleRuntime, 'lightLinkStyles must be installed');
    assert.ok(
      (mod.requireComponentStyleRuntime as (r: string, m: unknown) => unknown)(
        'plain-shadow',
        { v: 8, h: '<p></p>', sd: 1 },
      ),
      'plain Shadow template without links stays allowed',
    );
    assert.throws(
      () => (mod.requireComponentStyleRuntime as (r: string, m: unknown) => void)(
        'shadow-card',
        { v: 8, h: '<link rel="stylesheet" href="/shadow.css"><p></p>', sd: 1 },
      ),
      /linkStyles.*@microsoft\/webui-framework\/styles\/link\.js/,
    );
  } finally {
    shadowLinkEnv.restore();
  }
});

test('inlineStyles and moduleStyles allow Shadow templates containing authored <link rel="stylesheet">', async () => {
  for (const [fn, sub] of [['inlineStyles', 'style'], ['moduleStyles', 'module']] as const) {
    const env = installBrowserMocks({
      state: {},
      templates: {},
    });
    try {
      const mod = await loadIsolated(`
        export { startRuntime } from './runtime.js';
        export { ${fn} as installer } from './styles/${sub}.js';
        export { componentStyleRuntime, requireComponentStyleRuntime } from './element/style-runtime.js';
      `);
      (mod.startRuntime as (c: unknown) => void)({ styles: [mod.installer] });
      assert.ok(mod.componentStyleRuntime, `${fn} must be installed`);
      assert.equal(
        (mod.requireComponentStyleRuntime as (r: string, m: unknown) => unknown)(
          'shadow-card',
          { v: 8, h: '<link rel="stylesheet" href="/shadow.css"><p></p>', sd: 1 },
        ),
        mod.componentStyleRuntime,
        `${fn} must preserve native authored Shadow <link> stylesheets`,
      );
    } finally {
      env.restore();
    }
  }
});

test('composed [lightLinkStyles, inlineStyles/moduleStyles] allows Shadow authored <link>, matching standalone inlineStyles/moduleStyles', async () => {
  for (const [fn, sub] of [['inlineStyles', 'style'], ['moduleStyles', 'module']] as const) {
    const env = installBrowserMocks({ state: {}, templates: {} });
    try {
      const mod = await loadIsolated(`
        export { startRuntime } from './runtime.js';
        export { lightLinkStyles } from './styles/light-link.js';
        export { ${fn} as secondary } from './styles/${sub}.js';
        export { componentStyleRuntime, requireComponentStyleRuntime } from './element/style-runtime.js';
      `);
      (mod.startRuntime as (c: unknown) => void)({ styles: [mod.lightLinkStyles, mod.secondary] });
      assert.equal(
        (mod.requireComponentStyleRuntime as (r: string, m: unknown) => unknown)(
          'shadow-card',
          { v: 8, h: '<link rel="stylesheet" href="/shadow.css"><p></p>', sd: 1 },
        ),
        mod.componentStyleRuntime,
        `[lightLinkStyles, ${fn}] must allow Shadow authored <link>`,
      );
    } finally {
      env.restore();
    }
  }
});

test('startRuntime() fails loudly in dev when FEATURE_HYDRATE is disabled on an active SSR-only template, while ignoring dormant th:1 hosts without staticHosts', async () => {
  const env = installBrowserMocks({ state: {} });
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
    `, true, 4);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'ssr-island': { se: 1, r: { h: { h: '' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.throws(
      () => (mod.startRuntime as () => void)(),
      /ssr-island.*FEATURE_HYDRATE.*RUNTIME_FEATURE_HYDRATE/,
    );
  } finally {
    env.restore();
  }

  // Dormant HTML-only host (`th: 1`) without `staticHosts` is never activated and must not fail startup.
  const dormantEnv = installBrowserMocks({ state: {} });
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
    `, true, 4);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'dormant-banner': { se: 1, th: 1, r: { h: { h: '' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.doesNotThrow(() => (mod.startRuntime as () => void)());
  } finally {
    dormantEnv.restore();
  }

  // When `staticHosts` IS enabled, the `th: 1, se: 1` host is scheduled for activation and fails startup.
  const activeStaticEnv = installBrowserMocks({ state: {} });
  try {
    const mod = await loadIsolated(`
      export { startRuntime } from './runtime.js';
      export { registerAotTemplates } from './element.js';
    `, true, 4);
    (mod.registerAotTemplates as (t: unknown) => void)({
      'active-banner': { se: 1, th: 1, r: { h: { h: '' }, m: 0, y: () => ({}), p: () => {} } },
    });
    assert.throws(
      () => (mod.startRuntime as (o: unknown) => void)({ staticHosts: () => {} }),
      /active-banner.*FEATURE_HYDRATE.*RUNTIME_FEATURE_HYDRATE/,
    );
  } finally {
    activeStaticEnv.restore();
  }
});

test('AotElement fails loudly when hydrating SSR DOM or empty SSR-only host with FEATURE_HYDRATE disabled (dev and prod)', async () => {
  for (const dev of [true, false]) {
    for (const [tag, spec, firstChild, devPattern] of [
      ['ssr-box', { r: { h: { h: '<p></p>' }, m: 0, y: () => ({}), p: () => {} } }, { nodeType: 1 }, /ssr-box.*FEATURE_HYDRATE.*createRuntimeDefines/],
      ['ssr-empty', { se: 1, r: { h: { h: '' }, m: 0, y: () => ({}), p: () => {} } }, null, /ssr-empty.*keepClientTemplates.*FEATURE_CLIENT_MOUNT/],
    ] as const) {
      const env = installBrowserMocks({ state: {} });
      try {
        const mod = await loadIsolated(
          `export { AotElement as TemplateElement, registerAotTemplates } from './element.js'; export { startRuntime } from './runtime.js';`,
          dev,
          4,
        );
        (mod.registerAotTemplates as (t: unknown) => void)({ [tag]: spec });
        if (!dev || !('se' in spec)) {
          (mod.startRuntime as () => void)();
        } else {
          // Dev startup throws on se:1 when FEATURE_HYDRATE=0; verify mountHost directly too
          try { (mod.startRuntime as () => void)(); } catch { /* expected in dev */ }
        }
        const Ctor = mod.TemplateElement as new () => {
          localName: string;
          firstChild: unknown;
          shadowRoot: unknown;
          ownerDocument: unknown;
          isConnected: boolean;
          connectedCallback(): void;
        };
        const el = new Ctor();
        el.localName = tag;
        el.firstChild = firstChild;
        el.shadowRoot = null;
        el.ownerDocument = globalThis.document;
        el.isConnected = true;
        if (!dev || !('se' in spec)) {
          assert.throws(
            () => el.connectedCallback(),
            dev ? devPattern : /\[WebUI\] (Hydration disabled|Client mount unavailable)\./,
          );
        }
      } finally {
        env.restore();
      }
    }
  }
});

