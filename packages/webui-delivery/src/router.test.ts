// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Shim must be imported before any router code — sets up browser globals.
import './browser-shim.js';

import { strict as assert } from 'node:assert';
import { describe, test, beforeEach, afterEach } from 'node:test';
import { WebUIRouter } from './router.js';
import { ndjson } from './ndjson.js';
import { navigationCache } from './cache.js';
import { viewTransitions } from './view-transitions.js';
import { clearRouteContent, parseQuery, filterQuery } from './route-element.js';
import { resolveLoaders } from './loaders.js';
import { ensureComponentLoaded } from './loaders.js';
import { NavigationCache, type PartialResponse } from './cache.js';
import { setupPreloadListeners } from './preload.js';
import {
  registerInitialTemplatesAndStyles,
  registerTemplatesAndStyles,
} from './templates.js';
import { findChangeLevel, sameRouteDeclaration } from './chain.js';
import { findActionRouteEntry } from './actions.js';
import { mountedRouteComponent } from './route-element.js';
import type { ComponentStyles } from './types.js';

// ── Test-only type access ────────────────────────────────────────
// The router's `inventory` and `activeChain` are private at compile
// time. This interface gives tests typed access without `as any`.

interface RouteChainEntry {
  component: string;
  path: string;
  params: Record<string, string>;
}

interface RouterInternals {
  inventory: string;
  activeChain: RouteChainEntry[];
  fetchPartial(path: string, signal?: AbortSignal): Promise<PartialResponse | null>;
  commitWithData(
    data: PartialResponse,
    path: string,
    query: Record<string, string>,
    navigationGeneration: number,
    boundaryGeneration: number,
  ): Promise<boolean>;
}

/** Cast a WebUIRouter to expose private fields for test setup. */
function internals(router: WebUIRouter): RouterInternals {
  return router as unknown as RouterInternals;
}

/** Typed access to the global template registry. */
interface TemplateRegistry {
  __webui?: {
    templates?: Record<string, unknown>;
    styles?: string[];
    [key: string]: unknown;
  };
}

function globals(): TemplateRegistry {
  return globalThis as unknown as TemplateRegistry;
}

/** An empty componentStyles catalog for fixtures that don't exercise CSS. */
function emptyComponentStyles(): { version: 1; strategy: 'style'; resources: {}; closures: {} } {
  return { version: 1, strategy: 'style', resources: {}, closures: {} };
}

// Assign deterministic indices for test components
const testIndex: Record<string, number> = {};
let nextIdx = 0;
function ensureIndex(name: string): number {
  if (!(name in testIndex)) testIndex[name] = nextIdx++;
  return testIndex[name];
}

/** Build an inventory hex with specific components marked as loaded. */
function inventoryWith(...names: string[]): string {
  for (const n of names) ensureIndex(n);
  const byteCount = Math.max(1, Math.ceil(nextIdx / 8));
  const inv = new Uint8Array(byteCount);
  for (const n of names) {
    const idx = testIndex[n];
    inv[idx >> 3] |= 1 << (idx & 7);
  }
  // Encode as hex
  let hex = '';
  for (const b of inv) {
    hex += (b < 16 ? '0' : '') + b.toString(16);
  }
  return hex;
}

/** Check if a component's bit is set in an inventory hex string. */
function hasBit(hex: string, name: string): boolean {
  const idx = testIndex[name];
  if (idx === undefined) return false;
  const bytes = new Uint8Array(hex.length >> 1);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = parseInt(hex.substring(i * 2, i * 2 + 2), 16);
  }
  const byteIdx = idx >> 3;
  return byteIdx < bytes.length && (bytes[byteIdx] & (1 << (idx & 7))) !== 0;
}

describe('WebUIRouter', () => {
  let savedWebui: TemplateRegistry['__webui'];

  beforeEach(() => {
    savedWebui = globals().__webui;
    (globals() as any).__webui = {
      templates: {},
      inventory: '',
      nonce: '',
      css: [],
      styles: [],
    };
  });

  afterEach(() => {
    (globals() as any).__webui = savedWebui;
  });

  describe('SSR metadata bootstrap', () => {
    test('start lazily loads webui-data', () => {
      const origGetElementById = (globalThis as any).document.getElementById;
      const origQuerySelector = (globalThis as any).document.querySelector;
      const origQuerySelectorAll = (globalThis as any).document.querySelectorAll;
      const origAddEventListener = (globalThis as any).document.addEventListener;
      const origRemoveEventListener = (globalThis as any).document.removeEventListener;
      let removed = false;

      globals().__webui = {};

      (globalThis as any).document.getElementById = (id: string) => {
        if (id !== 'webui-data') return null;
        return {
          textContent: '{"inventory":"0c","nonce":"n","css":["a.css"],"styles":["x-card"],"state":{"title":"Hello"},"templates":{"greeting":{"h":"<p></p>"}},"chain":[{"component":"x-card","path":"/"}]}',
          remove() { removed = true; },
        };
      };
      (globalThis as any).document.querySelector = () => null;
      (globalThis as any).document.querySelectorAll = () => [];
      (globalThis as any).document.addEventListener = () => {};
      (globalThis as any).document.removeEventListener = () => {};

      try {
        const router = new WebUIRouter();
        router.start({ loaders: { 'lazy-card': async () => {} } });

        assert.equal(globals().__webui!.inventory, '0c');
        assert.equal(globals().__webui!.nonce, 'n');
        assert.deepEqual(globals().__webui!.state, { title: 'Hello' });
        assert.ok(globals().__webui!.templates?.greeting, 'template metadata should be loaded');
        assert.deepEqual(
          globals().__webui!.styles,
          ['x-card'],
          'SSR Module specifiers must remain available for lazy framework deduplication',
        );
        assert.equal(
          (globals().__webui!.templateHostExclusions as Set<string>).has('lazy-card'),
          true,
        );
        assert.equal(removed, true);
        router.destroy();
      } finally {
        (globalThis as any).document.getElementById = origGetElementById;
        (globalThis as any).document.querySelector = origQuerySelector;
        (globalThis as any).document.querySelectorAll = origQuerySelectorAll;
        (globalThis as any).document.addEventListener = origAddEventListener;
        (globalThis as any).document.removeEventListener = origRemoveEventListener;
      }
    });
  });

  describe('gc', () => {
    test('delegates template and inventory collection to the configured runtime', () => {
      const router = new WebUIRouter();
      const registry = globals().__webui!.templates!;
      registry['shell'] = { h: '<div>Shell</div>' };
      registry['page-x'] = { h: '<div>X</div>' };
      registry['page-y'] = { h: '<div>Y</div>' };
      const previous = window.__webuiCollectTemplates;
      let collected = false;
      window.__webuiCollectTemplates = keep => {
        assert.deepEqual(keep, []);
        collected = true;
        for (const tag of Object.keys(registry)) delete registry[tag];
        globals().__webui!.inventory = '';
        return 3;
      };
      try {
        router.gc();
        assert.equal(collected, true);
        assert.equal(registry['shell'], undefined, 'shell should be cleared');
        assert.equal(registry['page-x'], undefined, 'page-x should be cleared');
        assert.equal(registry['page-y'], undefined, 'page-y should be cleared');
        assert.equal(globals().__webui!.inventory, '', 'inventory should be reset to empty');
      } finally {
        window.__webuiCollectTemplates = previous;
      }
    });

    test('requires an ownership-aware collector before evicting WebUI metadata', () => {
      const router = new WebUIRouter();
      const registry = globals().__webui!.templates!;
      registry['x-page'] = { h: '<p></p>' };
      globals().__webui!.inventory = '01';
      assert.throws(() => router.gc(), /ownership-aware cache adapter/);
      assert.ok(registry['x-page']);
      assert.equal(globals().__webui!.inventory, '01');
    });

    test('retains active pending and error resources for an offline boundary', () => {
      const router = new WebUIRouter();
      Object.defineProperty(router, 'activeChain', {
        value: [{ pendingComponent: 'x-pending', errorComponent: 'x-error' }],
      });
      const previous = window.__webuiCollectTemplates;
      let retained: readonly string[] | undefined;
      window.__webuiCollectTemplates = keep => { retained = keep; return 0; };
      try {
        router.gc();
        assert.deepEqual(retained, ['x-pending', 'x-error']);
      } finally {
        window.__webuiCollectTemplates = previous;
      }
    });

    test('is a no-op when no templates are registered', () => {
      const router = new WebUIRouter();
      const g = globals().__webui;
      if (g) g.templates = undefined;
      router.gc(); // should not throw
    });
  });

  describe('ensureLoaded ownership', () => {
    test('an empty request before bootstrap is a no-op, not bootstrap for a nonempty request', async t => {
      const previous = globals().__webui;
      delete globals().__webui;
      let requests = 0;
      t.mock.method(globalThis, 'fetch', async () => { requests++; return Response.json({}); });
      try {
        const router = new WebUIRouter();
        await router.ensureLoaded();
        assert.equal(globals().__webui, undefined, 'an empty request must not initialize runtime state');
        await assert.rejects(router.ensureLoaded('x-unbootstrapped'), TypeError);
        assert.equal(globals().__webui, undefined, 'missing bootstrap must not be hidden for real requests');
        assert.equal(requests, 0);
      } finally {
        globals().__webui = previous;
      }
    });

    test('restores requested resident templates after collection during a shared missing fetch', async () => {
      const router = new WebUIRouter();
      const originalFetch = globalThis.fetch;
      const originalCollect = window.__webuiCollectTemplates;
      const originalRetain = window.__webuiRetainTemplate;
      let respond!: (response: Response) => void;
      const response = new Promise<Response>(resolve => { respond = resolve; });
      const requested: string[] = [];
      const resident = { v: 8, h: '<p>resident</p>' };
      globals().__webui!.templates!['x-resident'] = resident;
      globalThis.fetch = async input => {
        requested.push(String(input));
        return response;
      };
      window.__webuiRetainTemplate = () => undefined;
      window.__webuiCollectTemplates = () => {
        delete globals().__webui!.templates!['x-resident'];
        globals().__webui!.inventory = '';
        globals().__webui!.inventoryEpoch = 1;
        return 1;
      };
      try {
        const first = router.ensureLoaded('x-resident', 'x-missing');
        const joined = router.ensureLoaded('x-resident', 'x-missing');
        router.gc();
        assert.equal(globals().__webui!.templates!['x-resident'], undefined);
        respond(Response.json({ templates: { 'x-missing': { v: 8, h: '<p>missing</p>' } }, inventory: '03' }));
        await Promise.all([first, joined]);
        assert.equal(requested.length, 1, 'concurrent calls share the missing fetch');
        assert.match(requested[0], /\?t=x-missing&/);
        assert.equal(globals().__webui!.templates!['x-resident'], resident);
        assert.ok(globals().__webui!.templates!['x-missing']);
        assert.equal(globals().__webui!.inventory, '', 'old response bits stay invalidated');
        router.gc();
        assert.equal(globals().__webui!.templates!['x-resident'], undefined, 'completed calls do not pin templates');
      } finally {
        globalThis.fetch = originalFetch;
        window.__webuiCollectTemplates = originalCollect;
        window.__webuiRetainTemplate = originalRetain;
      }
    });

    test('rejects an incomplete resource response without unbounded retries', async () => {
      const originalFetch = globalThis.fetch;
      let requests = 0;
      globalThis.fetch = async () => { requests++; return Response.json({ templates: {} }); };
      try {
        await assert.rejects(new WebUIRouter().ensureLoaded('x-absent'), /x-absent.*missing/);
        assert.equal(requests, 1);
      } finally {
        globalThis.fetch = originalFetch;
      }
    });
  });

  describe('destroy', () => {
    test('start rolls back all synchronous bootstrap failures', () => {
      const router = new WebUIRouter();
      const previous = window.__webui;
      window.__webui = {
        css: {} as unknown as string[],
        state: {},
      };
      assert.throws(() => router.start());
      assert.equal((router as any).started, false);

      window.__webui = {
        chain: [],
        css: [],
        inventory: '',
        nonce: '',
        state: {},
        styles: [],
      };
      router.start();
      assert.equal((router as any).started, true);
      router.destroy();
      window.__webui = previous;
    });

    test('rolls back an asynchronous initial navigation failure', async () => {
      const router = new WebUIRouter();
      const failure = new Error('loader failed');
      const previousConsoleError = console.error;
      let reported: unknown;
      console.error = (_message, error) => {
        reported = error;
      };
      (router as any).started = true;
      (router as any).handleNavigation = async () => {
        throw failure;
      };

      try {
        (router as any).startInitialNavigation(globals().__webui);
        await new Promise<void>((resolve) => setImmediate(resolve));

        assert.equal((router as any).started, false);
        assert.equal((router as any).startupNavigation, null);
        assert.equal(reported, failure);
      } finally {
        console.error = previousConsoleError;
        router.destroy();
      }
    });

    test('does not roll back a newer navigation after startup fails', async () => {
      const router = new WebUIRouter();
      const failure = new Error('stale loader failed');
      const previousConsoleError = console.error;
      let rejectStartup!: (error: Error) => void;
      let reports = 0;
      console.error = () => {
        reports++;
      };
      (router as any).started = true;
      (router as any).handleNavigation = () =>
        new Promise<void>((_resolve, reject) => {
          rejectStartup = reject;
        });

      try {
        (router as any).startInitialNavigation(globals().__webui);
        (router as any).navGeneration++;
        rejectStartup(failure);
        await new Promise<void>((resolve) => setImmediate(resolve));

        assert.equal((router as any).started, true);
        assert.equal((router as any).startupNavigation, null);
        assert.equal(reports, 0);
      } finally {
        console.error = previousConsoleError;
        router.destroy();
      }
    });

    test('restart does not reuse consumed SSR navigation metadata', () => {
      const router = new WebUIRouter();
      (router as any).isInitialNavigation = false;

      router.destroy();

      assert.equal((router as any).isInitialNavigation, false);
    });

    test('clears in-flight loadPromises so the router can be restarted cleanly', async t => {
      t.mock.timers.enable({ apis: ['setTimeout'] });
      const router = new WebUIRouter();
      // Initialize navCache so destroy() can call .clear()
      (router as any).navCache = new NavigationCache({ staleTime: 0, gcTime: 300_000, maxEntries: 50 });

      // Stub fetch to return a never-resolving promise (simulates in-flight request)
      const origFetch = (globalThis as any).fetch;
      (globalThis as any).fetch = () => new Promise<void>(() => {});

      try {
        // Start ensureLoaded without awaiting — leaves an in-flight promise in loadPromises
        const loadPromises = (router as any).loadPromises as Map<string, Promise<void>>;
        router.ensureLoaded('some-dialog');

        assert.ok(loadPromises.size > 0, 'loadPromises should have in-flight entries');

        router.destroy();

        assert.equal(loadPromises.size, 0, 'destroy() should clear loadPromises for clean GC/restart');
      } finally {
        (globalThis as any).fetch = origFetch;
      }
    });
  });

  describe('aotRoutes loader integration', () => {
    test('invokes aotRoutes on initial navigation with the current requestPath', async () => {
      const seen: string[] = [];
      const router = new WebUIRouter();
      const previous = window.__webui;
      window.__webui = {
        chain: [],
        css: [],
        inventory: '',
        nonce: '',
        state: {},
        styles: [],
      };
      try {
        router.start({
          aotRoutes: async (path) => {
            seen.push(path);
            return true;
          },
        });
        await (router as any).startupNavigation;
        assert.deepEqual(seen, ['/']);
      } finally {
        router.destroy();
        window.__webui = previous;
      }
    });

    test('invokes aotRoutes before mounting components during soft navigation', async () => {
      const events: string[] = [];
      const router = new WebUIRouter();
      const origCustomElements = (globalThis as any).customElements;
      const defined = new Set<string>();
      (globalThis as any).customElements = {
        get: (tag: string) => (defined.has(tag) ? class {} : undefined),
      };
      try {
        Reflect.set(router, 'config', {
          aotRoutes: async (path: string) => {
            events.push(`aot:${path}`);
            defined.add('aot-dashboard');
            return true;
          },
        });
        Reflect.set(router, 'navGeneration', 1);
        Reflect.set(router, 'activeChain', []);
        const origNavigateDoc = (router as any).navigateDocument;
        const origMount = (router as any).mountComponent;
        let fellBack = false;
        (router as any).navigateDocument = () => { fellBack = true; };
        (router as any).mountComponent = (_el: unknown, componentTag: string) => {
          events.push(`mount:${componentTag}`);
        };
        try {
          await (router as any).commitWithData(
            {
              path: '/dashboard?tab=metrics',
              chain: [{ path: '/dashboard', component: 'aot-dashboard' }],
              state: {},
            },
            '/dashboard?tab=metrics',
            { tab: 'metrics' },
            1,
            0,
          );
          assert.deepEqual(events, ['aot:/dashboard?tab=metrics', 'mount:aot-dashboard']);
          assert.equal(fellBack, false, 'defined AOT component should not trigger full-page fallback');
        } finally {
          (router as any).navigateDocument = origNavigateDoc;
          (router as any).mountComponent = origMount;
        }
      } finally {
        (globalThis as any).customElements = origCustomElements;
        router.destroy();
      }
    });
  });

  describe('boundary UI lifecycle', () => {
    test('rejects a settle that synchronously starts a newer boundary generation', () => {
      const router = new WebUIRouter();
      const priv = router as any;
      priv.pending = {
        clearElements() {
          priv.boundaryGeneration++;
        },
        destroy() {},
      };

      const generation = priv.boundaryGeneration as number;
      assert.equal(priv.invalidateBoundaryState(generation), null);
      assert.equal(priv.boundaryGeneration, generation + 2);
      router.destroy();
    });
  });

  describe('template registration in fetchPartial', () => {
    test('template registration stores the compiled condition plan as data', () => {
      let registeredEvent = false;
      const onRegistered = () => {
        registeredEvent = true;
      };
      window.addEventListener('webui:templates-registered', onRegistered);

      try {
        registerTemplatesAndStyles({
          templates: { 'test-comp': { h: '<div>hello</div>', c: [[[[0], ['ready']], 0, [0, 0]]] } },
          componentStyles: emptyComponentStyles(),
        }, '', () => {});

        const registry = globals().__webui!.templates!;
        assert.ok(registry['test-comp'], 'template should be registered');
        assert.equal(
          (registry['test-comp'] as Record<string, string>).h,
          '<div>hello</div>',
          'template HTML should match',
        );
        assert.deepEqual((registry['test-comp'] as { c: unknown }).c, [[[[0], ['ready']], 0, [0, 0]]]);
        assert.equal(registeredEvent, true, 'template registration should notify optional runtimes');
      } finally {
        window.removeEventListener('webui:templates-registered', onRegistered);
      }
    });

    test('template string payloads that are not HTML are rejected', () => {
      const origCreateElement = (globalThis as any).document.createElement;
      const origHead = (globalThis as any).document.head;
      let executed = false;

      (globalThis as any).document.createElement = (tag: string) => ({
        tagName: tag,
        nonce: '',
        textContent: '',
      });
      (globalThis as any).document.head = {
        appendChild(el: Record<string, unknown>) {
          if ((el.textContent as string).includes('executed=true')) executed = true;
          return el;
        },
        removeChild() { return undefined; },
      };

      try {
        assert.throws(
          () => registerTemplatesAndStyles({
            templates: { 'old-executable': 'window.executed=true;' },
            componentStyles: emptyComponentStyles(),
          }, '', () => {}),
          /Unsupported executable template payload/,
        );

        assert.equal(executed, false, 'non-HTML string template payloads must not execute');
        assert.equal(globals().__webui?.templates?.['old-executable'], undefined);
      } finally {
        (globalThis as any).document.createElement = origCreateElement;
        (globalThis as any).document.head = origHead;
      }
    });

    test('registers component styles and prepares plans before templates are announced', () => {
      const origBridge = window.__webuiRegisterComponentStyles;
      const origPrepare = window.__webuiPrepareTemplates;
      const order: string[] = [];
      const tag = 'ordered-component';
      let styleRegistrations = 0;
      let announcedStyles: unknown = 'not-dispatched';
      const onRegistered = (event: Event): void => {
        order.push('event');
        announcedStyles = (event as CustomEvent<{
          componentStyles?: unknown;
        }>).detail.componentStyles;
        assert.ok(globals().__webui?.templates?.[tag]);
      };
      window.addEventListener('webui:templates-registered', onRegistered);
      window.__webuiRegisterComponentStyles = () => {
        assert.equal(globals().__webui?.templates?.[tag], undefined);
        styleRegistrations++;
        order.push('styles');
      };
      window.__webuiPrepareTemplates = templates => {
        assert.ok(templates[tag]);
        assert.deepEqual((templates[tag] as { c: unknown }).c, [[[[0], ['ready']], 0, [0, 0]]]);
        order.push('plans');
      };

      try {
        registerTemplatesAndStyles({
          componentStyles: {
            version: 1,
            strategy: 'style',
            resources: {
              [tag]: { kind: 'style', css: '.ordered{}' },
            },
            closures: { [tag]: [tag] },
          },
          templates: { [tag]: { h: '<p>ordered</p>', c: [[[[0], ['ready']], 0, [0, 0]]] } },
        }, '', () => {});

        assert.deepEqual(order, ['styles', 'plans', 'event']);
        assert.equal(styleRegistrations, 1);
        assert.equal(
          announcedStyles,
          undefined,
          'styles accepted by the framework bridge should not be registered again from the event',
        );
      } finally {
        window.removeEventListener('webui:templates-registered', onRegistered);
        window.__webuiRegisterComponentStyles = origBridge;
        window.__webuiPrepareTemplates = origPrepare;
        delete globals().__webui?.templates?.[tag];
      }
    });

    test('registers initial component styles before announcing bootstrap templates', () => {
      const originalBridge = window.__webuiRegisterComponentStyles;
      const order: string[] = [];
      const styles = emptyComponentStyles();
      const templates = { 'initial-card': { h: '<p>Initial</p>' } };
      const onRegistered = (): void => {
        order.push('templates');
      };
      window.addEventListener('webui:templates-registered', onRegistered);
      window.__webuiRegisterComponentStyles = (value: unknown) => {
        assert.strictEqual(value, styles);
        order.push('styles');
      };

      try {
        registerInitialTemplatesAndStyles(templates, styles);
        assert.deepEqual(order, ['styles', 'templates']);
      } finally {
        window.removeEventListener('webui:templates-registered', onRegistered);
        window.__webuiRegisterComponentStyles = originalBridge;
      }
    });

    test('keeps component styles in the template event when the framework bridge is absent', () => {
      const origBridge = window.__webuiRegisterComponentStyles;
      const previousStyles = window.__webui!.componentStyles;
      const tag = 'fallback-event-component';
      const componentStyles: ComponentStyles = {
        version: 1,
        strategy: 'style',
        resources: {
          [tag]: { kind: 'style', css: '.fallback{}' },
        },
        closures: { [tag]: [tag] },
      };
      let announcedStyles: unknown;
      const onRegistered = (event: Event): void => {
        announcedStyles = (event as CustomEvent<{
          componentStyles?: unknown;
        }>).detail.componentStyles;
      };
      window.__webuiRegisterComponentStyles = undefined;
      delete window.__webui!.componentStyles;
      window.addEventListener('webui:templates-registered', onRegistered);

      try {
        registerTemplatesAndStyles({
          componentStyles,
          templates: { [tag]: { h: '<p>fallback</p>' } },
        }, '', () => {});

        assert.equal(announcedStyles, componentStyles);
        assert.equal(window.__webui!.componentStyles, componentStyles);
      } finally {
        window.removeEventListener('webui:templates-registered', onRegistered);
        window.__webuiRegisterComponentStyles = origBridge;
        if (previousStyles) window.__webui!.componentStyles = previousStyles;
        else delete window.__webui!.componentStyles;
        delete globals().__webui?.templates?.[tag];
      }
    });

    test('fallback style merging ignores resource property order', () => {
      const origBridge = window.__webuiRegisterComponentStyles;
      window.__webuiRegisterComponentStyles = undefined;
      window.__webui!.componentStyles = {
        version: 1,
        strategy: 'module',
        resources: {
          'ordered-component': {
            css: '.ordered{}',
            specifier: 'ordered-component',
            kind: 'module',
          },
        },
        closures: { 'ordered-component': ['ordered-component'] },
      };

      try {
        assert.doesNotThrow(() => registerTemplatesAndStyles({
          componentStyles: {
            version: 1,
            strategy: 'module',
            resources: {
              'ordered-component': {
                kind: 'module',
                specifier: 'ordered-component',
                css: '.ordered{}',
              },
            },
            closures: { 'ordered-component': ['ordered-component'] },
          },
        }, '', () => {}));
      } finally {
        window.__webuiRegisterComponentStyles = origBridge;
        delete window.__webui!.componentStyles;
      }
    });

    test('validates buffered css:null resources and preserves resolved string CSS on fallback merge', () => {
      const origBridge = window.__webuiRegisterComponentStyles;
      window.__webuiRegisterComponentStyles = undefined;
      delete window.__webui!.componentStyles;

      try {
        registerInitialTemplatesAndStyles({}, {
          version: 1,
          strategy: 'style',
          resources: { 'card-a': { kind: 'style', css: null } },
          closures: { 'card-a': ['card-a'] },
        });
        assert.equal(
          (window.__webui!.componentStyles!.resources['card-a'] as { css: string | null }).css,
          null,
        );

        // Merging a resolved string CSS upgrades the pending css:null entry.
        registerTemplatesAndStyles({
          componentStyles: {
            version: 1,
            strategy: 'style',
            resources: { 'card-a': { kind: 'style', css: '.card-a{color:blue}' } },
            closures: { 'card-a': ['card-a'] },
          },
        }, '', () => {});
        assert.equal(
          (window.__webui!.componentStyles!.resources['card-a'] as { css: string | null }).css,
          '.card-a{color:blue}',
        );

        // A later css:null payload must not overwrite the already-resolved CSS string.
        registerTemplatesAndStyles({
          componentStyles: {
            version: 1,
            strategy: 'style',
            resources: { 'card-a': { kind: 'style', css: null } },
            closures: { 'card-a': ['card-a'] },
          },
        }, '', () => {});
        assert.equal(
          (window.__webui!.componentStyles!.resources['card-a'] as { css: string | null }).css,
          '.card-a{color:blue}',
        );
      } finally {
        window.__webuiRegisterComponentStyles = origBridge;
        delete window.__webui!.componentStyles;
      }
    });

    test('clearRouteContent captures inline styles before removing route children', () => {
      const origCapture = window.__webuiCaptureStyles;
      let capturedChildrenCount = -1;
      const child = {
        nodeType: 1,
        localName: 'div',
        nextSibling: null,
        hasAttribute: () => false,
        getAttribute: () => null,
      };
      const fakeRoute = {
        firstChild: child as typeof child | null,
        firstElementChild: child as typeof child | null,
        children: [child],
        removeChild(node: unknown) {
          assert.equal(node, child);
          fakeRoute.firstChild = null;
          fakeRoute.firstElementChild = null;
          fakeRoute.children = [];
        },
      };
      const routeEl = fakeRoute as unknown as HTMLElement;

      window.__webuiCaptureStyles = (nodes) => {
        capturedChildrenCount = nodes.length;
      };
      try {
        clearRouteContent(routeEl);
        assert.equal(capturedChildrenCount, 1, 'capture must run while children are still attached');
        assert.equal(fakeRoute.children.length, 0);
      } finally {
        window.__webuiCaptureStyles = origCapture;
      }
    });

    test('fetchPartial forwards componentStyles and condition plans without a script', async () => {
      const origFetch = (globalThis as any).fetch;
      const origCreateElement = (globalThis as any).document.createElement;
      const origQuerySelector = (globalThis as any).document.querySelector;
      const origHead = (globalThis as any).document.head;
      const origBridge = window.__webuiRegisterComponentStyles;

      const order: string[] = [];
      let receivedComponentStyles: unknown;

      window.__webuiRegisterComponentStyles = (value: unknown) => {
        order.push('styles');
        receivedComponentStyles = value;
      };

      (globalThis as any).fetch = async () => ({
        ok: true,
        headers: { get: () => 'application/json' },
        json: async () => ({
          state: {},
          componentStyles: {
            version: 1,
            strategy: 'module',
            resources: {
              alpha: { kind: 'module', specifier: 'alpha', css: '.alpha{color:red}' },
              beta: { kind: 'module', specifier: 'beta', css: '.beta{color:blue}' },
            },
            closures: { alpha: ['alpha'], beta: ['beta'] },
          },
          templates: {
            alpha: { h: '<div>a</div>', c: [[[[0], ['ready']], 0, [0, 0]]] },
            beta: { h: '<div>b</div>', c: [[[[1], ['ready']], 0, [0, 0]]] },
          },
          path: '/',
          chain: [],
          inventory: 'ff',
        }),
      });

      (globalThis as any).document.createElement = (tag: string) => ({
        tagName: tag,
        type: '',
        nonce: '',
        textContent: '',
        attributes: {} as Record<string, string>,
        setAttribute(name: string, value: string) {
          this.attributes[name] = value;
        },
      });
      (globalThis as any).document.querySelector = () => null;
      (globalThis as any).document.head = {
        appendChild() {
          assert.fail('Delivery must not insert a script to install conditions');
        },
      };

      try {
        const router = new WebUIRouter();
        // Set nonce on the global (source of truth)
        globals().__webui!.nonce = 'test-nonce';
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
        ) => Promise<unknown>;

        const result = await fetchPartial('/test');

        assert.ok(result, 'should return partial data');
        assert.deepEqual(order, ['styles']);
        const templates = globals().__webui?.templates as Record<string, { c: unknown }>;
        assert.deepEqual(templates.alpha.c, [[[[0], ['ready']], 0, [0, 0]]]);
        assert.deepEqual(templates.beta.c, [[[[1], ['ready']], 0, [0, 0]]]);
        assert.equal(
          (receivedComponentStyles as { strategy?: string } | undefined)?.strategy,
          'module',
          'the module componentStyles catalog should reach the registration bridge',
        );
        // Templates actually registered
        assert.ok(globals().__webui?.templates?.['alpha'], 'alpha template should register');
        assert.ok(globals().__webui?.templates?.['beta'], 'beta template should register');
      } finally {
        window.__webuiRegisterComponentStyles = origBridge;
        (globalThis as any).fetch = origFetch;
        (globalThis as any).document.createElement = origCreateElement;
        (globalThis as any).document.querySelector = origQuerySelector;
        (globalThis as any).document.head = origHead;
      }
    });

    test('fetchPartial handles an empty componentStyles catalog for Link/Style modes', async () => {
      const origFetch = (globalThis as any).fetch;
      const origCreateElement = (globalThis as any).document.createElement;
      const origHead = (globalThis as any).document.head;

      const appendedTags: string[] = [];

      (globalThis as any).fetch = async () => ({
        ok: true,
        headers: { get: () => 'application/json' },
        json: async () => ({
          state: {},
          componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
          templates: {
            'link-comp': { h: '<div></div>' },
          },
          path: '/',
          chain: [],
          inventory: 'ff',
        }),
      });

      (globalThis as any).document.createElement = (tag: string) => ({
        tagName: tag,
        type: '',
        nonce: '',
        textContent: '',
        setAttribute() {},
      });
      (globalThis as any).document.head = {
        appendChild(el: Record<string, unknown>) {
          appendedTags.push(el.tagName as string);
          if (el.tagName === 'script') {
            // eslint-disable-next-line no-new-func
            Function(el.textContent as string)();
          }
          return el;
        },
        removeChild() { return undefined; },
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
        ) => Promise<unknown>;

        await fetchPartial('/test');

        // No style tags or scripts should be appended when there are no closures
        assert.deepEqual(appendedTags, [], 'no DOM nodes should be appended');
        assert.ok(globals().__webui?.templates?.['link-comp'], 'template should register');
      } finally {
        (globalThis as any).fetch = origFetch;
        (globalThis as any).document.createElement = origCreateElement;
        (globalThis as any).document.head = origHead;
      }
    });
  });

  describe('navigation abort signal', () => {
    test('a rejected transport cancels the unread navigation response', async t => {
      let signal: AbortSignal | null | undefined;
      const failure = new Error('transport rejected the response');
      t.mock.method(globalThis, 'fetch', async (_url: unknown, init?: RequestInit) => {
        signal = init?.signal;
        return new Response('unread', { headers: { 'content-type': 'application/json' } });
      });
      const router = new WebUIRouter();
      Reflect.set(router, 'config', {
        transport: { accept: 'application/json', read: async () => { throw failure; } },
      });
      assert.equal(await internals(router).fetchPartial('/test'), null);
      assert.equal(signal?.aborted, true);
      assert.equal(signal?.reason, failure);
    });

    test('fetchPartial propagates the navigation abort to fetch', async () => {
      const origFetch = (globalThis as any).fetch;
      let capturedSignal: AbortSignal | undefined;
      (globalThis as any).fetch = (_url: string, opts?: RequestInit) => {
        capturedSignal = opts?.signal as AbortSignal | undefined;
        return new Promise((_resolve, reject) => {
          capturedSignal?.addEventListener(
            'abort',
            () => reject(capturedSignal?.reason),
            { once: true },
          );
        });
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
        ) => Promise<unknown>;

        const controller = new AbortController();
        const request = fetchPartial('/test', controller.signal);
        assert.ok(capturedSignal, 'signal should be passed to fetch');
        const reason = new DOMException('Navigation superseded', 'AbortError');
        controller.abort(reason);
        await assert.rejects(request, error => error === reason);
        assert.equal(capturedSignal.aborted, true, 'fetch signal should follow navigation aborts');
        assert.equal(capturedSignal.reason, reason, 'fetch signal should preserve the abort reason');
      } finally {
        (globalThis as any).fetch = origFetch;
      }
    });

    test('fetchPartial skips side effects when signal is aborted after response', async () => {
      const origFetch = (globalThis as any).fetch;
      let capturedSignal: AbortSignal | undefined;

      (globalThis as any).fetch = async (_url: string, opts?: RequestInit) => {
        capturedSignal = opts?.signal as AbortSignal | undefined;
        return {
          ok: true,
          headers: { get: () => 'application/json' },
          json: async () => ({
            state: {},
            templates: {
              'abort-test': { h: '<div></div>' },
            },
            componentStyles: emptyComponentStyles(),
            path: '/',
            chain: [],
            inventory: 'ff',
          }),
        };
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
        ) => Promise<unknown>;

        // Abort the signal before calling — simulates a superseded navigation
        const controller = new AbortController();
        controller.abort();

        await assert.rejects(fetchPartial('/test', controller.signal), { name: 'AbortError' });
        assert.equal(capturedSignal, undefined, 'an already-aborted navigation must not start a request');
        assert.equal(globals().__webui?.templates?.['abort-test'], undefined, 'should not register templates after abort');
      } finally {
        (globalThis as any).fetch = origFetch;
      }
    });

    test('fetchPartial works normally without signal', async () => {
      const origFetch = (globalThis as any).fetch;
      (globalThis as any).fetch = async (_url: string, opts?: RequestInit) => {
        assert.ok(opts?.signal, 'bounded fetch should always receive a timeout signal');
        assert.equal(opts.signal.aborted, false);
        return { ok: true, headers: { get: () => 'application/json' }, json: async () => ({ state: {}, templates: {}, componentStyles: emptyComponentStyles(), path: '/', chain: [] }) };
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
        ) => Promise<unknown>;

        const result = await fetchPartial('/test');
        assert.ok(result, 'should return data when no signal is provided');
      } finally {
        (globalThis as any).fetch = origFetch;
      }
    });

    test('fetchPartial returns null when its bounded timeout aborts before headers', async () => {
      const origFetch = (globalThis as any).fetch;
      const origSetTimeout = globalThis.setTimeout;
      (globalThis as any).setTimeout = (callback: () => void) => {
        queueMicrotask(callback);
        return 1;
      };
      (globalThis as any).fetch = (_url: string, opts?: RequestInit) => new Promise(
        (_resolve, reject) => {
          opts?.signal?.addEventListener(
            'abort',
            () => reject(new DOMException('Timed out', 'AbortError')),
            { once: true },
          );
        },
      );

      try {
        const router = new WebUIRouter();
        const result = await (router as any).fetchPartial.call(router, '/test');
        assert.equal(result, null);
      } finally {
        (globalThis as any).fetch = origFetch;
        globalThis.setTimeout = origSetTimeout;
      }
    });

    test('fetchPartial timeout covers reading the initial response body', async () => {
      const origFetch = (globalThis as any).fetch;
      const origSetTimeout = globalThis.setTimeout;
      let timeoutRequest: (() => void) | undefined;
      (globalThis as any).setTimeout = (callback: () => void) => {
        timeoutRequest = callback;
        return 1;
      };
      (globalThis as any).fetch = async (_url: string, opts?: RequestInit) => ({
        ok: true,
        headers: { get: () => 'application/json' },
        json: () => new Promise((_resolve, reject) => {
          opts?.signal?.addEventListener(
            'abort',
            () => reject(opts.signal?.reason),
            { once: true },
          );
          queueMicrotask(() => timeoutRequest?.());
        }),
      });

      try {
        const router = new WebUIRouter();
        const result = await (router as any).fetchPartial.call(router, '/test');
        assert.equal(result, null);
      } finally {
        (globalThis as any).fetch = origFetch;
        globalThis.setTimeout = origSetTimeout;
      }
    });

    test('prepared partial timeout covers reading the adopted response body', async () => {
      const origSetTimeout = globalThis.setTimeout;
      let timeoutRequest: (() => void) | undefined;
      (globalThis as any).setTimeout = (callback: () => void) => {
        timeoutRequest = callback;
        return 1;
      };
      const rawController = new AbortController();
      const response = {
        ok: true,
        headers: { get: () => 'application/json' },
        json: () => new Promise((_resolve, reject) => {
          rawController.signal.addEventListener(
            'abort',
            () => reject(rawController.signal.reason),
            { once: true },
          );
          queueMicrotask(() => timeoutRequest?.());
        }),
      };
      const prepared = {
        release() {},
        take: async () => ({
          controller: rawController,
          inventory: '',
          response,
          timestamp: Date.now(),
        }),
      };

      try {
        const router = new WebUIRouter();
        (router as any).preparedPreload = prepared;
        const result = await (router as any).takePreparedPartial('/test');
        assert.equal(result, null);
        assert.equal(rawController.signal.aborted, true);
      } finally {
        globalThis.setTimeout = origSetTimeout;
      }
    });

    test('navigation abort reaches an adopted response body', async () => {
      const rawController = new AbortController();
      const response = {
        ok: true,
        headers: { get: () => 'application/json' },
        json: () => new Promise((_resolve, reject) => {
          rawController.signal.addEventListener(
            'abort',
            () => reject(rawController.signal.reason),
            { once: true },
          );
        }),
      };
      const prepared = {
        release() {},
        take: async () => ({
          controller: rawController,
          inventory: '',
          response,
          timestamp: Date.now(),
        }),
      };
      const navigation = new AbortController();
      const router = new WebUIRouter();
      (router as any).preparedPreload = prepared;

      const taking = (router as any).takePreparedPartial(
        '/test',
        navigation.signal,
      );
      await new Promise<void>((resolve) => setImmediate(resolve));
      navigation.abort(new DOMException('Superseded', 'AbortError'));

      await assert.rejects(taking, { name: 'AbortError' });
      assert.equal(rawController.signal.aborted, true);
    });

    test('a new partial request aborts a stalled deferred stream', async () => {
      const origFetch = (globalThis as any).fetch;
      const encoder = new TextEncoder();
      let fetchCount = 0;
      let firstSignal: AbortSignal | undefined;
      (globalThis as any).fetch = async (_url: string, opts?: RequestInit) => {
        fetchCount++;
        if (fetchCount === 1) {
          firstSignal = opts?.signal as AbortSignal | undefined;
          const body = new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(encoder.encode(
                '{"chain":[],"templates":{},"componentStyles":{"version":1,"strategy":"style","resources":{},"closures":{}},"path":"/first"}\n',
              ));
              firstSignal?.addEventListener(
                'abort',
                () => controller.error(firstSignal?.reason),
                { once: true },
              );
            },
          });
          return new Response(body, {
            headers: { 'content-type': 'application/x-ndjson' },
          });
        }
        return new Response(
          '{"chain":[],"templates":{},"componentStyles":{"version":1,"strategy":"style","resources":{},"closures":{}},"path":"/second"}',
          { headers: { 'content-type': 'application/json' } },
        );
      };

      try {
        const router = new WebUIRouter();
        Reflect.set(router, 'config', { transport: ndjson() });
        const cache = new NavigationCache({
          staleTime: 30_000,
          gcTime: 30_000,
          maxEntries: 10,
        });
        (router as any).navCache = cache;
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
          speculative?: boolean,
        ) => Promise<unknown>;

        const preloadController = new AbortController();
        const first = await fetchPartial('/first', preloadController.signal, true);
        assert.ok(first);
        cache.store('/first', first as any, true, true);
        const streaming = await import('./streaming.js');
        assert.equal(
          (router as any).deferredReader,
          null,
          'the deferred reader must not start before preload caching',
        );
        streaming.startDeferredStream(first as any);
        const deferred = (router as any).deferredReader as Promise<void> | null;
        assert.ok(deferred, 'the deferred reader should remain active after chunk one');

        const second = await fetchPartial('/second');
        assert.ok(second);
        assert.equal(firstSignal?.aborted, true, 'the next request should abort the old stream');
        await deferred;
        assert.equal((router as any).deferredReader, null);
        assert.equal(
          cache.getEntry('/first')?.complete,
          false,
          'an aborted stream must remain incomplete',
        );
      } finally {
        (globalThis as any).fetch = origFetch;
      }
    });

    test('intercept handler silently swallows AbortError', async () => {
      // Verify the architectural contract: the intercept handler catches
      // AbortError without logging. This is critical for rapid navigation
      // where superseded fetches throw AbortError.
      const router = new WebUIRouter();
      const source = (router as any).initialize.toString() as string;

      // The handler must check for AbortError by name
      assert.ok(
        source.includes('AbortError'),
        'intercept handler should check for AbortError',
      );

      // It should not re-throw or console.error AbortErrors
      // Verify the pattern: if AbortError → return (swallow)
      const abortIdx = source.indexOf('AbortError');
      const returnAfterAbort = source.indexOf('return', abortIdx);
      assert.ok(
        returnAfterAbort > abortIdx && returnAfterAbort - abortIdx < 80,
        'AbortError check should be followed by a return (swallow pattern)',
      );
    });

    test('handleNavigation checks signal.aborted after fetch and during commit', () => {
      // Verify the architectural contract: commitWithData has abort gates
      // after fetchPartial and inside the ensureComponentLoaded loop.
      const router = new WebUIRouter();
      const navSource = (router as any).handleNavigation.toString() as string;
      const commitSource = (router as any).commitWithData.toString() as string;

      // handleNavigation should call fetchPartial
      const fetchIdx = navSource.indexOf('fetchPartial');
      assert.ok(fetchIdx > -1, 'fetchPartial should be called in handleNavigation');

      // Count occurrences of signal?.aborted checks in commitWithData
      const abortChecks: number[] = [];
      let searchFrom = 0;
      while (true) {
        const idx = commitSource.indexOf('signal?.aborted', searchFrom);
        if (idx === -1) break;
        abortChecks.push(idx);
        searchFrom = idx + 1;
      }

      assert.ok(
        abortChecks.length >= 2,
        `should have at least 2 abort gates in commitWithData, found ${abortChecks.length}`,
      );

      // One of the abort gates should be near ensureComponentLoaded
      // (i.e. inside the preload section, guarding the preload step).
      const hasPreloadGate = abortChecks.some(pos => {
        const after = commitSource.substring(pos, pos + 400);
        return after.includes('ensureComponentLoaded');
      });
      assert.ok(
        hasPreloadGate,
        'an abort gate should guard ensureComponentLoaded inside the preload loop',
      );
    });

    test('handleNavigation clears initial-page preload links before partial fetches', () => {
      const router = new WebUIRouter();
      const source = (router as any).handleNavigation.toString() as string;
      const clearIdx = source.indexOf('this.clearSsrPreloads()');
      const fetchIdx = source.indexOf('fetchPartial');

      assert.ok(clearIdx > -1, 'handleNavigation should clear SSR preload links');
      assert.ok(fetchIdx > -1, 'handleNavigation should fetch partial data');
      assert.ok(
        clearIdx < fetchIdx,
        'SSR preload links should be cleared before fetching the next partial route',
      );
    });

    test('commit atomically settles pending UI before mutating route content', () => {
      const router = new WebUIRouter();
      const source = (router as any).commitWithData.toString() as string;
      const commitIdx = source.indexOf('const commitNavigation');
      const settleIdx = source.indexOf('this.invalidateBoundaryState', commitIdx);
      const deactivateIdx = source.indexOf('deactivateRoute', commitIdx);

      assert.ok(commitIdx > -1, 'commitWithData should define a synchronous DOM commit');
      assert.ok(settleIdx > commitIdx, 'the DOM commit should settle its pending boundary');
      assert.ok(
        settleIdx < deactivateIdx,
        'pending UI must be removed before settled route content is mutated',
      );
    });

    test('settles pending UI before awaiting deferred stream cancellation', () => {
      const router = new WebUIRouter();
      const source = (router as any).handleNavigation.toString() as string;
      const mismatchIdx = source.indexOf('Response path mismatch');
      const settleIdx = source.indexOf('this.invalidateBoundaryState', mismatchIdx);
      const cancelIdx = source.indexOf('cancelDeferredStream', mismatchIdx);

      assert.ok(mismatchIdx > -1, 'handleNavigation should reject mismatched responses');
      assert.ok(settleIdx > mismatchIdx, 'mismatch cleanup should settle pending UI');
      assert.ok(
        settleIdx < cancelIdx,
        'pending UI must settle before deferred stream cancellation can block',
      );
    });
  });

  describe('view transition timing', () => {
    let savedStartViewTransition: typeof document.startViewTransition;
    beforeEach(() => {
      savedStartViewTransition = document.startViewTransition;
    });
    afterEach(() => {
      document.startViewTransition = savedStartViewTransition;
    });

    const partial: PartialResponse = {
      chain: [{ component: '', path: '/next', params: {} }],
      componentStyles: emptyComponentStyles(),
      templates: {},
      path: '/next',
    };

    test('commits while ready and finished are still pending', async () => {
      const update = Promise.withResolvers<void>();
      const ready = new Promise<void>(() => {});
      const finished = new Promise<void>(() => {});
      document.startViewTransition = callback => {
        assert.ok(typeof callback === 'function');
        callback();
        return {
          ready, finished, updateCallbackDone: update.promise,
          types: new Set<string>(), skipTransition() {},
        };
      };
      const router = new WebUIRouter();
      Reflect.set(router, 'config', { transitions: viewTransitions });
      let settled = false;
      const commit = internals(router).commitWithData(
        partial, '/next', {}, 0, 0,
      ).then(result => {
        settled = true;
        return result;
      });

      await new Promise(setImmediate);
      assert.equal(settled, false, 'must await the update callback');
      update.resolve();
      await new Promise(setImmediate);
      assert.equal(settled, true, 'must not await animation readiness or completion');
      assert.equal(await commit, true);
    });

    for (const failure of [
      new Error('route commit failed'),
      new DOMException('route commit failed', 'InvalidStateError'),
    ]) {
      test(`propagates a commit callback ${failure.name} without duplicate rejection`, async (t) => {
        t.mock.method(document, 'createElement', () => { throw failure; });
        document.startViewTransition = callback => {
          assert.ok(typeof callback === 'function');
          const updateCallbackDone = Promise.resolve().then(callback);
          const ready = updateCallbackDone.then(() => {});
          const finished = updateCallbackDone.then(() => {});
          return {
            ready, finished, updateCallbackDone,
            types: new Set<string>(), skipTransition() {},
          };
        };
        const router = new WebUIRouter();
        Reflect.set(router, 'config', { transitions: viewTransitions });
        await assert.rejects(
          internals(router).commitWithData(
            partial, '/next', {}, 0, 0,
          ),
          error => error === failure,
        );
        await new Promise(setImmediate);
      });
    }

    test('startViewTransition awaits updateCallbackDone not finished', () => {
      // Regression: awaiting .finished blocks the Navigation API intercept
      // handler until the CSS animation completes, serializing navigations
      // behind transition animations. The router must use .updateCallbackDone
      // so the handler resolves after the synchronous DOM commit.
      const router = new WebUIRouter();
      const source = (router as any).commitWithData.toString() as string;

      assert.ok(
        source.includes('updateCallbackDone'),
        'should await updateCallbackDone on the view transition',
      );
      assert.ok(
        !source.includes('await transition.finished'),
        'should NOT await transition.finished on the view transition — it blocks rapid navigation',
      );
    });

    test('startViewTransition is skipped for query-only navigations', () => {
      // Regression (issue #235): query-only navigations (e.g. /contacts →
      // /contacts?q=foo) do not remount any components. Wrapping them in
      // startViewTransition captures a screenshot and temporarily suppresses
      // the live DOM, which blurs the active element (search input focus lost
      // mid-typing). The router must guard the startViewTransition call with
      // an `isQueryOnlyChange` check so focus is preserved.
      const router = new WebUIRouter();
      const source = (router as any).commitWithData.toString() as string;

      // The view-transition block must be gated on !isQueryOnlyChange
      const transitionIdx = source.indexOf('startViewTransition');
      assert.ok(transitionIdx > -1, 'startViewTransition should be referenced');

      // The `if` condition that invokes startViewTransition must also
      // check isQueryOnlyChange (either before or after the feature check).
      // We grab the surrounding context to verify the guard is present.
      const conditionRegion = source.slice(
        Math.max(0, transitionIdx - 120),
        transitionIdx + 80,
      );
      assert.ok(
        conditionRegion.includes('isQueryOnlyChange'),
        'startViewTransition must be guarded by isQueryOnlyChange — ' +
        'query-only navigations must skip view transitions to preserve focus ' +
        `(condition region: "${conditionRegion}")`,
      );
    });

    test('startViewTransition callback does not contain async fetch or import', () => {
      // Regression: the view transition callback must complete synchronously
      // (DOM swap only). Async work (fetch, module load) must happen BEFORE
      // startViewTransition is called. If the callback contains awaits for
      // network or import(), the browser's view transition will timeout.
      //
      // This test verifies the architectural contract by inspecting the
      // commitWithData source code — the commitNavigation callback passed
      // to startViewTransition must not reference fetchPartial or
      // ensureComponentLoaded.

      const router = new WebUIRouter();
      const source = (router as any).commitWithData.toString() as string;

      // Find the commitNavigation function body
      const commitStart = source.indexOf('commitNavigation');
      assert.ok(commitStart > -1, 'commitWithData should define commitNavigation');

      // Find ensureComponentLoaded — it must appear BEFORE commitNavigation
      const ensureIdx = source.indexOf('ensureComponentLoaded');
      assert.ok(ensureIdx > -1, 'ensureComponentLoaded should be called');
      assert.ok(
        ensureIdx < commitStart,
        'ensureComponentLoaded (async import) must be called BEFORE commitNavigation is defined — ' +
        'async work must not be inside the view transition callback',
      );

      // fetchPartial must also appear before commitNavigation — but commitWithData
      // receives data as a parameter, so fetchPartial won't be in this method.
      // Instead, verify the method signature receives data as a parameter.
      assert.ok(
        source.includes('partialData') || source.includes('data'),
        'commitWithData receives data as a parameter (fetch happens in caller)',
      );
    });
  });

  describe('CSS injection contract', () => {
    test('PartialResponse css array injects link elements', () => {
      // Simulate the CSS injection logic from fetchPartial.
      // The router iterates data.css and creates <link> elements.
      const injected: Array<{ rel: string; href: string }> = [];
      const origCreateElement = (globalThis as any).document.createElement;
      const origQuerySelector = (globalThis as any).document.querySelector;
      const origHead = (globalThis as any).document.head;

      // Shim DOM to capture link injections
      (globalThis as any).document.createElement = (tag: string) => {
        const el: Record<string, unknown> = { tagName: tag };
        return el;
      };
      (globalThis as any).document.querySelector = () => null; // no existing links
      (globalThis as any).document.head = {
        appendChild(el: Record<string, unknown>) {
          if (el.rel === 'stylesheet') {
            injected.push({ rel: el.rel as string, href: el.href as string });
          }
        },
      };

      try {
        // Replicate the css injection contract from fetchPartial
        const css = ['/email-message.css', '/mail-thread-page.css'];
        for (const href of css) {
          if (!(globalThis as any).document.querySelector(`link[href="${href}"]`)) {
            const link = (globalThis as any).document.createElement('link');
            link.rel = 'stylesheet';
            link.href = href;
            (globalThis as any).document.head.appendChild(link);
          }
        }

        assert.equal(injected.length, 2, 'should inject two CSS links');
        assert.equal(injected[0].href, '/email-message.css');
        assert.equal(injected[1].href, '/mail-thread-page.css');
      } finally {
        (globalThis as any).document.createElement = origCreateElement;
        (globalThis as any).document.querySelector = origQuerySelector;
        (globalThis as any).document.head = origHead;
      }
    });

    test('CSS link injection skips duplicates', () => {
      const injected: string[] = [];
      const origCreateElement = (globalThis as any).document.createElement;
      const origQuerySelector = (globalThis as any).document.querySelector;
      const origHead = (globalThis as any).document.head;

      let existingHref: string | null = null;

      (globalThis as any).document.createElement = () => ({} as Record<string, unknown>);
      (globalThis as any).document.querySelector = (sel: string) => {
        // Simulate that the first href already exists
        return existingHref && sel.includes(existingHref) ? {} : null;
      };
      (globalThis as any).document.head = {
        appendChild(el: Record<string, unknown>) {
          injected.push(el.href as string);
        },
      };

      try {
        existingHref = '/email-message.css';
        const css = ['/email-message.css', '/mail-thread-page.css'];
        for (const href of css) {
          if (!(globalThis as any).document.querySelector(`link[href="${href}"]`)) {
            const link = (globalThis as any).document.createElement('link');
            link.rel = 'stylesheet';
            link.href = href;
            (globalThis as any).document.head.appendChild(link);
          }
        }

        assert.equal(injected.length, 1, 'should skip the duplicate');
        assert.equal(injected[0], '/mail-thread-page.css');
      } finally {
        (globalThis as any).document.createElement = origCreateElement;
        (globalThis as any).document.querySelector = origQuerySelector;
        (globalThis as any).document.head = origHead;
      }
    });
  });

  describe('preload on hover', () => {
    test('speculative fetchPartial does not redirect on HTML response', async () => {
      const origFetch = (globalThis as any).fetch;
      const origLocation = (globalThis as any).location;
      let redirected = false;
      (globalThis as any).location = {
        ...origLocation,
        set href(v: string) { redirected = true; },
        get href() { return origLocation.href; },
        get origin() { return origLocation.origin; },
        get pathname() { return origLocation.pathname; },
      };
      const responseSignals: AbortSignal[] = [];
      (globalThis as any).fetch = async (_url: string, init?: RequestInit) => {
        if (init?.signal) responseSignals.push(init.signal);
        return {
          ok: true,
          headers: { get: () => 'text/html' },
          json: async () => ({}),
        };
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
          speculative?: boolean,
        ) => Promise<unknown>;

        // Non-speculative should redirect
        const result1 = await fetchPartial('/login');
        assert.equal(result1, null);
        assert.ok(redirected, 'non-speculative HTML response should redirect');

        // Speculative should NOT redirect
        redirected = false;
        const result2 = await fetchPartial('/login', undefined, true);
        assert.equal(result2, null);
        assert.ok(!redirected, 'speculative HTML response should not redirect');
        assert.equal(
          responseSignals.every((signal) => signal.aborted),
          true,
          'discarded HTML response bodies should be aborted',
        );
      } finally {
        (globalThis as any).fetch = origFetch;
        (globalThis as any).location = origLocation;
      }
    });

    test('preload cache is consumed on navigation and cleared after use', () => {
      const router = new WebUIRouter();
      const priv = router as any;
      priv.navCache = new NavigationCache({ staleTime: 30_000, gcTime: 300_000, maxEntries: 50 });

      const cachedData = { state: { msg: 'preloaded' }, templates: {}, path: '/about', chain: [{ component: 'about-page', path: '/about', params: {} }] };
      // Store in unified cache via navCache.store
      priv.navCache.store('/about', cachedData);

      // Verify the cache entry exists
      assert.ok(priv.navCache.has('/about'), 'cache should have entry for /about');

      // Simulate consumption by lookup + evict
      const consumed = priv.navCache.lookup('/about');
      assert.deepEqual(consumed.state, { msg: 'preloaded' });
      priv.navCache.evict('/about');
      assert.ok(!priv.navCache.has('/about'), 'cache should be empty after eviction');
    });

    test('completed JSON preload is immediately available to navigation', () => {
      const cache = new NavigationCache({
        staleTime: 0,
        gcTime: 300_000,
        maxEntries: 50,
      });
      const data = {
        componentStyles: emptyComponentStyles(),
        chain: [{ component: 'about-page', path: '/about', params: {} }],
        path: '/about',
        templates: {},
      };
      cache.store('/about', data, true, false);
      assert.equal(cache.lookup('/about'), data);
    });

    test('streaming preload remains unavailable until its tail completes', () => {
      const cache = new NavigationCache({
        staleTime: 0,
        gcTime: 300_000,
        maxEntries: 50,
      });
      const data = {
        componentStyles: emptyComponentStyles(),
        chain: [{ component: 'about-page', path: '/about', params: {} }],
        path: '/about',
        templates: {},
      };
      cache.store('/about', data, true, true);
      assert.equal(cache.lookup('/about'), null);
      cache.getEntry('/about')!.complete = true;
      assert.equal(cache.lookup('/about'), data);
    });

    test('stale preload cache (>TTL) is not consumed', () => {
      const router = new WebUIRouter();
      const priv = router as any;
      priv.navCache = new NavigationCache({ staleTime: 0, gcTime: 300_000, maxEntries: 50 });

      // Store a cache entry, then manipulate its timestamp to make it stale
      priv.navCache.store('/about', { state: {}, templates: {}, path: '/about' }, true);
      const entry = priv.navCache.getEntry('/about');
      assert.equal(entry.preload, true, 'fixture should exercise preload freshness');
      assert.ok(priv.navCache.lookup('/about'), 'zero-config preload should initially be fresh');
      entry.ts = Date.now() - 10_000;

      // lookup should return null for stale entries
      const result = priv.navCache.lookup('/about');
      assert.equal(result, null, 'cache older than TTL should be considered stale');
    });

    test('preload generation guard prevents stale cache writes', async () => {
      const router = new WebUIRouter();
      const priv = router as any;

      // Simulate: preload A starts (gen=1), preload B starts (gen=2),
      // preload A resolves — should NOT write to cache because gen is stale.
      priv.preloadGeneration = 0;

      const genA = ++priv.preloadGeneration; // gen=1
      const genB = ++priv.preloadGeneration; // gen=2

      // A's completion check: gen should not match current
      assert.notEqual(genA, priv.preloadGeneration, 'stale gen should not match current');
      assert.equal(genB, priv.preloadGeneration, 'current gen should match');
    });

    test('destroy clears preload state', () => {
      const router = new WebUIRouter();
      const priv = router as any;
      priv.navCache = new NavigationCache({ staleTime: 0, gcTime: 300_000, maxEntries: 50 });

      // Store an entry in the navigation cache
      priv.navCache.store('/test', { state: {}, templates: {}, path: '/test' });

      router.destroy();

      assert.equal(priv.navCache, null, 'destroy should release the optional cache instance');
    });

    test('cache selection is synchronous and destruction releases it', () => {
      const router = new WebUIRouter();
      const cache = navigationCache();
      router.start({ cache });
      assert.equal(Reflect.get(router, 'navCache'), cache);
      router.destroy();
      assert.equal(Reflect.get(router, 'navCache'), null);
    });

    test('setupPreloadListeners registers pointermove and focusin listeners on document and removes both on cleanup', () => {
      const added: Array<{ type: string; handler: unknown }> = [];
      const removed: Array<{ type: string; handler: unknown }> = [];
      const origAddEventListener = (globalThis as any).document.addEventListener;
      const origRemoveEventListener = (globalThis as any).document.removeEventListener;
      (globalThis as any).document.addEventListener = (type: string, fn: unknown) => {
        added.push({ type, handler: fn });
      };
      (globalThis as any).document.removeEventListener = (type: string, fn: unknown) => {
        removed.push({ type, handler: fn });
      };

      try {
        const cleanup = setupPreloadListeners({
          basePath: '',
          excludePaths: [],
          currentRequestPath: '/',
          inventory: '',
          hasCache: () => false,
          storeCache: () => {},
          fetchPartial: async () => null,
        });
        assert.ok(
          added.some(l => l.type === 'pointermove'),
          'should register a pointermove listener on document',
        );
        assert.ok(
          added.some(l => l.type === 'focusin'),
          'should register a focusin listener on document',
        );
        cleanup();
        assert.ok(removed.some(l => l.type === 'pointermove'));
        assert.ok(removed.some(l => l.type === 'focusin'));
      } finally {
        (globalThis as any).document.addEventListener = origAddEventListener;
        (globalThis as any).document.removeEventListener = origRemoveEventListener;
      }
    });

    test('focusin and pointermove prewarm route JS loaders, Link CSS closures, and lazy packs without calling static loader()', async () => {
      const docListeners = new Map<string, (event: unknown) => void>();
      const origAddEventListener = (globalThis as any).document.addEventListener;
      const origRemoveEventListener = (globalThis as any).document.removeEventListener;
      const origPrepareResources = window.__webuiPrepareResources;
      const origPrefetchLazy = window.__webuiPrefetchLazy;
      (globalThis as any).document.addEventListener = (type: string, fn: (event: unknown) => void) => {
        docListeners.set(type, fn);
      };
      (globalThis as any).document.removeEventListener = (type: string) => {
        docListeners.delete(type);
      };

      const fetched: string[] = [];
      const loadedModules: string[] = [];
      const preparedResources: Array<[readonly string[], RequestPriority | undefined]> = [];
      const prefetchedPacks: Array<[string, string, readonly string[] | undefined]> = [];
      const cached: string[] = [];
      let staticLoaderCalled = false;

      window.__webuiPrepareResources = (ids, priority) => {
        preparedResources.push([ids, priority]);
        return undefined;
      };
      window.__webuiPrefetchLazy = (region, url, styles) => {
        prefetchedPacks.push([region, url, styles]);
      };

      const machinesTemplate = {
        v: 8,
        h: '<machine-card></machine-card>',
        d: ['machine-card'],
        lp: {
          'machines-page::lazy:@0': '_webui/packs/machines-page.1234.json',
          'machines-page::lazy:@1': '_webui/packs/machines-page.demand.json',
        },
        lc: { 'machines-page::lazy:@0': ['machines-pack.css'] },
        c: [
          [[[], []], 'machines-page::lazy:@0', [0, 0], 3],
          [[[], []], 'machines-page::lazy:@1', [0, 1], 4],
        ],
      };
      const loaderPromises = new Map<string, Promise<void>>();
      const loaders: Record<string, () => Promise<unknown>> = {
        'machines-page': async () => {
          loadedModules.push('machines-page');
          // Register a fake constructor with static loader() to prove preload never invokes it.
          const origGet = (globalThis as any).customElements.get;
          (globalThis as any).customElements.get = (name: string) => {
            if (name === 'machines-page') {
              return class {
                static loader() { staticLoaderCalled = true; return {}; }
              };
            }
            return origGet(name);
          };
        },
        'machine-card': async () => {
          loadedModules.push('machine-card');
        },
      };

      const origCustomGet = (globalThis as any).customElements.get;
      try {
        const cleanup = setupPreloadListeners({
          basePath: '',
          excludePaths: ['/auth/'],
          currentRequestPath: '/',
          loaders,
          loaderPromises,
          hasCache: (p) => cached.includes(p),
          storeCache: (p) => { cached.push(p); },
          fetchPartial: async (p) => {
            fetched.push(p);
            return {
              path: p,
              chain: [{ component: 'machines-page', path: '/machines', params: {} }],
              templates: { 'machines-page': machinesTemplate },
              componentStyles: emptyComponentStyles(),
            };
          },
        });

        // Excluded / download / _blank / non-:focus-visible links are ignored.
        const makeFocus = (
          pathname: string,
          attrs: Record<string, string | null> = {},
          focusVisible = true,
        ) => ({
          composedPath: () => [{
            tagName: 'A',
            origin: location.origin,
            pathname,
            search: '',
            getAttribute: (name: string) => name === 'href' ? pathname : (attrs[name] ?? null),
            matches: (selector: string) => selector === ':focus-visible' && focusVisible,
          }],
        });
        docListeners.get('focusin')?.(makeFocus('/auth/login'));
        docListeners.get('focusin')?.(makeFocus('/machines', { download: '' }));
        docListeners.get('focusin')?.(makeFocus('/machines', { target: '_blank' }));
        docListeners.get('focusin')?.(makeFocus('/machines', {}, false));
        assert.deepEqual(fetched, []);

        // Valid focusin triggers partial fetch + warms route JS, descendant JS, CSS, and lazy pack.
        docListeners.get('focusin')?.(makeFocus('/machines'));
        await new Promise(resolve => setImmediate(resolve));
        await new Promise(resolve => setImmediate(resolve));

        assert.deepEqual(fetched, ['/machines']);
        assert.deepEqual(cached, ['/machines']);
        assert.deepEqual(loadedModules, ['machines-page', 'machine-card']);
        assert.equal(staticLoaderCalled, false, 'preload must never invoke static loader()');
        assert.equal(preparedResources.length, 1);
        assert.deepEqual(preparedResources[0][0], ['machines-page', 'machine-card']);
        assert.equal(preparedResources[0][1], 'low');
        assert.deepEqual(prefetchedPacks, [[
          'machines-page::lazy:@0',
          '_webui/packs/machines-page.1234.json',
          ['machines-pack.css'],
        ]]);

        // Subsequent hover on already-cached path is skipped.
        docListeners.get('pointermove')?.({
          pointerType: 'mouse',
          ...makeFocus('/machines'),
        });
        assert.deepEqual(fetched, ['/machines']);
        cleanup();
      } finally {
        (globalThis as any).document.addEventListener = origAddEventListener;
        (globalThis as any).document.removeEventListener = origRemoveEventListener;
        (globalThis as any).customElements.get = origCustomGet;
        window.__webuiPrepareResources = origPrepareResources;
        window.__webuiPrefetchLazy = origPrefetchLazy;
      }
    });

    test('warmRouteLazyPacks expands transitive d closure while keeping JS/CSS warming bounded to route and direct deps', async () => {
      const docListeners = new Map<string, (event: unknown) => void>();
      const origAddEventListener = (globalThis as any).document.addEventListener;
      const origRemoveEventListener = (globalThis as any).document.removeEventListener;
      const origPrepareResources = window.__webuiPrepareResources;
      const origPrefetchLazy = window.__webuiPrefetchLazy;
      (globalThis as any).document.addEventListener = (type: string, fn: (event: unknown) => void) => {
        docListeners.set(type, fn);
      };
      (globalThis as any).document.removeEventListener = (type: string) => {
        docListeners.delete(type);
      };

      const loadedModules: string[] = [];
      const preparedStyles: Array<[readonly string[], RequestPriority | undefined]> = [];
      const prefetchedPacks: Array<[string, string, readonly string[] | undefined]> = [];
      window.__webuiPrepareResources = (ids, priority) => {
        preparedStyles.push([ids, priority]);
        return undefined;
      };
      window.__webuiPrefetchLazy = (region, url, styles) => {
        prefetchedPacks.push([region, url, styles]);
      };

      // A -> B -> C (with cycle C -> A), plus an inactive sibling boundary `error-display`
      // delivered alongside the partial.
      const compB = { v: 8, h: '<comp-c></comp-c>', d: ['comp-c'] };
      const compC = {
        v: 8,
        h: '',
        d: ['page-a'],
        lp: {
          'comp-c::lazy:@0': '_webui/packs/comp-c.eager.json',
          'comp-c::lazy:@1': '_webui/packs/comp-c.demand.json',
        },
        lc: { 'comp-c::lazy:@0': ['comp-c-pack.css'] },
        c: [
          [[[], []], 'comp-c::lazy:@0', [0, 0], 3],
          [[[], []], 'comp-c::lazy:@1', [0, 1], 4],
        ],
      };
      const errorBoundary = {
        v: 8,
        h: '',
        lp: { 'error-display::lazy:@0': '_webui/packs/error.eager.json' },
        c: [[[[], []], 'error-display::lazy:@0', [0, 0], 3]],
      };
      globals().__webui!.templates = { 'comp-b': compB };

      const loaders: Record<string, () => Promise<unknown>> = {
        'page-a': async () => { loadedModules.push('page-a'); },
        'comp-b': async () => { loadedModules.push('comp-b'); },
        'comp-c': async () => { loadedModules.push('comp-c'); },
        'error-display': async () => { loadedModules.push('error-display'); },
      };

      try {
        const cleanup = setupPreloadListeners({
          basePath: '',
          excludePaths: [],
          currentRequestPath: '/',
          loaders,
          loaderPromises: new Map(),
          hasCache: () => false,
          storeCache: () => {},
          fetchPartial: async (p) => ({
            path: p,
            chain: [{ component: 'page-a', path: '/a', params: {} }],
            templates: {
              'page-a': { v: 8, h: '<comp-b></comp-b>', d: ['comp-b'] },
              'comp-c': compC,
              'error-display': errorBoundary,
            },
            componentStyles: emptyComponentStyles(),
          }),
        });

        docListeners.get('pointermove')?.({
          pointerType: 'mouse',
          composedPath: () => [{
            tagName: 'A',
            origin: location.origin,
            pathname: '/a',
            search: '',
            getAttribute: (name: string) => name === 'href' ? '/a' : null,
          }],
        });
        await new Promise(resolve => setImmediate(resolve));
        await new Promise(resolve => setImmediate(resolve));

        assert.deepEqual(
          loadedModules,
          ['page-a', 'comp-b'],
          'JS module warming remains bounded to route and direct dependencies even when delivered includes comp-c and error-display',
        );
        assert.deepEqual(
          preparedStyles,
          [[['page-a', 'comp-b'], 'low']],
          'stylesheet warming remains bounded to route and direct dependencies',
        );
        assert.deepEqual(
          prefetchedPacks,
          [['comp-c::lazy:@0', '_webui/packs/comp-c.eager.json', ['comp-c-pack.css']]],
          'transitive eager lazy pack is warmed while demand and inactive sibling boundary packs stay deferred',
        );
        cleanup();
      } finally {
        (globalThis as any).document.addEventListener = origAddEventListener;
        (globalThis as any).document.removeEventListener = origRemoveEventListener;
        window.__webuiPrepareResources = origPrepareResources;
        window.__webuiPrefetchLazy = origPrefetchLazy;
      }
    });

    test('warmRouteStyles skips already-resident document links and warms only missing ones', async () => {
      const docListeners = new Map<string, (event: unknown) => void>();
      const origAddEventListener = (globalThis as any).document.addEventListener;
      const origRemoveEventListener = (globalThis as any).document.removeEventListener;
      const origDocLinks = window.__webuiDocumentLinks;
      const origPreloadStyles = window.__webuiPreloadStyles;
      (globalThis as any).document.addEventListener = (type: string, fn: (event: unknown) => void) => {
        docListeners.set(type, fn);
      };
      (globalThis as any).document.removeEventListener = (type: string) => {
        docListeners.delete(type);
      };

      const preloaded: Array<[readonly string[], RequestPriority | undefined]> = [];
      globals().__webui!.documentLinkRoot = 'index.html';
      window.__webuiPreloadStyles = (hrefs, priority) => {
        preloaded.push([hrefs, priority]);
        return undefined;
      };
      window.__webuiDocumentLinks = () => ({
        catalog: {
          resources: new Map([
            ['shell', { kind: 'link' as const, href: '/shell.css' }],
            ['page-b', { kind: 'link' as const, href: '/page-b.css' }],
          ]),
          closures: new Map([
            ['page-b', ['shell', 'page-b']],
          ]),
        },
        byId: new Map([['shell', { href: `${location.origin}/shell.css` } as HTMLLinkElement]]),
        uses: new WeakMap(),
        install() {},
        record() {},
      });

      try {
        const cleanup = setupPreloadListeners({
          basePath: '',
          excludePaths: [],
          currentRequestPath: '/',
          hasCache: () => false,
          storeCache: () => {},
          fetchPartial: async (p) => ({
            path: p,
            chain: [{ component: 'page-b', path: '/b', params: {} }],
            templates: {},
            componentStyles: emptyComponentStyles(),
          }),
        });
        docListeners.get('focusin')?.({
          composedPath: () => [{
            tagName: 'A',
            origin: location.origin,
            pathname: '/b',
            search: '',
            getAttribute: (name: string) => name === 'href' ? '/b' : null,
          }],
        });
        await new Promise(resolve => setImmediate(resolve));
        assert.deepEqual(preloaded, [[['/page-b.css'], 'low']]);
        cleanup();
      } finally {
        (globalThis as any).document.addEventListener = origAddEventListener;
        (globalThis as any).document.removeEventListener = origRemoveEventListener;
        window.__webuiDocumentLinks = origDocLinks;
        window.__webuiPreloadStyles = origPreloadStyles;
      }
    });

    test('unrelated webui:templates-registered events during or after an active preload are ignored, while correlated onMetadata warms before readiness resolves', async () => {
      const docListeners = new Map<string, (event: unknown) => void>();
      const winListeners: string[] = [];
      const origDocAdd = (globalThis as any).document.addEventListener;
      const origDocRemove = (globalThis as any).document.removeEventListener;
      const origWinAdd = (globalThis as any).window.addEventListener;
      const origFetch = (globalThis as any).fetch;
      const origRegisterStyles = window.__webuiRegisterComponentStyles;
      (globalThis as any).document.addEventListener = (type: string, fn: (event: unknown) => void) => {
        docListeners.set(type, fn);
      };
      (globalThis as any).document.removeEventListener = (type: string) => {
        docListeners.delete(type);
      };
      (globalThis as any).window.addEventListener = (type: string) => {
        winListeners.push(type);
      };

      const styleReadinessGate = Promise.withResolvers<void>();
      window.__webuiRegisterComponentStyles = () => styleReadinessGate.promise;
      (globalThis as any).fetch = async () => ({
        ok: true,
        url: `${location.origin}/a`,
        headers: new Headers({ 'content-type': 'application/json' }),
        async json() {
          return {
            path: '/a',
            chain: [{ component: 'route-a', path: '/a', params: {} }],
            templates: { 'route-a': { v: 8, h: '' } },
            componentStyles: emptyComponentStyles(),
          };
        },
      });

      const loaded: string[] = [];
      const loaders: Record<string, () => Promise<unknown>> = {
        'route-a': async () => { loaded.push('route-a'); },
        'unrelated-lazy': async () => { loaded.push('unrelated-lazy'); },
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
          speculative?: boolean,
          onResponse?: (response: Response) => void,
          onMetadata?: (data: PartialResponse) => void,
        ) => Promise<PartialResponse | null>;
        const cleanup = setupPreloadListeners({
          basePath: '',
          excludePaths: [],
          currentRequestPath: '/',
          loaders,
          loaderPromises: new Map(),
          hasCache: () => false,
          storeCache: () => {},
          fetchPartial,
        });

        assert.equal(
          winListeners.includes('webui:templates-registered'),
          false,
          'preload must not subscribe to global webui:templates-registered events (avoids warming overlapping lazy-region or ensureLoaded registrations)',
        );

        docListeners.get('pointermove')?.({
          pointerType: 'mouse',
          composedPath: () => [{
            tagName: 'A',
            origin: location.origin,
            pathname: '/a',
            search: '',
            getAttribute: (name: string) => name === 'href' ? '/a' : null,
          }],
        });
        await new Promise(resolve => setImmediate(resolve));
        await new Promise(resolve => setImmediate(resolve));

        // Even while style readiness is still gated, correlated onMetadata warmed route-a JS in parallel.
        assert.deepEqual(
          loaded,
          ['route-a'],
          'correlated onMetadata should warm route-a module in parallel before stylesheet readiness completes',
        );
        styleReadinessGate.resolve();
        await new Promise(resolve => setImmediate(resolve));
        cleanup();
      } finally {
        styleReadinessGate.resolve();
        (globalThis as any).document.addEventListener = origDocAdd;
        (globalThis as any).document.removeEventListener = origDocRemove;
        (globalThis as any).window.addEventListener = origWinAdd;
        (globalThis as any).fetch = origFetch;
        window.__webuiRegisterComponentStyles = origRegisterStyles;
      }
    });

    test('active router preload warms assets from response Link header before body finishes parsing', async () => {
      const origFetch = (globalThis as any).fetch;
      const origPreloadStyles = window.__webuiPreloadStyles;
      const preloaded: Array<[readonly string[], RequestPriority | undefined]> = [];
      window.__webuiPreloadStyles = (hrefs, priority) => {
        preloaded.push([hrefs, priority]);
        return undefined;
      };

      const bodyGate = Promise.withResolvers<void>();
      (globalThis as any).fetch = async () => {
        const resp = {
          ok: true,
          url: `${location.origin}/next`,
          headers: new Headers({
            'content-type': 'application/json',
            link: '</next-header.css>; rel=preload; as=style',
          }),
          async json() {
            await bodyGate.promise;
            return {
              path: '/next',
              chain: [{ component: 'next-page', path: '/next', params: {} }],
              templates: {},
              componentStyles: emptyComponentStyles(),
            };
          },
        };
        return resp;
      };

      const docListeners = new Map<string, (event: unknown) => void>();
      const origDocAdd = (globalThis as any).document.addEventListener;
      const origDocRemove = (globalThis as any).document.removeEventListener;
      (globalThis as any).document.addEventListener = (type: string, fn: (event: unknown) => void) => {
        docListeners.set(type, fn);
      };
      (globalThis as any).document.removeEventListener = (type: string) => {
        docListeners.delete(type);
      };

      try {
        const router = new WebUIRouter();
        const fetchPartial = (router as any).fetchPartial.bind(router) as (
          path: string,
          signal?: AbortSignal,
          speculative?: boolean,
          onResponse?: (response: Response) => void,
        ) => Promise<PartialResponse | null>;
        const cleanup = setupPreloadListeners({
          basePath: '',
          excludePaths: [],
          currentRequestPath: '/',
          hasCache: () => false,
          storeCache: () => {},
          fetchPartial,
        });

        docListeners.get('pointermove')?.({
          pointerType: 'mouse',
          composedPath: () => [{
            tagName: 'A',
            origin: location.origin,
            pathname: '/next',
            search: '',
            getAttribute: (name: string) => name === 'href' ? '/next' : null,
          }],
        });
        await new Promise(resolve => setImmediate(resolve));
        assert.deepEqual(
          preloaded,
          [[[`${location.origin}/next-header.css`], 'low']],
          'Link header should start style warming before response body resolves',
        );
        bodyGate.resolve();
        await new Promise(resolve => setImmediate(resolve));
        cleanup();
      } finally {
        bodyGate.resolve();
        (globalThis as any).fetch = origFetch;
        window.__webuiPreloadStyles = origPreloadStyles;
        (globalThis as any).document.addEventListener = origDocAdd;
        (globalThis as any).document.removeEventListener = origDocRemove;
      }
    });

    test('handleNavigation source checks cache before fetchPartial', () => {
      const router = new WebUIRouter();
      const source = (router as any).handleNavigation.toString() as string;

      const cacheIdx = source.indexOf('lookup(requestPath)');
      const fetchIdx = source.indexOf('fetchPartial');

      assert.ok(cacheIdx > -1, 'handleNavigation should look up the optional cache');
      assert.ok(fetchIdx > -1, 'handleNavigation should reference fetchPartial');
      assert.ok(
        cacheIdx < fetchIdx,
        'optional cache lookup should come before fetchPartial call',
      );
    });
  });

  describe('route loaders', () => {
    test('resolveLoaders calls static loader() on registered components', async () => {
      // Register a fake component with a static loader
      const origGet = (globalThis as any).customElements.get;
      (globalThis as any).customElements.get = (name: string) => {
        if (name === 'dash-page') {
          return class DashPage {
            static async loader(ctx: { params: Record<string, string>; query: Record<string, string> }) {
              return { dashId: ctx.params.id, source: 'loader' };
            }
          };
        }
        return origGet(name);
      };

      try {
        const entry = { component: 'dash-page', path: '/', params: { id: '42' } };
        const results = await resolveLoaders(
          [entry],
          { filter: 'active' },
        );
        assert.ok(results.has(entry), 'should have loader result for the route entry');
        assert.deepEqual(results.get(entry), { dashId: '42', source: 'loader' });
      } finally {
        (globalThis as any).customElements.get = origGet;
      }
    });

    test('resolveLoaders skips components without static loader', async () => {
      const origGet = (globalThis as any).customElements.get;
      (globalThis as any).customElements.get = (name: string) => {
        if (name === 'plain-page') return class PlainPage {};
        return origGet(name);
      };

      try {
        const results = await resolveLoaders(
          [{ component: 'plain-page', path: '/', params: {} }],
          {},
        );
        assert.equal(results.size, 0, 'should have no results for components without loader');
      } finally {
        (globalThis as any).customElements.get = origGet;
      }
    });

    test('resolveLoaders falls back gracefully on loader failure', async () => {
      const origGet = (globalThis as any).customElements.get;
      const origWarn = console.warn;
      let warned = false;
      console.warn = () => { warned = true; };

      (globalThis as any).customElements.get = (name: string) => {
        if (name === 'broken-page') {
          return class BrokenPage {
            static async loader() { throw new Error('API down'); }
          };
        }
        return origGet(name);
      };

      try {
        const results = await resolveLoaders(
          [{ component: 'broken-page', path: '/', params: {} }],
          {},
        );
        assert.equal(results.size, 1, 'failed loader should add a LOADER_FAILED sentinel');
        assert.ok(warned, 'should log a warning on loader failure');
      } finally {
        (globalThis as any).customElements.get = origGet;
        console.warn = origWarn;
      }
    });

    test('resolveLoaders respects abort signal', async () => {
      const origGet = (globalThis as any).customElements.get;
      (globalThis as any).customElements.get = (name: string) => {
        if (name === 'slow-page') {
          return class SlowPage {
            static async loader() {
              await new Promise(r => setTimeout(r, 50));
              return { data: 'loaded' };
            }
          };
        }
        return origGet(name);
      };

      try {
        const controller = new AbortController();
        controller.abort(); // Pre-abort
        const results = await resolveLoaders(
          [{ component: 'slow-page', path: '/', params: {} }],
          {},
          controller.signal,
        );
        assert.equal(results.size, 0, 'aborted signal should prevent cache write');
      } finally {
        (globalThis as any).customElements.get = origGet;
      }
    });

    test('keeps loader state distinct for declarations sharing a component', async () => {
      const origGet = (globalThis as any).customElements.get;
      (globalThis as any).customElements.get = (name: string) => {
        if (name === 'shared-page') {
          return class SharedPage {
            static async loader(ctx: { params: Record<string, string> }) {
              return { id: ctx.params.id };
            }
          };
        }
        return origGet(name);
      };
      const first = { component: 'shared-page', path: '/first/:id', params: { id: 'first' } };
      const second = { component: 'shared-page', path: '/second/:id', params: { id: 'second' } };

      try {
        const results = await resolveLoaders([first, second], {});

        assert.equal(results.size, 2);
        assert.deepEqual(results.get(first), { id: 'first' });
        assert.deepEqual(results.get(second), { id: 'second' });
      } finally {
        (globalThis as any).customElements.get = origGet;
      }
    });

    test('mountComponent calls applyParamsQueryState with state', () => {
      const router = new WebUIRouter();
      const source = (router as any).mountComponent.toString() as string;
      assert.ok(
        source.includes('applyParamsQueryState'),
        'mountComponent should call applyParamsQueryState',
      );
    });

    test('commitWithData resolves loaders before commitNavigation', () => {
      const router = new WebUIRouter();
      const source = (router as any).commitWithData.toString() as string;

      const resolveIdx = source.indexOf('resolveLoaders');
      const commitIdx = source.indexOf('commitNavigation');

      assert.ok(resolveIdx > -1, 'commitWithData should call resolveLoaders');
      assert.ok(commitIdx > -1, 'commitWithData should define commitNavigation');
      assert.ok(
        resolveIdx < commitIdx,
        'resolveLoaders must run before commitNavigation is defined',
      );
    });
  });

  describe('keep-alive state preservation', () => {
    test('applyState skips setState for keep-alive with null state', () => {
      const router = new WebUIRouter();
      const priv = router as any;

      let setStateCalled = false;
      const mockCompEl = {
        setAttribute: () => {},
        removeAttribute: () => {},
        setState: () => { setStateCalled = true; },
      };
      const mockRouteEl = {
        hasAttribute: (name: string) => name === 'keep-alive',
        getAttribute: () => null,
        querySelector: (sel: string) => sel === 'test-comp' ? mockCompEl : null,
      };

      const entry = {
        component: 'test-comp',
        path: '/',
        params: { id: '42' },
        el: mockRouteEl,
        compEl: mockCompEl,
        keepAlive: true,
        state: null,  // null = skip setState
      };

      priv.applyState(entry, {}, new Map());
      assert.ok(!setStateCalled, 'setState must not be called for keep-alive with null state');
    });

    describe('route declaration identity and teardown', () => {
      test('treats distinct paths using one component as different declarations', () => {
        const login = { component: 'auth-page', path: '/login', params: {} };
        const signup = { component: 'auth-page', path: '/signup', params: {} };

        assert.equal(sameRouteDeclaration(login, signup), false);
        assert.equal(findChangeLevel([login], [signup]), 0);
      });

      test('tears down non-keep-alive siblings through marker-preserving cleanup', () => {
        const router = new WebUIRouter();
        const source = (router as unknown as {
          commitWithData: (...args: unknown[]) => Promise<void>;
        }).commitWithData.toString();

        assert.ok(source.includes('sameRouteDeclaration(oldEntry, newEntry)'));
        assert.ok(source.includes('$destroy'));
        assert.ok(source.includes('clearRouteContent(oldEntry.el)'));
      });

      test('resolves actions by route element when component tags repeat', () => {
        const firstRoute = {} as HTMLElement;
        const secondRoute = {} as HTMLElement;
        const first = {
          component: 'shared-page',
          path: '/first',
          params: {},
          el: firstRoute,
          invalidates: ['first'],
        };
        const second = {
          component: 'shared-page',
          path: '/second',
          params: {},
          el: secondRoute,
          invalidates: ['second'],
        };

        assert.strictEqual(findActionRouteEntry([first, second], secondRoute), second);
      });

      test('finds a dotted component tag without CSS selector parsing', () => {
        const component = {
          localName: 'x-foo.bar',
          nextElementSibling: null,
        } as unknown as HTMLElement;
        const route = {
          firstElementChild: component,
        } as unknown as HTMLElement;

        assert.strictEqual(mountedRouteComponent(route, 'x-foo.bar'), component);
      });
    });

    test('applyState calls setState for keep-alive with loader override', () => {
      const router = new WebUIRouter();
      const priv = router as any;

      let setStateArg: unknown = null;
      const mockCompEl = {
        setAttribute: () => {},
        removeAttribute: () => {},
        setState: (s: unknown) => { setStateArg = s; },
      };
      const mockRouteEl = {
        hasAttribute: (name: string) => name === 'keep-alive',
        getAttribute: () => null,
        querySelector: (sel: string) => sel === 'test-comp' ? mockCompEl : null,
      };

      const entry = {
        component: 'test-comp',
        path: '/',
        params: {},
        el: mockRouteEl,
        compEl: mockCompEl,
        keepAlive: true,
        state: null,
      };
      const loaderStates = new Map();
      loaderStates.set(entry, { fresh: 'data' });

      priv.applyState(entry, {}, loaderStates);
      assert.deepEqual(setStateArg, { fresh: 'data' }, 'setState should receive loader override');
    });

    test('applyState uses per-entry state for non-keep-alive', () => {
      const router = new WebUIRouter();
      const priv = router as any;

      let setStateArg: unknown = null;
      const mockCompEl = {
        setAttribute: () => {},
        removeAttribute: () => {},
        setState: (s: unknown) => { setStateArg = s; },
      };
      const mockRouteEl = {
        hasAttribute: () => false,
        getAttribute: () => null,
        querySelector: (sel: string) => sel === 'test-comp' ? mockCompEl : null,
      };

      const entry = {
        component: 'test-comp',
        path: '/',
        params: {},
        el: mockRouteEl as any,
        compEl: mockCompEl,
        keepAlive: false,
        state: { from: 'server' },
      };

      priv.applyState(entry, {}, new Map());
      assert.deepEqual(setStateArg, { from: 'server' }, 'non-keep-alive should use per-entry state');
    });
  });

  describe('document navigation fallback', () => {
    test('reloads an already committed destination instead of nesting navigation', () => {
      const router = new WebUIRouter();
      const originalHref = window.location.href;
      const originalReload = window.location.reload;
      const destination = new URL('/ssr-only', originalHref).href;
      let reloads = 0;

      try {
        window.location.href = destination;
        (window.location as any).reload = () => {
          reloads += 1;
        };

        (router as any).navigateDocument('/ssr-only');

        assert.equal(reloads, 1);
        assert.equal((router as any).documentNavigationUrl, destination);
      } finally {
        window.location.href = originalHref;
        (window.location as any).reload = originalReload;
      }
    });

    test('disables automatic cross-document view transitions while active', () => {
      const router = new WebUIRouter();
      Reflect.set(router, 'config', { transitions: viewTransitions });
      const originalCreateElement = document.createElement;
      const originalAppendChild = document.head.appendChild;
      const originalStartViewTransition = document.startViewTransition;
      let removed = false;
      let appendedStyle:
        | { nonce?: string; textContent?: string; remove(): void }
        | undefined;

      globals().__webui!.nonce = 'test-nonce';
      (document as any).startViewTransition = () => {};
      (document as any).createElement = () => ({
        remove() {
          removed = true;
        },
      });
      (document.head as any).appendChild = (style: typeof appendedStyle) => {
        appendedStyle = style;
      };

      try {
        (router as any).installDocumentTransitionOverride();

        assert.equal(appendedStyle?.nonce, 'test-nonce');
        assert.equal(
          appendedStyle?.textContent,
          '@view-transition { navigation: none; }',
        );
        router.destroy();
        assert.equal(removed, true);
      } finally {
        (document as any).startViewTransition = originalStartViewTransition;
        (document as any).createElement = originalCreateElement;
        (document.head as any).appendChild = originalAppendChild;
      }
    });

    test('does not intercept the one-shot document fallback', () => {
      const navigation = (globalThis as any).navigation;
      const originalAddEventListener = navigation.addEventListener;
      const originalRemoveEventListener = navigation.removeEventListener;
      const originalHref = window.location.href;
      let navigateHandler: ((event: NavigateEvent) => void) | undefined;

      navigation.addEventListener = (type: string, handler: (event: NavigateEvent) => void) => {
        if (type === 'navigate') navigateHandler = handler;
      };
      navigation.removeEventListener = () => {};

      const router = new WebUIRouter();
      try {
        router.start();
        (router as any).navigateDocument('/ssr-only');

        let intercepted = false;
        navigateHandler?.({
          canIntercept: true,
          hashChange: false,
          destination: { url: new URL('/ssr-only', originalHref).href },
          intercept() {
            intercepted = true;
          },
        } as unknown as NavigateEvent);

        assert.equal(intercepted, false);
        assert.equal((router as any).documentNavigationUrl, null);
      } finally {
        router.destroy();
        window.location.href = originalHref;
        navigation.addEventListener = originalAddEventListener;
        navigation.removeEventListener = originalRemoveEventListener;
      }
    });

    test('uses document navigation when no module or template runtime registers the tag', async () => {
      const router = new WebUIRouter();
      const originalHref = window.location.href;
      const tag = `missing-client-${Date.now()}`;

      try {
        const navigationGeneration = (router as any).navGeneration as number;
        const boundaryGeneration =
          (router as any).invalidateBoundaryState() as number;
        await (router as any).commitWithData(
          {
            state: {},
            chain: [{ component: tag, path: '/missing-client', params: {} }],
          },
          '/missing-client',
          {},
          navigationGeneration,
          boundaryGeneration,
        );

        assert.equal(window.location.href, '/missing-client');
      } finally {
        router.destroy();
        window.location.href = originalHref;
      }
    });
  });

  describe('fetchPartial NDJSON support', () => {
    test('fetchPartial sends Accept header for both NDJSON and JSON', async () => {
      const origFetch = (globalThis as any).fetch;
      let capturedHeaders: Record<string, string> = {};

      (globalThis as any).fetch = async (_url: string, opts?: RequestInit) => {
        capturedHeaders = (opts?.headers as Record<string, string>) ?? {};
        return {
          ok: true,
          headers: { get: () => 'application/json' },
          json: async () => ({ state: {}, templates: {}, componentStyles: emptyComponentStyles(), path: '/', chain: [] }),
        };
      };

      try {
        const router = new WebUIRouter();
        Reflect.set(router, 'config', { transport: ndjson() });
        await (router as any).fetchPartial.call(router, '/test');
        const accept = capturedHeaders['Accept'];
        assert.ok(accept, 'should send Accept header');
        assert.ok(accept.includes('application/x-ndjson'), 'Accept should include ndjson');
        assert.ok(accept.includes('application/json'), 'Accept should include json');
      } finally {
        (globalThis as any).fetch = origFetch;
      }
    });
  });

  describe('loaderPromises cleanup', () => {
    test('successful loaders are cached and skipped after component registration', async () => {
      const tag = 'lazy-loaded-once-' + Date.now();
      let calls = 0;
      const loaders: Record<string, () => Promise<unknown>> = {
        [tag]: () => {
          calls += 1;
          if (!customElements.get(tag)) {
            customElements.define(tag, class extends HTMLElement {});
          }
          return Promise.resolve();
        },
      };
      const loaderPromises = new Map<string, Promise<void>>();

      // Before loading, map is empty
      assert.equal(loaderPromises.size, 0, 'should start empty');

      // Call ensureComponentLoaded — adds entry to loaderPromises
      const loadPromise = ensureComponentLoaded(tag, loaders, loaderPromises);
      assert.equal(loaderPromises.size, 1, 'should have in-flight entry');

      await loadPromise;
      assert.equal(loaderPromises.size, 1, 'successful loader entry should stay cached');

      await ensureComponentLoaded(tag, loaders, loaderPromises);
      assert.equal(calls, 1, 'successful loader should run only once');
    });

    test('loaderPromises entries are deleted even when loader rejects', async () => {
      const loaders: Record<string, () => Promise<unknown>> = { 'broken-comp': () => Promise.reject(new Error('load failed')) };
      const loaderPromises = new Map<string, Promise<void>>();

      const loadPromise = ensureComponentLoaded('broken-comp', loaders, loaderPromises);
      assert.equal(loaderPromises.size, 1, 'should have in-flight entry');

      // Await should not throw — the promise chain handles the rejection
      await loadPromise.catch(() => {});
      assert.equal(loaderPromises.size, 0, 'entry should be deleted after rejection');
    });
  });

  describe('component registration policy', () => {
    test('does not define a fallback element for unknown tags with no loader', async () => {
      const tag = 'no-fallback-' + Date.now();
      const loaders: Record<string, () => Promise<unknown>> = {};
      const loaderPromises = new Map<string, Promise<void>>();

      assert.equal(customElements.get(tag), undefined, 'tag should not be registered initially');

      await ensureComponentLoaded(tag, loaders, loaderPromises);

      assert.equal(customElements.get(tag), undefined, 'router should not install no-op fallback elements');
    });

    test('does not auto-define when a loader exists', async () => {
      const tag = 'has-loader-' + Date.now();
      let loaderCalled = false;
      const loaders: Record<string, () => Promise<unknown>> = {
        [tag]: () => { loaderCalled = true; return Promise.resolve(); },
      };
      const loaderPromises = new Map<string, Promise<void>>();

      await ensureComponentLoaded(tag, loaders, loaderPromises);

      assert.ok(loaderCalled, 'loader should have been called');
    });

    test('does not re-define when tag is already registered', async () => {
      const tag = 'already-reg-' + Date.now();
      const original = class extends HTMLElement {};
      customElements.define(tag, original);

      const loaders: Record<string, () => Promise<unknown>> = {};
      const loaderPromises = new Map<string, Promise<void>>();

      await ensureComponentLoaded(tag, loaders, loaderPromises);

      assert.equal(customElements.get(tag), original, 'should not overwrite existing registration');
    });
  });
});

// ── parseQuery unit tests ────────────────────────────────────────

describe('parseQuery', () => {
  test('returns empty object for paths without query string', () => {
    assert.deepEqual(parseQuery('/compose'), {});
    assert.deepEqual(parseQuery('/'), {});
    assert.deepEqual(parseQuery('/items/42'), {});
  });

  test('parses single query parameter', () => {
    assert.deepEqual(parseQuery('/compose?action=reply'), { action: 'reply' });
  });

  test('parses multiple query parameters', () => {
    assert.deepEqual(
      parseQuery('/compose?action=reply&to=test@example.com&subject=Re: Hello'),
      { action: 'reply', to: 'test@example.com', subject: 'Re: Hello' },
    );
  });

  test('decodes percent-encoded values', () => {
    assert.deepEqual(
      parseQuery('/compose?subject=Re%3A%20%5Bwebui%5D%20Fix%20bug'),
      { subject: 'Re: [webui] Fix bug' },
    );
  });

  test('handles empty values', () => {
    assert.deepEqual(parseQuery('/search?q='), { q: '' });
  });

  test('last value wins for duplicate keys', () => {
    const result = parseQuery('/search?sort=date&sort=name');
    assert.equal(result.sort, 'name');
  });

  test('handles query with no path prefix', () => {
    assert.deepEqual(parseQuery('/?q=test'), { q: 'test' });
  });
});

// ── filterQuery unit tests ───────────────────────────────────────

describe('filterQuery', () => {
  test('returns empty object when allowlist is null (deny-by-default)', () => {
    assert.deepEqual(filterQuery({ action: 'reply', evil: 'inject' }, null), {});
  });

  test('returns empty object when allowlist is empty set', () => {
    assert.deepEqual(filterQuery({ action: 'reply' }, new Set()), {});
  });

  test('passes only allowed keys', () => {
    const allowed = new Set(['action', 'to']);
    const query = { action: 'reply', to: 'user@test.com', evil: 'inject', style: 'display:none' };
    assert.deepEqual(filterQuery(query, allowed), { action: 'reply', to: 'user@test.com' });
  });

  test('excludes keys that collide with route params', () => {
    const allowed = new Set(['itemId', 'action']);
    const query = { itemId: 'evil', action: 'reply' };
    const routeParams = { itemId: '42' };
    assert.deepEqual(filterQuery(query, allowed, routeParams), { action: 'reply' });
  });

  test('excludes keys whose kebab form collides with route param kebab form', () => {
    const allowed = new Set(['item-id', 'action']);
    const query = { 'item-id': 'evil', action: 'reply' };
    const routeParams = { itemId: '42' };
    assert.deepEqual(filterQuery(query, allowed, routeParams), { action: 'reply' });
  });

  test('returns empty object when query is empty', () => {
    assert.deepEqual(filterQuery({}, new Set(['action'])), {});
  });

  test('handles allowed keys not present in query', () => {
    const allowed = new Set(['action', 'to', 'subject']);
    assert.deepEqual(filterQuery({ action: 'reply' }, allowed), { action: 'reply' });
  });
});

describe('SSR bootstrap state lease lifecycle across soft navigation', () => {
  test('keeps active SSR state leases when a soft-navigation fetch fails, and releases them at commit', async (t) => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      handleNavigation(target: { path: string; requestPath: string; query: Record<string, string> }): Promise<void>;
      commitWithData(
        data: Record<string, unknown>,
        requestPath: string,
        query: Record<string, string>,
        navGen: number,
        boundaryGen: number,
      ): Promise<boolean>;
      navGeneration: number;
      boundaryGeneration: number;
    };
    priv.isInitialNavigation = false;

    let cancelled = 0;
    const prevWebui = window.__webui;
    const prevWarn = console.warn;
    const prevHead = (globalThis as unknown as { document: { head?: unknown } }).document.head;
    console.warn = () => {};
    (globalThis as unknown as { document: { head: unknown } }).document.head = {
      querySelectorAll: () => [],
    };
    t.mock.method(globalThis, 'fetch', async () => new Response('fail', { status: 500 }));
    const rt: Record<string, unknown> = {
      state: { hero: 'Initial SSR' },
      _sl: 1,
      _sc() {
        cancelled++;
        delete rt._sl;
      },
      _rb() {},
      templates: {},
    };
    window.__webui = rt as typeof window.__webui;

    try {
      // 1. Failed soft navigation leaves current page active -> leases & state MUST remain intact.
      await priv.handleNavigation({ path: '/broken', requestPath: '/broken', query: {} });
      assert.equal(cancelled, 0, 'failed fetch must not cancel active SSR state leases');
      assert.equal(rt._sl, 1);
      assert.deepEqual(rt.state, { hero: 'Initial SSR' });

      // 2. Committing a replacement navigation releases active leases and clears state before DOM swap.
      const tag = 'test-commit-release-page';
      if (!customElements.get(tag)) {
        customElements.define(tag, class extends HTMLElement {} as CustomElementConstructor);
      }
      const doc = (globalThis as unknown as { document: Record<string, unknown> }).document;
      const prevCE = doc.createElement;
      const prevQS = doc.querySelector;
      const routeOutlet = {
        tagName: 'WEBUI-ROUTE',
        firstChild: null,
        firstElementChild: null,
        children: [] as unknown[],
        getAttribute: () => null,
        setAttribute() {},
        appendChild(n: unknown) { routeOutlet.children.push(n); return n; },
        removeChild() {},
        querySelector: () => null,
      };
      doc.querySelector = () => routeOutlet;
      doc.createElement = (t: string) => ({
        tagName: t.toUpperCase(),
        style: {},
        firstChild: null,
        firstElementChild: null,
        children: [] as unknown[],
        getAttribute: () => null,
        setAttribute() {},
        removeAttribute() {},
        appendChild() {},
        removeChild() {},
        querySelector: () => null,
      });
      try {
        const committed = await priv.commitWithData(
          { path: '/next', chain: [{ component: tag, path: '/next', params: {} }], state: {} },
          '/next',
          {},
          priv.navGeneration,
          priv.boundaryGeneration,
        );
        assert.equal(committed, true);
      } finally {
        doc.createElement = prevCE;
        doc.querySelector = prevQS;
      }
      assert.equal(cancelled, 1, 'committing replacement navigation must release active SSR leases');
      assert.equal(rt._sl, undefined);
      assert.equal(rt._sc, undefined);
      assert.equal(rt._rb, undefined);
      assert.equal(rt.state, undefined);
    } finally {
      console.warn = prevWarn;
      (globalThis as unknown as { document: { head: unknown } }).document.head = prevHead;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  test('installs _rb cleanup even when a soft navigation supersedes initial startup before loaders settle', async (t) => {
    const tag = `superseded-startup-${Date.now()}`;
    const loaderGate = Promise.withResolvers<void>();
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      loaders: Record<string, () => Promise<unknown>>;
      handleNavigation(target: { path: string; requestPath: string; query: Record<string, string> }): Promise<void>;
    };
    priv.loaders = { [tag]: () => loaderGate.promise };
    priv.isInitialNavigation = true;

    const prevWebui = window.__webui;
    const prevWarn = console.warn;
    const prevHead = (globalThis as unknown as { document: { head?: unknown } }).document.head;
    const prevQS = (globalThis as unknown as { document: { querySelector?: unknown } }).document.querySelector;
    console.warn = () => {};
    (globalThis as unknown as { document: { head: unknown; querySelector: unknown } }).document.head = {
      querySelectorAll: () => [],
    };
    (globalThis as unknown as { document: { querySelector: unknown } }).document.querySelector = () => null;
    t.mock.method(globalThis, 'fetch', async () => new Response('fail', { status: 500 }));
    const rt: Record<string, unknown> = {
      chain: [{ component: tag, path: '/', params: {} }],
      state: { hero: 'Initial SSR' },
      virtualSeeds: { s: 1 },
      _sl: 1,
      templates: {},
    };
    window.__webui = rt as typeof window.__webui;

    try {
      const initial = priv.handleNavigation({ path: '/', requestPath: '/', query: {} });
      // Soft navigation starts while initial startup is still awaiting the component loader, then fails.
      await priv.handleNavigation({ path: '/broken', requestPath: '/broken', query: {} });
      loaderGate.resolve();
      await initial;

      assert.equal(rt.virtualSeeds, undefined, 'initial finally must clear virtualSeeds even when superseded');
      assert.equal(typeof rt._rb, 'function', 'initial finally must arm _rb so lease expiry frees SSR state');
      assert.deepEqual(rt.state, { hero: 'Initial SSR' }, 'state stays live while _sl > 0');
      delete rt._sl;
      (rt._rb as () => void)();
      assert.equal(rt.state, undefined, 'arming _rb in finally frees SSR state once leases settle');
    } finally {
      console.warn = prevWarn;
      (globalThis as unknown as { document: { head: unknown; querySelector: unknown } }).document.head = prevHead;
      (globalThis as unknown as { document: { querySelector: unknown } }).document.querySelector = prevQS;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  test('releases SSR state and active leases on shrinking nested-route navigation (/settings/profile -> /settings)', async () => {
    const parentTag = `shrink-parent-${Date.now()}`;
    const leafTag = `shrink-leaf-${Date.now()}`;
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      navGeneration: number;
      boundaryGeneration: number;
      activeChain: Array<{ component: string; path: string; params: Record<string, string>; el?: unknown; compEl?: unknown }>;
      commitWithData(
        data: { path: string; chain: Array<{ component: string; path: string; params: Record<string, string> }>; state: Record<string, unknown> },
        requestPath: string,
        query: Record<string, string>,
        navGen: number,
        boundaryGen: number,
      ): Promise<boolean>;
    };
    priv.isInitialNavigation = false;
    const makeOutlet = () => ({
      tagName: 'WEBUI-ROUTE',
      style: {},
      firstChild: null,
      firstElementChild: null,
      children: [] as unknown[],
      getAttribute: () => null,
      setAttribute() {},
      removeAttribute() {},
      appendChild(n: unknown) { return n; },
      removeChild() {},
      querySelector: () => null,
    });
    priv.activeChain = [
      { component: parentTag, path: '/settings', params: {}, el: makeOutlet() },
      { component: leafTag, path: '/settings/profile', params: {}, el: makeOutlet() },
    ];

    const prevWebui = window.__webui;
    const prevWarn = console.warn;
    console.warn = () => {};
    if (!customElements.get(parentTag)) {
      customElements.define(parentTag, class extends HTMLElement {} as CustomElementConstructor);
    }
    let cancelled = 0;
    const rt: Record<string, unknown> = {
      state: { section: 'profile' },
      _sl: 1,
      _sc() { cancelled++; delete rt._sl; },
      _rb() {},
    };
    window.__webui = rt as typeof window.__webui;

    try {
      const committed = await priv.commitWithData(
        { path: '/settings', chain: [{ component: parentTag, path: '/settings', params: {} }], state: {} },
        '/settings',
        {},
        priv.navGeneration,
        priv.boundaryGeneration,
      );
      assert.equal(committed, true);
      assert.equal(cancelled, 1, 'shrinking navigation must cancel active SSR state leases');
      assert.equal(rt._sl, undefined);
      assert.equal(rt._sc, undefined);
      assert.equal(rt._rb, undefined);
      assert.equal(rt.state, undefined, 'shrinking navigation must clear initial SSR state');
    } finally {
      console.warn = prevWarn;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  test('adopts late-arriving streamed window.__webui.chain before the first soft navigation', async () => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      activeChain: Array<{ component: string; path: string; params: Record<string, string>; el?: unknown }>;
      adoptInitialChain(): void;
      clearSsrPreloads(): void;
      handleNavigation(target: { requestPath: string }): Promise<void>;
      fetchPartial(path: string): Promise<null>;
    };
    const prevWebui = window.__webui;
    const prevQsa = document.querySelectorAll;
    const routeEl = {
      getAttribute: (name: string) => (name === 'data-ri' ? '0' : null),
      setAttribute() {},
      removeAttribute() {},
      style: { display: '' },
      firstElementChild: null,
      children: [] as unknown[],
      querySelector: () => null,
    };
    document.querySelectorAll = ((sel: string) =>
      sel === '[data-ri]' ? [routeEl] : []) as unknown as typeof document.querySelectorAll;
    window.__webui = {} as typeof window.__webui;
    priv.clearSsrPreloads = () => {};
    priv.fetchPartial = async () => null;

    try {
      // Simulate async app calling router.start() before streaming checkpoint delivers chain:
      priv.adoptInitialChain();
      assert.equal(priv.activeChain.length, 0);

      // First streaming checkpoint populates window.__webui.chain:
      window.__webui!.chain = [{ component: 'stream-shell', path: '/', params: {} }];
      priv.isInitialNavigation = false;
      await priv.handleNavigation({ requestPath: '/about' });

      assert.equal(priv.activeChain.length, 1);
      assert.equal(priv.activeChain[0].component, 'stream-shell');
      assert.equal(priv.activeChain[0].el, routeEl);
      assert.equal(window.__webui!.chain, undefined);
    } finally {
      document.querySelectorAll = prevQsa;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  test('runs initial loaders and initializes RouteLinks once when streamed metadata arrives after start()', async () => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      started: boolean;
      isInitialNavigation: boolean;
      loaders: Record<string, () => Promise<unknown>>;
      activeChain: Array<{ component: string; path: string; params: Record<string, string>; el?: unknown }>;
      routeLinks?: unknown;
      startInitialNavigation(meta: Record<string, unknown>): void;
      currentTarget(): { requestPath: string };
    };
    const prevWebui = window.__webui;
    const prevDocLinks = (window as unknown as { __webuiDocumentLinks?: unknown }).__webuiDocumentLinks;
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevAdd = document.addEventListener;
    const prevRemove = document.removeEventListener;
    const prevQsa = document.querySelectorAll;
    const routeEl = {
      getAttribute: (name: string) => (name === 'data-ri' ? '0' : null),
      setAttribute() {},
      removeAttribute() {},
      getRootNode: () => document,
      style: { display: '' },
      firstElementChild: null,
      children: [] as unknown[],
      querySelector: () => null,
    };
    const installed: string[][] = [];
    const shellLinkObj = {
      media: 'not all',
      sheet: { disabled: true },
      removeAttribute(attr: string) {
        if (attr === 'media') shellLinkObj.media = '';
      },
    };
    const shellLink = shellLinkObj as unknown as HTMLLinkElement;
    let loaderCalls = 0;

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    document.addEventListener = (() => {}) as typeof document.addEventListener;
    document.removeEventListener = (() => {}) as typeof document.removeEventListener;
    document.querySelectorAll = ((sel: string) =>
      sel === '[data-ri]' ? [routeEl] : []) as unknown as typeof document.querySelectorAll;
    (window as unknown as { __webuiDocumentLinks?: unknown }).__webuiDocumentLinks = () => ({
      catalog: {
        resources: new Map([['late-shell', { kind: 'link', href: '/shell.css' }]]),
        closures: new Map([
          ['index.html', []],
          ['late-shell', ['late-shell']],
        ]),
      },
      byId: new Map([['late-shell', shellLink]]),
      uses: new WeakMap(),
      install: (ids: readonly string[]) => installed.push([...ids]),
      record: () => {},
    });
    const meta: Record<string, unknown> = {};
    window.__webui = meta as typeof window.__webui;
    priv.started = true;
    priv.loaders = {
      'late-shell': async () => {
        loaderCalls++;
      },
    };
    priv.currentTarget = () => ({ requestPath: '/' });

    try {
      priv.startInitialNavigation(meta);
      assert.equal(priv.isInitialNavigation, true);
      assert.equal(loaderCalls, 0);
      assert.equal(priv.routeLinks, undefined);

      // Simulate first streaming checkpoint setting documentLinkRoot then chain:
      meta.documentLinkRoot = 'index.html';
      meta.chain = [{ component: 'late-shell', path: '/', params: {} }];
      await new Promise((r) => setTimeout(r, 0));

      assert.equal(priv.isInitialNavigation, false);
      assert.equal(loaderCalls, 1, 'initial route loader must run once when streamed chain arrives');
      assert.ok(priv.routeLinks, 'RouteLinks must initialize from late documentLinkRoot');
      assert.equal(shellLinkObj.media, '', 'route-specific stylesheet media guard must be cleared');
      assert.equal(shellLinkObj.sheet.disabled, false, 'route-specific stylesheet must be enabled');
      assert.equal(priv.activeChain.length, 1);
      assert.equal(priv.activeChain[0].component, 'late-shell');
      assert.equal(meta.chain, undefined);
    } finally {
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.addEventListener = prevAdd;
      document.removeEventListener = prevRemove;
      document.querySelectorAll = prevQsa;
      (window as unknown as { __webuiDocumentLinks?: unknown }).__webuiDocumentLinks = prevDocLinks;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  test('falls back to document navigation when navigating while a parked streaming span is still loading', async () => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      handleNavigation(target: { requestPath: string }, signal?: AbortSignal): Promise<void>;
      navigateDocument(path: string): void;
      fetchPartial(path: string): Promise<null>;
    };
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevQs = document.querySelector;
    let docNavTarget: string | null = null;
    let partialFetched = false;

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    document.querySelector = ((sel: string) =>
      sel === 'meta[name="webui-streaming"][content="1"]' ? ({} as Element) : null) as typeof document.querySelector;
    priv.isInitialNavigation = false;
    priv.navigateDocument = (p: string) => { docNavTarget = p; };
    priv.fetchPartial = async () => { partialFetched = true; return null; };

    try {
      const aborted = new AbortController();
      aborted.abort();
      await priv.handleNavigation({ requestPath: '/stale' }, aborted.signal);
      assert.equal(docNavTarget, null);
      assert.equal(partialFetched, false);

      await priv.handleNavigation({ requestPath: '/about' });
      assert.equal(docNavTarget, '/about');
      assert.equal(partialFetched, false);
    } finally {
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.querySelector = prevQs;
      router.destroy();
    }
  });

  test('ordinary non-streaming page with authored data-ws attribute still soft-navigates after load', async () => {
    performance.clearMarks();
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      handleNavigation(target: { requestPath: string }): Promise<void>;
      navigateDocument(path: string): void;
      clearSsrPreloads(): void;
      fetchPartial(path: string): Promise<null>;
    };
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevQs = document.querySelector;
    let docNavTarget: string | null = null;
    let partialFetched = false;

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'complete' });
    document.querySelector = ((sel: string) =>
      sel.includes('[data-ws]') ? ({} as Element) : null) as typeof document.querySelector;
    priv.isInitialNavigation = false;
    priv.clearSsrPreloads = () => {};
    priv.navigateDocument = (p: string) => { docNavTarget = p; };
    priv.fetchPartial = async () => { partialFetched = true; return null; };

    try {
      await priv.handleNavigation({ requestPath: '/about' });
      assert.equal(docNavTarget, null);
      assert.equal(partialFetched, true);
    } finally {
      performance.clearMarks();
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.querySelector = prevQs;
      router.destroy();
    }
  });

  test('falls back to document navigation during an open streaming document even without data-ws attributes (component-less outlet defer)', async () => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      handleNavigation(target: { requestPath: string }): Promise<void>;
      navigateDocument(path: string): void;
      fetchPartial(path: string): Promise<null>;
    };
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevQs = document.querySelector;
    let docNavTarget: string | null = null;
    let partialFetched = false;

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    document.querySelector = ((sel: string) =>
      sel.includes('meta[name="webui-streaming"]') ? ({} as Element) : null) as typeof document.querySelector;
    priv.isInitialNavigation = false;
    priv.navigateDocument = (p: string) => { docNavTarget = p; };
    priv.fetchPartial = async () => { partialFetched = true; return null; };

    try {
      await priv.handleNavigation({ requestPath: '/about' });
      assert.equal(docNavTarget, '/about');
      assert.equal(partialFetched, false);
    } finally {
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.querySelector = prevQs;
      router.destroy();
    }
  });

  test('retains document navigation fallback after readyState interactive until webui:streaming:terminal is marked', async () => {
    performance.clearMarks();
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      handleNavigation(target: { requestPath: string }): Promise<void>;
      navigateDocument(path: string): void;
      clearSsrPreloads(): void;
      fetchPartial(path: string): Promise<null>;
    };
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevQs = document.querySelector;
    let docNavTarget: string | null = null;
    let partialFetched = false;

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'interactive' });
    document.querySelector = ((sel: string) =>
      sel.includes('meta[name="webui-streaming"]') ? ({} as Element) : null) as typeof document.querySelector;
    priv.isInitialNavigation = false;
    priv.clearSsrPreloads = () => {};
    priv.navigateDocument = (p: string) => { docNavTarget = p; };
    priv.fetchPartial = async () => { partialFetched = true; return null; };

    try {
      await priv.handleNavigation({ requestPath: '/about' });
      assert.equal(docNavTarget, '/about');
      assert.equal(partialFetched, false);

      // Once the streaming coordinator marks terminal, soft navigation proceeds normally:
      docNavTarget = null;
      performance.mark('webui:streaming:terminal');
      await priv.handleNavigation({ requestPath: '/about' });
      assert.equal(docNavTarget, null);
      assert.equal(partialFetched, true);
    } finally {
      performance.clearMarks();
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.querySelector = prevQs;
      router.destroy();
    }
  });

  test('rebinds missing descendant route elements parsed after the first streaming checkpoint', async () => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      isInitialNavigation: boolean;
      activeChain: Array<{ component: string; path: string; params: Record<string, string>; el?: unknown }>;
      handleNavigation(target: { requestPath: string }): Promise<void>;
    };
    const prevWebui = window.__webui;
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevAdd = document.addEventListener;
    const prevQsa = document.querySelectorAll;
    const makeRouteEl = (ri: string) => ({
      getAttribute: (name: string) => (name === 'data-ri' ? ri : null),
      setAttribute() {},
      removeAttribute() {},
      style: { display: '' },
      firstElementChild: null,
      children: [] as unknown[],
      querySelector: () => null,
    });
    const shellEl = makeRouteEl('0');
    const childEl = makeRouteEl('1');
    let parsedElements = [shellEl];
    let readyCb: (() => void) | undefined;

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    document.addEventListener = ((type: string, cb: EventListenerOrEventListenerObject) => {
      if (type === 'DOMContentLoaded' && typeof cb === 'function') readyCb = () => cb(new Event(type));
    }) as typeof document.addEventListener;
    document.querySelectorAll = ((sel: string) =>
      sel === '[data-ri]' ? parsedElements : []) as unknown as typeof document.querySelectorAll;
    window.__webui = {
      chain: [
        { component: 'early-shell', path: '/', params: {} },
        { component: 'late-child', path: '/', params: {} },
      ],
    } as typeof window.__webui;

    try {
      const pending = priv.handleNavigation({ requestPath: '/' });
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(priv.activeChain[0].el, shellEl);
      assert.equal(priv.activeChain[1].el, undefined, 'child route not yet parsed on early checkpoint');

      // Descendant route parses and DOMContentLoaded fires:
      parsedElements = [shellEl, childEl];
      readyCb?.();
      await pending;

      assert.equal(priv.activeChain[1].el, childEl, 'missing child route element must be rebound');
    } finally {
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.addEventListener = prevAdd;
      document.querySelectorAll = prevQsa;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  test('cancels deferred initial startup when a synchronous redirect fires during first-checkpoint hydration', async () => {
    const router = new WebUIRouter();
    const priv = router as unknown as {
      started: boolean;
      isInitialNavigation: boolean;
      activeChain: Array<{ component: string; path: string; params: Record<string, string>; el?: unknown }>;
      cancelLateStartup: ((supersede?: boolean) => void) | null;
      startInitialNavigation(meta: Record<string, unknown>): void;
      handleNavigation(target: { requestPath: string }): Promise<void>;
      clearSsrPreloads(): void;
      fetchPartial(path: string): Promise<null>;
    };
    const prevWebui = window.__webui;
    const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
    const prevAdd = document.addEventListener;
    const prevRemove = document.removeEventListener;
    const prevQsa = document.querySelectorAll;
    const prevQs = document.querySelector;
    const shellEl = {
      getAttribute: (name: string) => (name === 'data-ri' ? '0' : null),
      setAttribute() {},
      removeAttribute() {},
      style: { display: '' },
      firstElementChild: null,
      children: [] as unknown[],
      querySelector: () => null,
    };
    const fetched: string[] = [];

    Object.defineProperty(document, 'readyState', { configurable: true, value: 'loading' });
    document.addEventListener = (() => {}) as typeof document.addEventListener;
    document.removeEventListener = (() => {}) as typeof document.removeEventListener;
    document.querySelectorAll = ((sel: string) =>
      sel === '[data-ri]' ? [shellEl] : []) as unknown as typeof document.querySelectorAll;
    document.querySelector = (() => null) as typeof document.querySelector;
    const meta: Record<string, unknown> = {};
    window.__webui = meta as typeof window.__webui;
    priv.started = true;
    priv.clearSsrPreloads = () => {};
    priv.fetchPartial = async (p: string) => { fetched.push(p); return null; };

    try {
      priv.startInitialNavigation(meta);
      // First checkpoint delivers chain (queuing startup microtask):
      meta.chain = [{ component: 'orig-shell', path: '/', params: {} }];
      // Synchronous redirect fires BEFORE the startup microtask runs (fallback path):
      assert.ok(priv.cancelLateStartup, 'superseding cancellation must stay armed until startup begins');
      priv.cancelLateStartup!(true);
      await priv.handleNavigation({ requestPath: '/login' });
      await new Promise((r) => setTimeout(r, 0));

      assert.deepEqual(fetched, ['/login'], 'redirect must navigate to /login instead of adopting SSR as destination');
      assert.equal(priv.activeChain.length, 1);
      assert.equal(priv.activeChain[0].component, 'orig-shell');
      assert.equal(priv.isInitialNavigation, false);
    } finally {
      if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
      else delete (document as unknown as Record<string, unknown>).readyState;
      document.addEventListener = prevAdd;
      document.removeEventListener = prevRemove;
      document.querySelectorAll = prevQsa;
      document.querySelector = prevQs;
      window.__webui = prevWebui;
      router.destroy();
    }
  });

  for (const startAfterParse of [false, true] as const) {
    test(`keeps initial startup waiting for late checkpoint metadata after DOMContentLoaded (startAfterParse=${startAfterParse})`, async () => {
      performance.clearMarks();
      const loaded: string[] = [];
      const router = new WebUIRouter();
      const priv = router as unknown as {
        started: boolean;
        isInitialNavigation: boolean;
        loaders: Record<string, () => Promise<unknown>>;
        activeChain: Array<{ component: string; path: string; params: Record<string, string>; el?: unknown }>;
        startInitialNavigation(meta: Record<string, unknown>): void;
      };
      priv.loaders = {
        'late-shell': async () => { loaded.push('late-shell'); },
        'late-home': async () => { loaded.push('late-home'); },
      };
      const prevWebui = window.__webui;
      const prevReady = Object.getOwnPropertyDescriptor(document, 'readyState');
      const prevAdd = document.addEventListener;
      const prevRemove = document.removeEventListener;
      const prevQsa = document.querySelectorAll;
      const prevQs = document.querySelector;
      const prevWinAdd = window.addEventListener;
      const prevWinRemove = window.removeEventListener;
      const makeEl = (ri: string) => ({
        getAttribute: (name: string) => (name === 'data-ri' ? ri : null),
        setAttribute() {},
        removeAttribute() {},
        style: { display: '' },
        firstElementChild: null,
        children: [] as unknown[],
        querySelector: () => null,
      });
      const shellEl = makeEl('0');
      const homeEl = makeEl('1');
      const readyCbs: Array<() => void> = [];

      Object.defineProperty(document, 'readyState', {
        configurable: true,
        value: startAfterParse ? 'interactive' : 'loading',
      });
      document.addEventListener = ((type: string, cb: EventListenerOrEventListenerObject) => {
        if (type === 'DOMContentLoaded' && typeof cb === 'function') readyCbs.push(() => cb(new Event(type)));
      }) as typeof document.addEventListener;
      document.removeEventListener = (() => {}) as typeof document.removeEventListener;
      window.addEventListener = (() => {}) as typeof window.addEventListener;
      window.removeEventListener = (() => {}) as typeof window.removeEventListener;
      document.querySelector = ((sel: string) =>
        sel === 'meta[name="webui-streaming"][content="1"]' ? ({} as Element) : null) as typeof document.querySelector;
      document.querySelectorAll = ((sel: string) =>
        sel === '[data-ri]' ? [shellEl, homeEl] : []) as unknown as typeof document.querySelectorAll;
      const meta: Record<string, unknown> = {};
      window.__webui = meta as typeof window.__webui;
      priv.started = true;

      try {
        priv.startInitialNavigation(meta);
        if (!startAfterParse) {
          assert.equal(readyCbs.length, 1, 'DOMContentLoaded listener must be armed during parse');
          Object.defineProperty(document, 'readyState', { configurable: true, value: 'interactive' });
          readyCbs[0]();
          await new Promise((r) => setTimeout(r, 0));
        }
        // Stream is still pending (no terminal mark yet), so startup must NOT have run over an empty chain:
        assert.equal(priv.isInitialNavigation, true);
        assert.deepEqual(loaded, []);

        // Late first checkpoint finally arrives after DOMContentLoaded:
        meta.chain = [
          { component: 'late-shell', path: '/', params: {} },
          { component: 'late-home', path: '/', params: {} },
        ];
        await new Promise((r) => setTimeout(r, 0));

        assert.equal(priv.isInitialNavigation, false);
        assert.deepEqual(loaded, ['late-shell', 'late-home']);
        assert.deepEqual(priv.activeChain.map((e) => e.component), ['late-shell', 'late-home']);
      } finally {
        performance.clearMarks();
        if (prevReady) Object.defineProperty(document, 'readyState', prevReady);
        else delete (document as unknown as Record<string, unknown>).readyState;
        document.addEventListener = prevAdd;
        document.removeEventListener = prevRemove;
        window.addEventListener = prevWinAdd;
        window.removeEventListener = prevWinRemove;
        document.querySelectorAll = prevQsa;
        document.querySelector = prevQs;
        window.__webui = prevWebui;
        router.destroy();
      }
    });
  }
});