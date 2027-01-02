// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

/**
 * `WebUIElement extends TemplateElement extends HTMLElement` at module scope,
 * so `HTMLElement`, `document`, and `window` must exist globally before the
 * module is evaluated — same mocking pattern as `template-element.test.ts`.
 */
Object.defineProperty(globalThis, 'HTMLElement', {
  value: class HTMLElement {
    tagName = '';
    isConnected = false;
    childNodes: unknown[] = [];
    shadowRoot = null;
    _attrs: Record<string, string> = {};

    hasAttribute(name: string): boolean {
      return Object.prototype.hasOwnProperty.call(this._attrs, name);
    }

    getAttribute(name: string): string | null {
      return Object.prototype.hasOwnProperty.call(this._attrs, name) ? this._attrs[name] : null;
    }

    setAttribute(name: string, value: string): void {
      this._attrs[name] = String(value);
    }

    removeAttribute(name: string): void {
      delete this._attrs[name];
    }
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'document', {
  value: {
    readyState: 'complete',
    querySelector() {
      return null;
    },
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'window', {
  value: {
    __webui: {},
    dispatchEvent(): boolean {
      return true;
    },
  },
  configurable: true,
});

const { WebUIElement, flush } = await import('./index.js');
const { resolveAotLazyHydrationMode } = await import('./element.js');
const {
  registerLazyHydrationCoordinator,
  __resetLazyHydrationContractForTests,
} = await import('./lazy-hydration-contract.js');
type LazyHydrationTarget = import('./lazy-hydration-contract.js').LazyHydrationTarget;
type LazyHydrationMode = import('./lazy-hydration-contract.js').LazyHydrationMode;
type AotComponentSpec = import('./element/aot-types.js').AotComponentSpec;
type TemplateMeta = import('./template-types.js').TemplateMeta;

/** A no-op coordinator implementation, overridable per test. */
function fakeCoordinator(
  overrides: Partial<{
    supportsLazyHydration(): boolean;
    observe(target: LazyHydrationTarget, mode: LazyHydrationMode): void;
    observeStreamed(
      target: LazyHydrationTarget,
      state: Record<string, unknown> | undefined,
      mode: LazyHydrationMode,
    ): void;
    disconnect(target: LazyHydrationTarget): void;
    isStreamedActivation(target: LazyHydrationTarget): boolean;
  }> = {},
) {
  return {
    supportsLazyHydration: () => true,
    observe: () => {},
    observeStreamed: () => {},
    disconnect: () => {},
    isStreamedActivation: () => false,
    ...overrides,
  };
}

/** Check whether the compiler work policy defers hydration for `el`. */
function shouldDefer(el: object, wp?: 1 | 2 | 3 | 4): boolean {
  return resolveAotLazyHydrationMode(
    el as Element,
    { r: { h: { h: '' }, m: 0, y: () => ({} as never), p: () => {} }, wp } as AotComponentSpec,
  ) !== undefined;
}

function withConsoleWarn<T>(run: (calls: unknown[][]) => T): T {
  const previousWarn = console.warn;
  const calls: unknown[][] = [];
  console.warn = (...args: unknown[]) => {
    calls.push(args);
  };
  try {
    return run(calls);
  } finally {
    console.warn = previousWarn;
  }
}

describe('WebUIElement — eager default', () => {
  test('an ordinary component never defers, even with a coordinator installed', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(fakeCoordinator());

    class EagerItem extends WebUIElement {}
    const el = new EagerItem();
    assert.equal(shouldDefer(el), false);
  });

  test('an ordinary component skips coordinator disconnect bookkeeping', () => {
    __resetLazyHydrationContractForTests();
    let disconnectCalls = 0;
    registerLazyHydrationCoordinator(
      fakeCoordinator({
        disconnect: () => {
          disconnectCalls++;
        },
      }),
    );

    class EagerItem extends WebUIElement {}
    const el = new EagerItem();
    el.disconnectedCallback();
    assert.equal(disconnectCalls, 0);
  });
});

describe('WebUIElement — compiler-owned work policy', () => {
  test('defers lazy hydration once the optional coordinator is installed and supported', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(fakeCoordinator());

    class LazyItem extends WebUIElement {}
    const el = new LazyItem();
    assert.equal(shouldDefer(el, 1), true);
  });

  test('defers the combined offscreen policy through the same coordinator', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(fakeCoordinator());

    class OffscreenItem extends WebUIElement {}
    const el = new OffscreenItem();
    assert.equal(shouldDefer(el, 2), true);
  });

  test('interaction policy hydrates eagerly once its deferred module loads', () => {
    __resetLazyHydrationContractForTests();

    class InteractionItem extends WebUIElement {}
    const el = new InteractionItem();
    assert.equal(shouldDefer(el, 3), false);
  });

  test('combined render and interaction policy hydrates eagerly after loading', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(fakeCoordinator());

    class InteractionItem extends WebUIElement {}
    const el = new InteractionItem();
    assert.equal(shouldDefer(el, 4), false);
  });

  test('falls back to eager, without warning, when the coordinator reports no browser support', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(
      fakeCoordinator({ supportsLazyHydration: () => false }),
    );

    class LazyItem extends WebUIElement {}

    withConsoleWarn((calls) => {
      const el = new LazyItem();
      assert.equal(shouldDefer(el, 1), false);
      assert.equal(calls.length, 0, 'missing IntersectionObserver support is an expected fallback, not a misconfiguration');
    });
  });

  test('falls back to eager and warns once when the optional entry was never installed', () => {
    __resetLazyHydrationContractForTests();

    class LazyItem extends WebUIElement {}

    withConsoleWarn((calls) => {
      const first = new LazyItem();
      assert.equal(shouldDefer(first, 1), false);
      assert.equal(calls.length, 1, 'a missing optional entry warns in development');
      assert.match(String(calls[0][0]), /lazy-hydration\.js/);

      const second = new LazyItem();
      assert.equal(shouldDefer(second, 1), false);
      assert.equal(calls.length, 1, 'the missing-entry warning fires at most once per session');
    });
  });
});

describe('WebUIElement — w-hydrate="eager" SSR escape hatch', () => {
  test('forces synchronous hydration for one instance, without touching the coordinator', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(
      fakeCoordinator({
        observe: () => {
          throw new Error('must not observe an eager-escaped instance');
        },
      }),
    );

    class LazyItem extends WebUIElement {}
    const el = new LazyItem();
    (el as unknown as { setAttribute(n: string, v: string): void }).setAttribute('w-hydrate', 'eager');
    assert.equal(shouldDefer(el, 1), false);
  });

  test('does not warn about a missing optional entry — the override makes eager intentional', () => {
    __resetLazyHydrationContractForTests();

    class LazyItem extends WebUIElement {}
    const el = new LazyItem();
    (el as unknown as { setAttribute(n: string, v: string): void }).setAttribute('w-hydrate', 'eager');

    withConsoleWarn((calls) => {
      assert.equal(shouldDefer(el, 1), false);
      assert.equal(calls.length, 0);
    });
  });

  test('is ignored for any value other than the exact string "eager"', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(fakeCoordinator());

    class LazyItem extends WebUIElement {}
    const el = new LazyItem();
    (el as unknown as { setAttribute(n: string, v: string): void }).setAttribute('w-hydrate', 'Eager');
    assert.equal(shouldDefer(el, 1), true, 'a near-miss value must not silently opt an instance out');
  });

  test('w-render="eager" disables the complete offscreen policy', () => {
    __resetLazyHydrationContractForTests();
    registerLazyHydrationCoordinator(fakeCoordinator());

    class OffscreenItem extends WebUIElement {}
    const el = new OffscreenItem();
    el.setAttribute('w-render', 'eager');
    assert.equal(shouldDefer(el, 2), false);
  });

  test('ordinary eager components never read the w-hydrate attribute', () => {
    __resetLazyHydrationContractForTests();

    class EagerItem extends WebUIElement {}
    const el = new EagerItem();
    let read = false;
    (el as unknown as { getAttribute(n: string): string | null }).getAttribute = (name: string) => {
      if (name === 'w-hydrate') read = true;
      return null;
    };
    assert.equal(shouldDefer(el), false);
    assert.equal(read, false, 'compiler metadata must short-circuit before any attribute lookup');
  });
});

describe('WebUIElement.$whenRendered', () => {
  test('supports guarded callbacks with narrowed return types', async () => {
    const { installRenderCompletionRuntime } = await import('./render-completion-entry.js');
    installRenderCompletionRuntime();
    class Panel extends WebUIElement {}
    const el = new Panel();
    const plain: Promise<void> = el.$whenRendered();
    let invoked = false;
    const guardedVoid: Promise<void> = el.$whenRendered(() => { invoked = true; });
    const guardedValue: Promise<boolean | undefined> = el.$whenRendered(() => true);
    const guardedAsync: Promise<number | undefined> = el.$whenRendered(async () => 7);

    let abandoned = false;
    void plain.then(() => { abandoned = true; }, () => { abandoned = true; });
    assert.equal(await guardedVoid, undefined);
    assert.equal(await guardedValue, undefined);
    assert.equal(await guardedAsync, undefined);
    assert.equal(invoked, false);
    await new Promise(resolve => setTimeout(resolve, 0));
    assert.equal(abandoned, false);
  });
});

describe('WebUIElement — pre-upgrade own property capture', () => {
  test('captures non-enumerable own properties and tracks detached post-upgrade writes on undecorated template roots', async () => {
    const tag = 'pre-upgrade-non-enum';
    const { registerAotTemplates } = await import('./element.js');
    registerAotTemplates({
      [tag]: {
        tr: ['title', 'hiddenProp'],
        r: { h: { h: '<p></p>' }, m: 0, y: () => ({} as never), p: () => {} },
      },
    });

    let isDefined = false;
    const BaseHTMLElement = globalThis.HTMLElement;
    let seedOnConstruct: ((inst: Record<string, unknown>) => void) | undefined;
    const origCtor = BaseHTMLElement;

    // Seed pre-upgrade own properties on `this` inside `HTMLElement` before `WebUIElement`'s constructor body runs,
    // matching how the browser upgrades an existing DOM node carrying pre-upgrade expandos.
    const HookedHTMLElement = class extends origCtor {
      constructor() {
        super();
        seedOnConstruct?.(this as unknown as Record<string, unknown>);
      }
    };
    const origProto = Object.getPrototypeOf(WebUIElement);
    Object.setPrototypeOf(WebUIElement, HookedHTMLElement);
    try {
      class PlainRoot extends WebUIElement {
        title = 'Default Constructor Field';
      }

      seedOnConstruct = (inst) => {
        inst.localName = tag;
        inst.tagName = tag.toUpperCase();
        inst.matches = (sel: string) => sel === ':defined' && isDefined;
        inst.title = 'Pre-Upgrade Title';
        Object.defineProperty(inst, 'hiddenProp', {
          value: 'Non-Enum Value',
          enumerable: false,
          configurable: true,
          writable: true,
        });
      };

      const el = new PlainRoot() as unknown as Record<string, unknown>;
      const pu = el.$pu as Record<string, unknown>;
      assert.equal(pu.title, 'Pre-Upgrade Title', 'pre-:defined class field default must not clobber pre-upgrade write');
      assert.equal(pu.hiddenProp, 'Non-Enum Value', 'non-enumerable own property must be captured in $pu');

      // Once `:defined` is true (detached post-upgrade write before connectedCallback), write MUST win!
      isDefined = true;
      el.title = 'Post-Upgrade Detached Write';
      assert.equal(pu.title, 'Post-Upgrade Detached Write');
      assert.equal(el.title, 'Post-Upgrade Detached Write');
    } finally {
      Object.setPrototypeOf(WebUIElement, origProto);
    }
  });
});

describe('WebUIElement — event listener modifiers and Light DOM root events', () => {
  test('wires default, capture, passive, and capture+passive element and root listeners and removes with matching capture flag', async () => {
    const { _ev, _vw } = await import('./element/dom.js');
    type RecordedCall = { type: string; listener: EventListenerObject; options: unknown };
    const added: RecordedCall[] = [];
    const removed: RecordedCall[] = [];
    const makeNode = () => ({
      nodeType: 1,
      addEventListener(type: string, listener: EventListenerObject, options?: unknown) {
        added.push({ type, listener, options });
      },
      removeEventListener(type: string, listener: EventListenerObject, options?: unknown) {
        removed.push({ type, listener, options });
      },
    });

    class ListHost extends WebUIElement {
      calls: string[] = [];
      override addEventListener(type: string, listener: EventListenerOrEventListenerObject, options?: boolean | AddEventListenerOptions): void {
        added.push({ type, listener: listener as EventListenerObject, options });
      }
      override removeEventListener(type: string, listener: EventListenerOrEventListenerObject, options?: boolean | EventListenerOptions): void {
        removed.push({ type, listener: listener as EventListenerObject, options });
      }
      onPlain(ev: unknown): void { this.calls.push(`plain:${(ev as { tag: string }).tag}`); }
      onFocusCapture(ev: unknown): void { this.calls.push(`capture:${(ev as { tag: string }).tag}`); }
      onWheelPassive(): void { this.calls.push('passive'); }
      onScrollBoth(): void { this.calls.push('both'); }
      onRootClick(ev: unknown): void { this.calls.push(`root:${(ev as { rowId: number }).rowId}`); }
    }

    const host = new ListHost();
    const targetA = makeNode() as unknown as Node;
    const targetB = makeNode() as unknown as Node;
    const view = _vw(null, undefined, undefined, 0, 0, 0, () => {});
    _ev(host, view, targetA, 'click', 'onPlain', 1, 0, undefined);
    _ev(host, view, targetA, 'focus', 'onFocusCapture', 1, 1, undefined);
    _ev(host, view, targetB, 'wheel', 'onWheelPassive', 0, 2, undefined);
    _ev(host, view, targetB, 'scroll', 'onScrollBoth', 0, 3, undefined);
    _ev(host, view, host, 'click', 'onRootClick', 1, 1, undefined);

    assert.equal(added.length, 5);
    assert.equal(added[0].type, 'click');
    assert.equal(added[0].options, undefined);
    assert.equal(added[1].type, 'focus');
    assert.equal(added[1].options, true);
    assert.equal(added[2].type, 'wheel');
    assert.deepEqual(added[2].options, { capture: false, passive: true });
    assert.equal(added[3].type, 'scroll');
    assert.deepEqual(added[3].options, { capture: true, passive: true });
    assert.equal(added[4].type, 'click');
    assert.equal(added[4].options, true);

    // Simulate single host-root listener handling 200 Light DOM rows with 1 listener
    for (let row = 0; row < 200; row++) {
      added[4].listener.handleEvent({ rowId: row } as unknown as Event);
    }
    assert.equal(host.calls.length, 200);
    assert.equal(host.calls[0], 'root:0');
    assert.equal(host.calls[199], 'root:199');

    // Teardown via $destroy() must pass matching boolean capture flags to removeEventListener
    (host as unknown as { $r: unknown }).$r = view;
    host.$destroy();
    assert.equal(removed.length, 5);
    assert.equal(removed[0].options, false);
    assert.equal(removed[1].options, true);
    assert.equal(removed[2].options, false);
    assert.equal(removed[3].options, true);
    assert.equal(removed[4].options, true);
  });
});

describe('WebUIElement.$flush and top-level flush()', () => {
  test('exposes $flush as an overridable prototype method and no-ops cleanly on unmounted elements', () => {
    let overrideCalls = 0;
    class FlushHost extends WebUIElement {
      override $flush(): void {
        overrideCalls++;
        super.$flush();
      }
    }
    const host = new FlushHost();
    assert.equal(typeof WebUIElement.prototype.$flush, 'function');
    assert.equal(Object.hasOwn(host, '$flush'), false, '$flush must live on prototype, not per instance');
    assert.doesNotThrow(() => host.$flush());
    assert.equal(overrideCalls, 1);
    assert.doesNotThrow(() => flush());
  });
});

describe('downstream Step 3 regressions', () => {
  test('style-catalog accepts unbundled AOT closures when SSR already registered a consolidated bundle', async () => {
    const { registerComponentStyleCatalog, existingCatalogFor } = await import('./element/style-catalog.js');
    const doc = {} as Document;
    registerComponentStyleCatalog({
      version: 1,
      strategy: 'link',
      resources: {
        'frame0-bundle': { kind: 'link', href: '/frame0.css', members: ['mail-app', 'o-button'] },
      },
      closures: { 'mail-app': ['frame0-bundle'] },
    }, doc);
    assert.doesNotThrow(() => {
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'link',
        resources: {
          'mail-app': { kind: 'link', href: '/mail-app.css' },
          'o-button': { kind: 'link', href: '/o-button.css' },
        },
        closures: { 'mail-app': ['mail-app', 'o-button'] },
      }, doc);
    });
    assert.deepEqual(existingCatalogFor(doc)?.closures.get('mail-app'), ['frame0-bundle']);
  });

  test('$prefetch resolves a Promise<void> and matches dotted paths against root lazyMeta.p', async () => {
    const { _rll } = await import('./element/lazy-aot.js');
    let loaded = 0;
    _rll([[
      'ctx-host::lazy:@0',
      async () => {
        loaded++;
        return { register() {} };
      },
      ['ctxMenu'],
    ]]);
    class CtxHost extends WebUIElement {
      override localName = 'ctx-host';
    }
    const host = new CtxHost();
    const res = host.$prefetch('ctxMenu.open');
    assert.equal(typeof res?.then, 'function');
    await res;
    assert.equal(loaded, 1);
  });

  test('noopAotHost implements STREAMING_BOUNDARY_ACTIVATE returning ACTIVATION_STATIC_HOST_OPT_OUT', async () => {
    const { staticHosts } = await import('./static-hosts.js');
    const { bindAotStaticHostBridge } = await import('./static-hosts-contract.js');
    const { aotRegistry } = await import('./element/registry.js');
    const {
      ACTIVATION_STATIC_HOST_OPT_OUT,
      STREAMING_BOUNDARY_ABANDON,
      STREAMING_BOUNDARY_ACTIVATE,
    } = await import('./streaming-mode.js');
    const defined = new Map<string, CustomElementConstructor>();
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defined.get(t),
        define: (t: string, c: CustomElementConstructor) => { defined.set(t, c); },
      },
    });
    try {
      bindAotStaticHostBridge({
        Base: HTMLElement,
        define: () => {},
        mount: () => {},
        prime: () => {},
        attrRoot: () => undefined,
        hasPending: () => false,
        setHook: () => {},
      });
      aotRegistry.set('empty-stream-host', {
        th: 1,
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never) },
      } as never);
      staticHosts();
      const Ctor = defined.get('empty-stream-host') as (new () => HTMLElement & {
        [STREAMING_BOUNDARY_ACTIVATE](): number;
        [STREAMING_BOUNDARY_ABANDON](): void;
      }) | undefined;
      assert.ok(Ctor, 'empty scriptless host should be defined');
      const el = new Ctor!();
      assert.equal(typeof el[STREAMING_BOUNDARY_ACTIVATE], 'function');
      assert.equal(el[STREAMING_BOUNDARY_ACTIVATE](), ACTIVATION_STATIC_HOST_OPT_OUT);
      assert.equal(typeof el[STREAMING_BOUNDARY_ABANDON], 'function');
      assert.doesNotThrow(() => el[STREAMING_BOUNDARY_ABANDON]());
    } finally {
      aotRegistry.delete('empty-stream-host');
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
    }
  });

  test('aotUpgradeDeferHook defers child custom-element upgrades until after SSR lazy _y0_r commits', async () => {
    const { aotUpgradeDeferHook } = await import('./element/lazy-contract.js');
    const { registerAotTemplates } = await import('./element.js');
    const { aotRegistry, aotRuntimeReady, setAotRuntimeReady } = await import('./element/registry.js');
    assert.equal(typeof aotUpgradeDeferHook, 'function');
    const defined: string[] = [];
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevReady = aotRuntimeReady;
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: () => undefined,
        define: (t: string) => { defined.push(t); },
      },
    });
    try {
      setAotRuntimeReady(true);
      aotUpgradeDeferHook!(1);
      class DeferredLazyChild extends WebUIElement {}
      DeferredLazyChild.define('deferred-lazy-child');
      registerAotTemplates({
        'deferred-lazy-child': {
          r: { h: { h: '<span></span>' }, m: () => ({} as never), y: () => ({} as never) },
        } as never,
      });
      // Child must NOT upgrade while SSR lazy parent is still loading before _y0_r runs.
      assert.deepEqual(defined, []);
      aotUpgradeDeferHook!(-1);
      // Once _y0_r commits and releases the defer hook, child upgrades with parent :props queued.
      assert.deepEqual(defined, ['deferred-lazy-child']);
    } finally {
      aotRegistry.delete('deferred-lazy-child');
      setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
    }
  });

  test('_cl, _re, _ro, _rso, _hk, _ho helpers and bounded tplCache eviction', async () => {
    const { _cl, _clf, _hk, _ho, _re, _ro, _rso, aotRegistry } = await import('./element/dom.js');
    // 1. _cl builds standard Link ComponentStyles with and without chunk members
    const catalog = _cl('pane-view', [
      '_tier-frame0', '_tier-frame0.abc.webui.css', ['pane-view', 'o-button'],
      'extra', 'extra.def.webui.css',
    ]);
    assert.equal(catalog.version, 1);
    assert.equal(catalog.strategy, 'link');
    assert.deepEqual(catalog.closures, { 'pane-view': ['_tier-frame0', 'extra'] });
    assert.deepEqual(catalog.resources['_tier-frame0'], {
      kind: 'link',
      href: '_tier-frame0.abc.webui.css',
      members: ['pane-view', 'o-button'],
    });
    assert.deepEqual(catalog.resources.extra, { kind: 'link', href: 'extra.def.webui.css' });

    // 2. _re registers a shared empty static-host spec
    _re('empty-placeholder-a');
    _re('empty-placeholder-b');
    try {
      const specA = aotRegistry.get('empty-placeholder-a');
      const specB = aotRegistry.get('empty-placeholder-b');
      assert.ok(specA && specA === specB && specA.th === 1 && specA.nb === 1 && specA.r.h.h === '');
    } finally {
      aotRegistry.delete('empty-placeholder-a');
      aotRegistry.delete('empty-placeholder-b');
    }

    // 3. _ro / _rso / _hk / _ho parity across complete, partial, unknown, and primitive roots
    class ProbeHost extends WebUIElement {
      pane: unknown = { a: 1 };
    }
    const host = new ProbeHost();
    host.$ts = { partial: { x: 42 }, prim: 'hello' };
    host.$pr = new Set(['partial']);
    assert.deepEqual(_ro(host, 'pane'), { a: 1 });
    assert.equal(_ro(host, 'prim'), undefined);
    assert.equal(_hk(host, undefined, 'pane'), 2);
    assert.equal(_hk(host, undefined, 'partial'), 1);
    assert.equal(_hk(host, undefined, 'missing'), 0);
    assert.equal(_ho(_ro(host, 'partial'), 'x'), true);
    assert.equal(_ho(_ro(host, 'partial'), 'y'), false);
    assert.equal(_ho(undefined, 'x'), false);
    const scope = { n: 'row', v: { id: 'r1' }, k: true, pr: true };
    assert.deepEqual(_rso(host, scope, 'row'), { id: 'r1' });
    assert.equal(_hk(host, scope, 'row'), 1);
    host.$x = true;
    assert.equal(_hk(host, scope, 'row'), 2);
    host.$x = false;

    // 4. Bounded tplCache evicts oldest parsed template after 64 distinct boxes
    let creates = 0;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const fakeDoc = {
      createElement: () => {
        creates++;
        return { content: { id: creates } };
      },
      importNode: (frag: unknown) => frag,
    };
    Object.defineProperty(globalThis, 'document', { configurable: true, value: fakeDoc });
    try {
      const boxes = Array.from({ length: 66 }, (_, i) => ({ h: `<span>${i}</span>` }));
      for (const box of boxes) _clf(box, fakeDoc as unknown as Document, null, 0);
      assert.equal(creates, 66);
      // Last box is still cached (no new template creation)
      _clf(boxes[65], fakeDoc as unknown as Document, null, 0);
      assert.equal(creates, 66);
      // Oldest box (index 0) was evicted after >64 entries and re-parses cleanly
      _clf(boxes[0], fakeDoc as unknown as Document, null, 0);
      assert.equal(creates, 67);
    } finally {
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('lazy-aot removes document intent listeners once all intent regions register', async () => {
    const { _rll, _rlz } = await import('./element/lazy-aot.js');
    const { lazyAotEngine } = await import('./element/lazy-contract.js');
    const prevDoc = (globalThis as { document?: unknown }).document;
    const added: string[] = [];
    const removed: string[] = [];
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        activeElement: null,
        addEventListener: (t: string) => { added.push(t); },
        removeEventListener: (t: string) => { removed.push(t); },
      },
    });
    try {
      _rll([[
        'intent-host::lazy:@0',
        async () => ({ register() {} }),
        ['open'],
        0,
        0,
        1,
      ]]);
      lazyAotEngine!.a({ contains: () => false } as unknown as Element, ['intent-host::lazy:@0']);
      assert.deepEqual(added, ['pointerover', 'focusin', 'touchstart', 'pointerdown']);
      assert.deepEqual(removed, []);
      _rlz('intent-host::lazy:@0', {
        h: { h: '' },
        m: () => ({} as never),
        y: () => ({} as never),
        p: () => {},
      });
      assert.deepEqual(removed, ['pointerover', 'focusin', 'touchstart', 'pointerdown']);
    } finally {
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('_rb batches route registrations so all specs enter aotRegistry before any component defines or upgrades', async () => {
    // Without _rb batching, registering a child before its parent upgrades the child
    // while the parent is absent from aotRegistry, bypassing findUnreadyAncestor()
    // and causing premature hydration of prop-guarded SSR branches.
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const prevReady = regMod.aotRuntimeReady;
    const seenParentInRegistry: boolean[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    regMod.setAotRuntimeReady(true);
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defs.get(t),
        define: (t: string, c: CustomElementConstructor) => {
          if (t === 'a-pf-child') seenParentInRegistry.push(regMod.aotRegistry.has('z-pf-parent'));
          defs.set(t, c);
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        location: { pathname: '/' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent() { return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    try {
      class AChild extends mod.WebUIElement {}
      class ZParent extends mod.WebUIElement {}
      AChild.define('a-pf-child');
      ZParent.define('z-pf-parent');
      const noop = () => {};
      const mkSpec = () => ({
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop },
        bs: [{ h: '' }],
      });
      domMod._rb(() => {
        // Even if child registers first, _rb defers upgrades until parent is also in aotRegistry
        domMod._r1('a-pf-child', mkSpec(), undefined, 'b1');
        domMod._r1('z-pf-parent', mkSpec(), undefined, 'b1');
      });
      assert.deepEqual(
        seenParentInRegistry,
        [true],
        'parent spec must already be in aotRegistry when child defines so findUnreadyAncestor defers child hydration',
      );
    } finally {
      regMod.aotRegistry.delete('z-pf-parent');
      regMod.aotRegistry.delete('a-pf-child');
      regMod.pendingDefinitions.delete('z-pf-parent');
      regMod.pendingDefinitions.delete('a-pf-child');
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('startRuntime runs two-phase activation: synchronous entry + webui:entry-hydrated, then atomic route batch + staticHosts + webui:hydration-complete', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lifeMod = await import('./lifecycle.js');
    const prevReady = regMod.aotRuntimeReady;
    const events: string[] = [];
    const marks: string[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const prevPerf = (globalThis as { performance?: unknown }).performance;
    const bag: { state?: Record<string, unknown>; _sl?: number; _rb?: () => void } = {
      state: { hero: 'ssr' },
    };
    regMod.setAotRuntimeReady(false);
    lifeMod.__resetLifecycleForTests();
    Object.defineProperty(globalThis, 'location', {
      configurable: true,
      value: { pathname: '/search' },
    });
    Object.defineProperty(globalThis, 'performance', {
      configurable: true,
      value: {
        mark: (name: string) => { marks.push(name); },
        measure() {},
        getEntriesByType: () => [],
      },
    });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defs.get(t),
        define: (t: string, c: CustomElementConstructor) => {
          events.push(`define:${t}`);
          defs.set(t, c);
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: bag,
        location: { pathname: '/search' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent: (ev: Event) => { events.push(`event:${ev.type}`); return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    let resolveRoute!: () => void;
    const routeGate = new Promise<void>((r) => { resolveRoute = r; });
    try {
      class AppShell extends mod.WebUIElement {}
      class SearchPage extends mod.WebUIElement {}
      AppShell.define('ab-shell');
      SearchPage.define('ab-page');
      const noop = () => {};
      const mkSpec = () => ({
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop },
        bs: [{ h: '' }],
      });
      mod.startRuntime({
        client: () => {
          domMod._r1('ab-shell', mkSpec(), undefined, 'b1');
        },
        staticHosts: () => {
          events.push('static-hosts');
        },
        aotRoutes: async () => {
          await routeGate;
          domMod._r1('ab-page', mkSpec(), undefined, 'b1');
          return true;
        },
      });
      // Phase 1: entry shell defines synchronously and emits webui:entry-hydrated + mark
      // while route components, staticHosts, SSR lease, and webui:hydration-complete stay open.
      assert.deepEqual(events, ['define:ab-shell', 'event:webui:entry-hydrated']);
      assert.ok(marks.includes('webui:hydrate:entry'), `expected webui:hydrate:entry mark (got: ${JSON.stringify(marks)})`);
      assert.equal(bag._sl, 1, 'SSR state lease must remain held while initial aotRoutes is pending');

      // Phase 2: once aotRoutes resolves, route defines atomically, then hydration-complete fires,
      // and staticHosts runs afterward on its deferred timer.
      resolveRoute();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      assert.deepEqual(events, [
        'define:ab-shell',
        'event:webui:entry-hydrated',
        'define:ab-page',
        'event:webui:hydration-complete',
      ]);
      assert.equal(bag._sl, undefined, 'SSR state lease must release after Phase 2 settles');
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(events, [
        'define:ab-shell',
        'event:webui:entry-hydrated',
        'define:ab-page',
        'event:webui:hydration-complete',
        'static-hosts',
      ]);
    } finally {
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      regMod.aotRegistry.delete('ab-shell');
      regMod.aotRegistry.delete('ab-page');
      regMod.pendingDefinitions.delete('ab-shell');
      regMod.pendingDefinitions.delete('ab-page');
      regMod.setAotRuntimeReady(prevReady);
      lifeMod.__resetLifecycleForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
      Object.defineProperty(globalThis, 'performance', { configurable: true, value: prevPerf });
    }
  });

  test('upgradeDefer retains window.__webui.state via _sl lease until deferred definitions flush', async () => {
    // When an SSR-active <if lazy> region holds upgradeDefer > 0, route components
    // calling Class.define() park in deferredRegistrations. Without holding _sl,
    // router startup deletes window.__webui.state before the deferred class defines,
    // starving it of SSR bootstrap state.
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lazyContract = await import('./element/lazy-contract.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const defs = new Map<string, CustomElementConstructor>();
    let stateSeenAtDefine: unknown = 'not-defined';
    const bag: { state?: Record<string, unknown>; _sl?: number; _rb?: () => void } = {
      state: { selectedMessages: [{ id: 'm1', hasAttachment: true }] },
    };
    regMod.setAotRuntimeReady(true);
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defs.get(t),
        define: (t: string, c: CustomElementConstructor) => {
          if (t === 'def-thread-page') stateSeenAtDefine = bag.state;
          defs.set(t, c);
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: bag,
        location: { pathname: '/mail/inbox/id/thread-99' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent() { return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    try {
      const noop = () => {};
      const mkSpec = () => ({
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop },
        bs: [{ h: '' }],
      });
      domMod._r1('def-thread-page', mkSpec(), undefined, 'b1');
      // 1. SSR-active lazy region enters upgradeDefer (+1)
      lazyContract.aotUpgradeDeferHook!(1);
      // 2. Route component module loads & parks its define() while deferred
      class DefThreadPage extends mod.WebUIElement {}
      DefThreadPage.define('def-thread-page');
      assert.equal(defs.has('def-thread-page'), false, 'class should stay parked while upgradeDefer > 0');
      // 3. Router initial-navigation finally block runs while class is still parked
      if (bag._sl) bag._rb = () => { if (!bag._sl) delete bag.state; };
      else delete bag.state;
      assert.ok(bag.state !== undefined, 'window.__webui.state must be retained via _sl while upgradeDefer > 0');
      // 4. SSR-active lazy region finishes (-1): deferred class defines WITH state alive, then _rb frees state
      lazyContract.aotUpgradeDeferHook!(-1);
      assert.deepEqual(stateSeenAtDefine, { selectedMessages: [{ id: 'm1', hasAttachment: true }] });
      assert.equal(bag.state, undefined, 'window.__webui.state must be released once deferred definitions finish');
      assert.equal(bag._sl, undefined, '_sl must be cleared once upgradeDefer reaches 0');
    } finally {
      regMod.aotRegistry.delete('def-thread-page');
      regMod.pendingDefinitions.delete('def-thread-page');
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('startRuntime waits for matching routeLoaders even when preloaded aotRoutes resolves first (single-batch, zero-deadlock)', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const prevReady = regMod.aotRuntimeReady;
    const events: string[] = [];
    const loaded: string[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    regMod.setAotRuntimeReady(false);
    Object.defineProperty(globalThis, 'location', {
      configurable: true,
      value: { pathname: '/items/42' },
    });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defs.get(t),
        define: (t: string, c: CustomElementConstructor) => {
          events.push(`define:${t}`);
          defs.set(t, c);
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: {
          chain: [{ component: 'sb-shell' }, { component: 'sb-detail' }],
        },
        location: { pathname: '/items/42' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent() { return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        // `sb-list` is in the Light DOM, `sb-detail` is matched via `chain` (e.g. Shadow DOM),
        // `sb-broken` is present but rejects, and `sb-other` is absent and must NOT be loaded.
        querySelector: (sel: string) => (sel === 'sb-list' || sel === 'sb-broken' ? ({} as Element) : null),
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    let resolveList!: () => void;
    let resolveDetail!: () => void;
    const listGate = new Promise<void>((r) => { resolveList = r; });
    const detailGate = new Promise<void>((r) => { resolveDetail = r; });
    try {
      class SbShell extends mod.WebUIElement {}
      SbShell.define('sb-shell');
      const noop = () => {};
      const mkSpec = () => ({
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop },
        bs: [{ h: '' }],
      });

      const composed = mod.withRouteLoaders(
        async () => {
          domMod._r1('sb-list', mkSpec(), undefined, 'b1');
          domMod._r1('sb-detail', mkSpec(), undefined, 'b1');
          events.push('aotRoutes:done');
          return true;
        },
        {
          'sb-list': async () => {
            loaded.push('sb-list');
            await listGate;
            class SbList extends mod.WebUIElement {}
            SbList.define('sb-list');
          },
          'sb-detail': async () => {
            loaded.push('sb-detail');
            await detailGate;
            class SbDetail extends mod.WebUIElement {}
            SbDetail.define('sb-detail');
          },
          'sb-broken': async () => {
            loaded.push('sb-broken');
            throw new Error('simulated network error');
          },
          'sb-other': async () => {
            loaded.push('sb-other');
          },
        },
      );

      mod.startRuntime({
        client: () => {
          domMod._r1('sb-shell', mkSpec(), undefined, 'b1');
        },
        // Preloaded aotRoutes resolves immediately BEFORE authored routeLoaders finish:
        aotRoutes: composed,
      });

      // Let preloaded aotRoutes settle while routeLoaders are still in flight:
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(
        loaded.sort(),
        ['sb-broken', 'sb-detail', 'sb-list'],
        `only active DOM/chain routeLoaders must start (got: ${JSON.stringify(loaded)})`,
      );
      // Phase 1 hydrated entry shell immediately, while BOTH route components stay parked
      // until all matching routeLoaders settle (no piecemeal Phase 2 hydration).
      assert.deepEqual(
        events,
        ['aotRoutes:done', 'define:sb-shell'],
        `route components must NOT define piecemeal while sibling routeLoaders are in flight (got: ${JSON.stringify(events)})`,
      );

      // Once both route loaders settle (and despite sb-broken rejecting), route components hydrate together:
      resolveList();
      resolveDetail();
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(events, ['aotRoutes:done', 'define:sb-shell', 'define:sb-list', 'define:sb-detail']);

      // Subsequent soft-navigation calls delegate directly to aotRoutes without re-running loaders:
      const prevCount = loaded.length;
      assert.equal(await composed('/items/43'), true);
      assert.equal(loaded.length, prevCount, 'post-startup calls must skip initial loader scan');
    } finally {
      resolveList();
      resolveDetail();
      await new Promise((r) => setTimeout(r, 0));
      for (const tag of ['sb-shell', 'sb-list', 'sb-detail']) {
        regMod.aotRegistry.delete(tag);
        regMod.pendingDefinitions.delete(tag);
      }
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('startRuntime activates shell after bounded deadline when initial aotRoutes stalls without double-releasing', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lifeMod = await import('./lifecycle.js');
    const prevReady = regMod.aotRuntimeReady;
    const events: string[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const bag: { state?: Record<string, unknown>; _sl?: number; _rb?: () => void } = {
      state: { hero: 'kept' },
    };
    regMod.setAotRuntimeReady(false);
    lifeMod.__resetLifecycleForTests();
    Object.defineProperty(globalThis, 'location', { configurable: true, value: { pathname: '/slow' } });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (tag: string) => defs.get(tag),
        define: (tag: string, c: CustomElementConstructor) => {
          events.push(`define:${tag}`);
          defs.set(tag, c);
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: bag,
        location: { pathname: '/slow' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent: (ev: Event) => { events.push(`event:${ev.type}`); return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    let resolveStalled!: () => void;
    const stalledGate = new Promise<void>((r) => { resolveStalled = r; });
    try {
      class SlowShell extends mod.WebUIElement {}
      class SlowPage extends mod.WebUIElement {}
      SlowShell.define('dl-shell');
      SlowPage.define('dl-page');
      const noop = () => {};
      const mkSpec = () => ({
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop },
        bs: [{ h: '' }],
      });

      mod.startRuntime({
        client: () => domMod._r1('dl-shell', mkSpec(), undefined, 'b1'),
        staticHosts: () => { events.push('static-hosts'); },
        aotRoutes: async () => {
          await stalledGate;
          domMod._r1('dl-page', mkSpec(), undefined, 'b1');
          return true;
        },
      });
      // Phase 1 activates shell synchronously; staticHosts and route definitions wait on routeWait:
      assert.deepEqual(events, ['define:dl-shell', 'event:webui:entry-hydrated']);
      assert.equal(bag._sl, 1, 'SSR state lease must remain held while route is pending');

      // Advance past the 3s deadline: Phase 2 unlocks routeWait, dispatches webui:hydration-complete
      // (unblocking router startup), and runs staticHosts, while SSR state lease stays held for late route:
      t.mock.timers.tick(3_000);
      assert.deepEqual(events, [
        'define:dl-shell',
        'event:webui:entry-hydrated',
        'event:webui:hydration-complete',
        'static-hosts',
      ]);
      assert.equal(bag._sl, 1, 'SSR state lease must remain held until late route resolves');

      // Late route finally resolves: defines cleanly and releases the lease once (no duplicate event):
      resolveStalled();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      assert.deepEqual(events, [
        'define:dl-shell',
        'event:webui:entry-hydrated',
        'event:webui:hydration-complete',
        'static-hosts',
        'define:dl-page',
      ]);
      assert.equal(bag._sl, undefined, 'lease must be cleanly released when late route settles');
    } finally {
      resolveStalled();
      t.mock.timers.tick(3_000);
      await Promise.resolve();
      regMod.aotRegistry.delete('dl-shell');
      regMod.aotRegistry.delete('dl-page');
      regMod.pendingDefinitions.delete('dl-shell');
      regMod.pendingDefinitions.delete('dl-page');
      regMod.setAotRuntimeReady(prevReady);
      lifeMod.__resetLifecycleForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('route host connecting while routeWait > 0 parks without blockRenderWork until Phase 2 settles', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const rcMod = await import('./render-completion-entry.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const defs = new Map<string, CustomElementConstructor>();
    const mounted: string[] = [];
    regMod.setAotRuntimeReady(false);
    Object.defineProperty(globalThis, 'location', { configurable: true, value: { pathname: '/park' } });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (tag: string) => defs.get(tag),
        define: (tag: string, c: CustomElementConstructor) => { defs.set(tag, c); },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: { state: {} },
        location: { pathname: '/park' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent() { return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    let resolveRoute!: () => void;
    const routeGate = new Promise<void>((r) => { resolveRoute = r; });
    try {
      const noop = () => {};
      const mkSpec = (tag: string) => ({
        r: {
          h: { h: '' },
          m: () => ({ c: null, e: [], t: [], cd: [], rp: [], cl: [], ev: [], up: noop } as never),
          y: (_h: unknown, rt: unknown) => {
            mounted.push(tag);
            return { c: rt, e: [], t: [], cd: [], rp: [], cl: [], ev: [], up: noop } as never;
          },
          p: noop,
        },
        bs: [{ h: '' }],
      });
      mod.startRuntime({
        client: () => domMod._r1('pk-shell', mkSpec('pk-shell'), undefined, 'b1'),
        renderCompletion: rcMod.renderCompletion,
        aotRoutes: async () => {
          await routeGate;
          domMod._r1('pk-route', mkSpec('pk-route'), undefined, 'b1');
          return true;
        },
      });
      // Connect a route host while routeWait > 0 and its spec has not arrived yet:
      const fakeHost = Object.create(mod.WebUIElement.prototype) as InstanceType<typeof mod.WebUIElement>;
      Object.assign(fakeHost, {
        localName: 'pk-route',
        isConnected: true,
        shadowRoot: null,
        firstChild: { nodeType: 3 },
        ownerDocument: document,
        hasAttribute: () => false,
        getRootNode: () => document,
        parentNode: null,
        parentElement: null,
        assignedSlot: null,
        contains: () => false,
      });
      fakeHost.connectedCallback();
      assert.equal(mounted.length, 0, 'host must stay parked while route spec is pending');

      // Also connect a host whose spec will STILL be missing after Phase 2:
      const missingHost = Object.create(mod.WebUIElement.prototype) as InstanceType<typeof mod.WebUIElement>;
      Object.assign(missingHost, {
        localName: 'pk-missing',
        isConnected: true,
        shadowRoot: null,
        firstChild: { nodeType: 3 },
        ownerDocument: document,
        hasAttribute: () => false,
        getRootNode: () => document,
        parentNode: null,
        parentElement: null,
        assignedSlot: null,
        contains: () => false,
      });
      missingHost.connectedCallback();

      // Phase 2 resolves: pk-route mounts cleanly without having been blocked; pk-missing is blocked once routeWait === 0.
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(mounted, ['pk-route']);
      await assert.rejects(() => missingHost.$whenRendered(), /template metadata is unavailable|has not mounted/);
    } finally {
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      regMod.aotRegistry.delete('pk-shell');
      regMod.aotRegistry.delete('pk-route');
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('startRuntime keeps streaming SSR readyState === loading gate before Phase 1 and webui:entry-hydrated', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const smMod = await import('./streaming-mode.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const defs = new Map<string, CustomElementConstructor>();
    const events: string[] = [];
    const docListeners = new Map<string, (() => void)[]>();
    let readyState = 'loading';
    regMod.setAotRuntimeReady(false);
    smMod.resetStreamingModeForTests();
    Object.defineProperty(globalThis, 'location', { configurable: true, value: { pathname: '/stream' } });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (tag: string) => defs.get(tag),
        define: (tag: string, c: CustomElementConstructor) => {
          events.push(`define:${tag}`);
          defs.set(tag, c);
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: {},
        location: { pathname: '/stream' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent: (ev: Event) => { events.push(`event:${ev.type}`); return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        get readyState() { return readyState; },
        head: null,
        getElementById: () => null,
        querySelector: (sel: string) => (sel.includes('webui-streaming') ? ({} as Element) : null),
        querySelectorAll: () => [],
        addEventListener: (type: string, fn: () => void) => {
          const list = docListeners.get(type) ?? [];
          list.push(fn);
          docListeners.set(type, list);
        },
        removeEventListener() {},
      },
    });
    let resolveRoute!: () => void;
    const routeGate = new Promise<void>((r) => { resolveRoute = r; });
    try {
      class StreamShell extends mod.WebUIElement {}
      class StreamPage extends mod.WebUIElement {}
      StreamShell.define('st-shell');
      StreamPage.define('st-page');
      const noop = () => {};
      const mkSpec = () => ({
        r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop },
        bs: [{ h: '' }],
      });
      mod.startRuntime({
        client: () => domMod._r1('st-shell', mkSpec(), undefined, 'b1'),
        aotRoutes: async () => {
          await routeGate;
          domMod._r1('st-page', mkSpec(), undefined, 'b1');
          return true;
        },
      });
      // Streaming SSR while document is still loading: neither Phase 1 nor entry-hydrated runs yet.
      assert.deepEqual(events, []);
      assert.equal(mod.isAotRuntimeReady(), false);

      // DOMContentLoaded fires while aotRoutes is still pending -> Phase 1 runs, Phase 2 waits.
      readyState = 'interactive';
      for (const fn of docListeners.get('DOMContentLoaded') ?? []) fn();
      assert.deepEqual(events, ['define:st-shell', 'event:webui:entry-hydrated']);

      // Now aotRoutes settles -> Phase 2 hydrates st-page.
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(events, ['define:st-shell', 'event:webui:entry-hydrated', 'define:st-page']);
    } finally {
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      regMod.aotRegistry.delete('st-shell');
      regMod.aotRegistry.delete('st-page');
      regMod.pendingDefinitions.delete('st-shell');
      regMod.pendingDefinitions.delete('st-page');
      regMod.setAotRuntimeReady(prevReady);
      smMod.resetStreamingModeForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('SSR seedState seeds writable template-bound plain own fields while preserving getters, functions, and attributes', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    let setterCalled = 0;
    const patched: Record<string, unknown> = {};
    regMod.setAotRuntimeReady(true);
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: {
          state: {
            showNavPane: false,
            extra: 'from-ssr',
            onClick: 'not-a-fn',
            forced: 'from-ssr',
            unrelated: 'ignored',
          },
        },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent() { return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    try {
      const noop = () => {};
      const spec = {
        tr: ['showNavPane', 'extra', 'onClick', 'forced'],
        dk: ['showNavPane'],
        r: {
          h: { h: '' },
          m: () => ({ c: null, e: [], t: [], cd: [], rp: [], cl: [], ev: [], up: noop } as never),
          y: (_h: unknown, rt: unknown) => ({
            c: rt,
            e: [],
            t: [],
            cd: [],
            rp: [],
            cl: [],
            ev: [],
            up: (host: Record<string, unknown>, _v: unknown, _s: unknown, key?: string) => {
              if (key) patched[key] = host[key];
            },
          } as never),
          p: noop,
        },
        bs: [{ h: '' }],
      };
      domMod._r1('seed-plain-host', spec, undefined, 'b1');
      class SeedPlainHost extends mod.WebUIElement {
        showNavPane = true;
        onClick = () => 'ok';
        forced = 'default';
        unrelated = 'local';
        get extra(): string { return 'getter'; }
        set extra(_v: string) { setterCalled++; }
      }
      const host = Object.create(SeedPlainHost.prototype) as SeedPlainHost;
      Object.assign(host, {
        localName: 'seed-plain-host',
        isConnected: true,
        shadowRoot: null,
        firstChild: { nodeType: 3 },
        ownerDocument: document,
        showNavPane: true,
        onClick: () => 'ok',
        forced: 'default',
        unrelated: 'local',
        hasAttribute: (name: string) => name === 'forced',
        getRootNode: () => document,
        parentNode: null,
        parentElement: null,
        assignedSlot: null,
      });
      host.connectedCallback();
      assert.equal(host.showNavPane, false, 'writable own data field in spec.tr must match SSR state');
      assert.equal(setterCalled, 0, 'prototype setter must not be invoked by global SSR state');
      assert.equal(typeof host.onClick, 'function', 'own function field must not be overwritten');
      assert.equal(host.forced, 'default', 'attribute-backed field must not be overwritten by SSR state');
      assert.equal(host.unrelated, 'local', 'field absent from spec.tr must not be overwritten');
    } finally {
      regMod.aotRegistry.delete('seed-plain-host');
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('_rn and lastViewNode skip virtualized repeat ranges via rep.ve so trimmed SSR rows are never pinned', async () => {
    const diffMod = await import('./element/diff.js');
    // Build a linked sibling list: start -> repStart -> row0 -> row1 -> endSpacer -> endM -> after -> end
    const parent = { nodeType: 1 } as unknown as ParentNode & Node;
    const mk = (nodeType: number, tag: string) =>
      ({ nodeType, tag, parentNode: parent, nextSibling: null as Node | null }) as unknown as Node & { tag: string };
    const nodes = [
      mk(8, 'if-start'),
      mk(8, 'wr'),
      mk(1, 'row-0'),
      mk(1, 'row-1'),
      mk(1, 'end-spacer'),
      mk(8, '/wr'),
      mk(1, 'after-sib'),
      mk(8, 'if-end'),
    ];
    for (let i = 0; i < nodes.length - 1; i++) {
      (nodes[i] as unknown as { nextSibling: Node }).nextSibling = nodes[i + 1];
    }
    const [ifStart, wr, , , endSpacer, endM, afterSib, ifEnd] = nodes;
    const rep: import('./element/aot-types.js').AotGeneralRepeat = {
      f: 1,
      b: {} as never,
      iv: 'row',
      k: 0,
      c: parent,
      a: wr as unknown as Comment,
      o: undefined as unknown as import('./element/aot-types.js').AotView,
      col: 'rows',
      rs: [],
      ks: [],
      nk: [],
      ve: endM,
    };
    const owner: import('./element/aot-types.js').AotView = {
      p: undefined, c: parent, n: [], t: [], cd: [], rp: [rep], up: () => {},
    };
    rep.o = owner;

    // During SSR hydration (ve === endM), _rn skips row-0, row-1, end-spacer, and /wr:
    const owned = diffMod._rn(ifStart, ifEnd, owner, new Set([endM]));
    assert.deepEqual(owned, [wr, afterSib]);

    // After hydration (ve === endSpacer), lastViewNode resolves to endSpacer when wr is the tail:
    rep.ve = endSpacer;
    owner.n = [wr];
    assert.equal(diffMod.lastViewNode(owner), endSpacer);
  });

  test('_pb, _po, _ul, _evs (zero-closure event args), and clearTplCache/collectAotTemplates preserve exact semantics', async () => {
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    // 1. _ul handles nullish, arrays/objects, ASCII, multi-byte UTF-8, and non-strings identically.
    assert.equal(domMod._ul(null), undefined);
    assert.equal(domMod._ul(undefined), undefined);
    assert.equal(domMod._ul(42), undefined);
    assert.equal(domMod._ul([1, 2, 3]), 3);
    assert.equal(domMod._ul('abc'), 3);
    assert.equal(domMod._ul('é😀'), 6);

    // 2. _pb and _po patch text, attr, bool, and !bool slots cleanly with partial-object guards.
    const textNode = { data: '' } as unknown as CharacterData;
    const attrs = new Map<string, string>();
    const elNode = {
      nodeType: 1,
      localName: 'div',
      getAttribute: (k: string) => attrs.get(k) ?? null,
      hasAttribute: (k: string) => attrs.has(k),
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
    } as unknown as Element;
    const host = {
      title: 'Hi',
      open: false,
      obj: { label: 'Row', active: true },
      $a: () => true,
      $k: () => true,
      $i: () => false,
    } as unknown as import('./element/aot-types.js').AotHost;
    domMod._pb(host, [textNode, elNode], undefined, undefined, false, [
      'title', 0, 0,
      'title', 1, 1, 'data-t',
      'open', 1, 3, 'data-closed',
    ]);
    assert.equal(textNode.data, 'Hi');
    assert.equal(attrs.get('data-t'), 'Hi');
    assert.equal(attrs.has('data-closed'), true);

    domMod._po(host, [textNode, elNode], { label: 'Partial' }, 1, [
      0, 0, 'label',
      1, 2, 'missingFlag', 'data-flag',
    ]);
    assert.equal(textNode.data, 'Partial');
    assert.equal(attrs.has('data-flag'), false, 'partial guard must skip absent own keys');

    // 3. _evs wires zero-closure literal + [lit, _U] dispatchers without creating closures.
    const calls: unknown[][] = [];
    const handlers = new Map<string, EventListenerObject>();
    const evtTarget = {
      nodeType: 1,
      addEventListener: (ev: string, l: EventListenerObject) => { handlers.set(ev, l); },
    } as unknown as Element;
    const evtHost = {
      onAct(...args: unknown[]) { calls.push(args); },
      addEventListener: (ev: string, l: EventListenerObject) => { handlers.set(`host:${ev}`, l); },
    } as unknown as import('./element/aot-types.js').AotHost;
    const view = { p: undefined, c: null, n: [], t: [], cd: [], rp: [], up: () => {} };
    domMod._evs(evtHost, view, undefined, evtTarget, [evtTarget, evtTarget], [
      1, 'click', 'onAct', 'pin', 0,
      -1, 'nav', 'onAct', ['tab-nav', domMod._U], 0,
      1, 'toggle', 'onAct', false, 0,
      1, 'reset', 'onAct', null, 0,
    ]);
    const fakeEv = { type: 'nav' } as Event;
    handlers.get('click')!.handleEvent(fakeEv);
    handlers.get('host:nav')!.handleEvent(fakeEv);
    handlers.get('toggle')!.handleEvent(fakeEv);
    handlers.get('reset')!.handleEvent(fakeEv);
    assert.deepEqual(calls, [['pin'], ['tab-nav', fakeEv], [false], [null]]);

    // 4. clearTplCache / collectAotTemplates / getTplCacheSize and automatic visibilitychange->hidden eviction.
    const prevDoc = (globalThis as { document?: unknown }).document;
    let createCount = 0;
    let visState: DocumentVisibilityState = 'visible';
    const visListeners = new Set<EventListener>();
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        get visibilityState() { return visState; },
        addEventListener: (ev: string, fn: EventListener) => { if (ev === 'visibilitychange') visListeners.add(fn); },
        removeEventListener: (ev: string, fn: EventListener) => { if (ev === 'visibilitychange') visListeners.delete(fn); },
        createElement: () => {
          createCount++;
          const content = { nodeType: 11, firstChild: null };
          return { content, set innerHTML(_v: string) {} };
        },
        importNode: (n: Node) => n,
      },
    });
    const boxA = { h: '<div>A</div>' };
    const boxB = { h: '<div>B</div>' };
    const noop = () => {};
    const mkSpec = (box: { h: string }, tr?: readonly string[], dk?: unknown) => ({
      r: { h: box, m: () => ({} as never), y: () => ({} as never), p: noop },
      ...(tr ? { tr } : {}),
      ...(dk !== undefined ? { dk: dk as readonly string[] } : {}),
      bs: [box],
    });
    try {
      domMod.clearTplCache();
      assert.equal(domMod.getTplCacheSize(), 0);
      assert.equal(visListeners.size, 0, 'must not attach visibilitychange listener while tplCache is empty');

      domMod._r1('gc-live', mkSpec(boxA, ['a', 'b'], 1));
      assert.strictEqual(regMod.aotRegistry.get('gc-live')?.dk, regMod.aotRegistry.get('gc-live')?.tr, 'dk: 1 must normalize to spec.tr');
      domMod._r1('gc-stale', mkSpec(boxB));
      domMod._clf(boxA, document, null, 0);
      domMod._clf(boxB, document, null, 0);
      assert.equal(createCount, 2);
      assert.equal(domMod.getTplCacheSize(), 2);
      assert.equal(visListeners.size, 1, 'must arm one visibilitychange listener once tplCache is populated');
      // Re-cloning hits tplCache (no new <template> parse):
      domMod._clf(boxA, document, null, 0);
      assert.equal(createCount, 2);
      // Selective collectAotTemplates keeps gc-live warm and evicts gc-stale:
      const evicted = domMod.collectAotTemplates(new Set(['gc-live']));
      assert.ok(evicted >= 1);
      assert.equal(domMod.getTplCacheSize(), 1);
      assert.equal(visListeners.size, 1);
      assert.ok(regMod.aotRegistry.has('gc-stale'), 'aotRegistry must remain intact for SPA revisits');
      domMod._clf(boxA, document, null, 0);
      assert.equal(createCount, 2, 'live tag fragment must remain cached');
      domMod._clf(boxB, document, null, 0);
      assert.equal(createCount, 3, 'evicted stale tag re-parses on demand');
      // Automatic visibilitychange -> hidden evicts all cached fragments and disarms listener:
      visState = 'hidden';
      for (const fn of [...visListeners]) fn({ type: 'visibilitychange' } as Event);
      assert.equal(domMod.getTplCacheSize(), 0, 'hidden tab must auto-evict tplCache');
      assert.equal(visListeners.size, 0, 'must disarm visibilitychange listener once tplCache empties');
      // Re-populating arms again and clearTplCache evicts cleanly:
      visState = 'visible';
      domMod._clf(boxA, document, null, 0);
      assert.equal(createCount, 4);
      assert.equal(domMod.getTplCacheSize(), 1);
      assert.equal(visListeners.size, 1);
      assert.equal(domMod.clearTplCache(), 1);
      assert.equal(domMod.getTplCacheSize(), 0);
      assert.equal(visListeners.size, 0);
    } finally {
      regMod.aotRegistry.delete('gc-live');
      regMod.aotRegistry.delete('gc-stale');
      domMod.clearTplCache();
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('natively registered route-cohort host parks during routeWait while entry-cohort host mounts immediately', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lifeMod = await import('./lifecycle.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const mounted: string[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    regMod.setAotRuntimeReady(false);
    lifeMod.__resetLifecycleForTests();
    Object.defineProperty(globalThis, 'location', { configurable: true, value: { pathname: '/native' } });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: { get: (t: string) => defs.get(t), define: (t: string, c: CustomElementConstructor) => { defs.set(t, c); } },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: { state: {} }, location: { pathname: '/native' }, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return true; } },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { readyState: 'complete', head: null, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, removeEventListener() {} },
    });
    let resolveRoute!: () => void;
    const routeGate = new Promise<void>((r) => { resolveRoute = r; });
    try {
      const noop = () => {};
      const mkSpec = (tag: string) => ({
        r: {
          h: { h: '' },
          m: () => ({ c: null, e: [], t: [], cd: [], rp: [], cl: [], ev: [], up: noop } as never),
          y: (_h: unknown, rt: unknown) => { mounted.push(tag); return { c: rt, e: [], t: [], cd: [], rp: [], cl: [], ev: [], up: noop } as never; },
          p: noop,
        },
        bs: [{ h: '' }],
      });
      mod.startRuntime({
        client: () => domMod._r1('nc-entry', mkSpec('nc-entry'), undefined, 'b1'),
        aotRoutes: async () => {
          // Preloaded route spec arrives asynchronously after Phase 1 while sibling loader still keeps routeWait > 0:
          await Promise.resolve();
          domMod._r1('nc-route', mkSpec('nc-route'), undefined, 'b1');
          await routeGate;
          return true;
        },
      });
      await Promise.resolve();
      // Entry-cohort host connecting during routeWait mounts immediately:
      const mkHost = (tag: string) => {
        const h = Object.create(mod.WebUIElement.prototype) as InstanceType<typeof mod.WebUIElement>;
        Object.assign(h, {
          localName: tag, isConnected: true, shadowRoot: null, firstChild: { nodeType: 3 },
          ownerDocument: document, hasAttribute: () => false, getRootNode: () => document,
          parentNode: null, parentElement: null, assignedSlot: null,
        });
        return h;
      };
      mkHost('nc-entry').connectedCallback();
      assert.deepEqual(mounted, ['nc-entry'], 'entry-cohort host must mount immediately during routeWait');

      // Natively defined route-cohort host connecting during routeWait MUST park until Phase 2:
      mkHost('nc-route').connectedCallback();
      assert.deepEqual(mounted, ['nc-entry'], 'route-cohort host must stay parked until Phase 2 settles');

      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(mounted, ['nc-entry', 'nc-route'], 'Phase 2 must hydrate parked route-cohort host');
    } finally {
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      regMod.aotRegistry.delete('nc-entry');
      regMod.aotRegistry.delete('nc-route');
      regMod.setAotRuntimeReady(prevReady);
      lifeMod.__resetLifecycleForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('Phase 2 respects an active upgradeDefer hold from a Phase 1 lazy activation before upgrading or running staticHosts', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lazyContract = await import('./element/lazy-contract.js');
    const lifeMod = await import('./lifecycle.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const events: string[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    regMod.setAotRuntimeReady(false);
    lifeMod.__resetLifecycleForTests();
    Object.defineProperty(globalThis, 'location', { configurable: true, value: { pathname: '/hold' } });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defs.get(t),
        define: (t: string, c: CustomElementConstructor) => { events.push(`define:${t}`); defs.set(t, c); },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: { state: {} },
        location: { pathname: '/hold' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent: (ev: Event) => { events.push(`event:${ev.type}`); return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { readyState: 'complete', head: null, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, removeEventListener() {} },
    });
    let resolveRoute!: () => void;
    const routeGate = new Promise<void>((r) => { resolveRoute = r; });
    try {
      const noop = () => {};
      const mkSpec = () => ({ r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop }, bs: [{ h: '' }] });
      class HoldShell extends mod.WebUIElement {}
      class HoldLazyChild extends mod.WebUIElement {}
      HoldShell.define('hd-shell');
      mod.startRuntime({
        client: () => domMod._r1('hd-shell', mkSpec(), undefined, 'b1'),
        staticHosts: () => { events.push('static-hosts'); },
        aotRoutes: async () => {
          await routeGate;
          domMod._r1('hd-child', mkSpec(), undefined, 'b1');
          return true;
        },
      });
      // Phase 1 shell enters an SSR <if lazy> upgradeDefer hold during routeWait:
      lazyContract.aotUpgradeDeferHook!(1);
      HoldLazyChild.define('hd-child');
      // Route settles while upgradeDefer > 0: Phase 2 MUST wait for the hold to release!
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(events, ['define:hd-shell', 'event:webui:entry-hydrated']);

      // Releasing the hold drains Phase 2 atomically, fires hydration-complete, then runs staticHosts:
      lazyContract.aotUpgradeDeferHook!(-1);
      assert.deepEqual(events, [
        'define:hd-shell',
        'event:webui:entry-hydrated',
        'define:hd-child',
        'event:webui:hydration-complete',
      ]);
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(events, [
        'define:hd-shell',
        'event:webui:entry-hydrated',
        'define:hd-child',
        'event:webui:hydration-complete',
        'static-hosts',
      ]);
    } finally {
      resolveRoute();
      await new Promise((r) => setTimeout(r, 0));
      regMod.aotRegistry.delete('hd-shell');
      regMod.aotRegistry.delete('hd-child');
      regMod.pendingDefinitions.delete('hd-shell');
      regMod.pendingDefinitions.delete('hd-child');
      regMod.setAotRuntimeReady(prevReady);
      lifeMod.__resetLifecycleForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('deadline-time Phase 2 throw still releases hydrationEnd so webui:hydration-complete fires and late settle drops lease once', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lifeMod = await import('./lifecycle.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const prevLoc = (globalThis as { location?: unknown }).location;
    const events: string[] = [];
    const defs = new Map<string, CustomElementConstructor>();
    const bag: { state?: Record<string, unknown>; _sl?: number; _rb?: () => void } = { state: { ok: 1 } };
    regMod.setAotRuntimeReady(false);
    lifeMod.__resetLifecycleForTests();
    Object.defineProperty(globalThis, 'location', { configurable: true, value: { pathname: '/boom' } });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (tag: string) => defs.get(tag),
        define: (tag: string, c: CustomElementConstructor) => {
          defs.set(tag, c);
          if (tag === 'bm-throw') throw new Error('phase2 boom');
        },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __webui: bag,
        location: { pathname: '/boom' },
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent: (ev: Event) => { events.push(`event:${ev.type}`); return true; },
      },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { readyState: 'complete', head: null, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, removeEventListener() {} },
    });
    let resolveStalled!: () => void;
    const stalledGate = new Promise<void>((r) => { resolveStalled = r; });
    try {
      const noop = () => {};
      const mkSpec = () => ({ r: { h: { h: '' }, m: () => ({} as never), y: () => ({} as never), p: noop }, bs: [{ h: '' }] });
      class BoomChild extends mod.WebUIElement {}
      mod.startRuntime({
        client: () => domMod._r1('bm-shell', mkSpec(), undefined, 'b1'),
        aotRoutes: async () => {
          await Promise.resolve();
          domMod._r1('bm-throw', mkSpec(), undefined, 'b1');
          BoomChild.define('bm-throw');
          await stalledGate;
          return true;
        },
      });
      await Promise.resolve();
      assert.deepEqual(events, ['event:webui:entry-hydrated']);

      // Advancing past 3s deadline throws from Phase 2, yet finally releases hydrationEnd -> hydration-complete fires!
      assert.throws(() => t.mock.timers.tick(3_000), /phase2 boom/);
      assert.deepEqual(events, ['event:webui:entry-hydrated', 'event:webui:hydration-complete']);
      assert.equal(bag._sl, 1, 'SSR state lease remains held until late route settles');

      // Late settle releases _sl once without double-firing hydration-complete:
      resolveStalled();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(bag._sl, undefined);
      assert.deepEqual(events, ['event:webui:entry-hydrated', 'event:webui:hydration-complete']);
    } finally {
      resolveStalled();
      await Promise.resolve();
      regMod.aotRegistry.delete('bm-shell');
      regMod.aotRegistry.delete('bm-throw');
      regMod.pendingDefinitions.delete('bm-throw');
      regMod.setAotRuntimeReady(prevReady);
      lifeMod.__resetLifecycleForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
      Object.defineProperty(globalThis, 'location', { configurable: true, value: prevLoc });
    }
  });

  test('multi-key dirty tracking deduplicates keys and preserves remaining keys across mid-batch disconnect or throw', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const schedMod = await import('./render-scheduler.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    regMod.setAotRuntimeReady(true);
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return true; } },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { readyState: 'complete', head: null, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, removeEventListener() {} },
    });
    const seen: string[] = [];
    let failOn: string | null = null;
    let disconnectOn: string | null = null;
    try {
      const noop = () => {};
      const mkView = (rt: unknown) => ({
        c: rt, n: [], t: [], cd: [], rp: [],
        up: (h: { isConnected: boolean }, _v: unknown, _s: unknown, key?: string) => {
          if (!key) return;
          seen.push(key);
          if (key === disconnectOn) h.isConnected = false;
          if (key === failOn) throw new Error(`boom:${key}`);
        },
      });
      const spec = {
        tr: ['a', 'b', 'c'],
        dk: ['a', 'b', 'c'],
        r: { h: { h: '' }, m: () => mkView(null) as never, y: (_h: unknown, rt: unknown) => mkView(rt) as never, p: noop },
        bs: [{ h: '' }],
      };
      domMod._r1('mk-dirty-host', spec, undefined, 'b1');
      const host = Object.create(mod.WebUIElement.prototype) as InstanceType<typeof mod.WebUIElement>;
      Object.assign(host, {
        localName: 'mk-dirty-host',
        isConnected: true,
        shadowRoot: null,
        firstChild: { nodeType: 3 },
        ownerDocument: document,
        hasAttribute: () => false,
        getRootNode: () => document,
        parentNode: null,
        parentElement: null,
        assignedSlot: null,
      });
      host.connectedCallback();

      // 1. Two-key + duplicate-key batch commits each key once in enqueue order.
      host[schedMod.REQUEST_UPDATE]('a');
      host[schedMod.REQUEST_UPDATE]('b');
      host[schedMod.REQUEST_UPDATE]('a');
      host[schedMod.REQUEST_UPDATE]('c');
      host.$flush();
      assert.deepEqual(seen, ['a', 'b', 'c']);

      // 2. Throw mid-batch preserves remaining keys and re-enqueues them while connected.
      seen.length = 0;
      failOn = 'a';
      host[schedMod.REQUEST_UPDATE]('a');
      host[schedMod.REQUEST_UPDATE]('b');
      host[schedMod.REQUEST_UPDATE]('c');
      assert.throws(() => host.$flush(), /boom:a/);
      failOn = null;
      host.$flush();
      assert.deepEqual(seen, ['a', 'b', 'c']);

      // 3. Mid-batch disconnect preserves remaining keys for reconnect without running them detached.
      seen.length = 0;
      disconnectOn = 'a';
      host[schedMod.REQUEST_UPDATE]('a');
      host[schedMod.REQUEST_UPDATE]('b');
      host.$flush();
      assert.deepEqual(seen, ['a']);
      disconnectOn = null;
      (host as unknown as { isConnected: boolean }).isConnected = true;
      host.connectedCallback();
      assert.deepEqual(seen, ['a', 'b']);
    } finally {
      regMod.aotRegistry.delete('mk-dirty-host');
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });

  test('_lt patches both Text nodes and sole-child Elements including empty, SSR _U, and non-Text fallback', async () => {
    const domMod = await import('./element/dom.js');
    // 1. Text node (nodeType === 3)
    const textNode = { nodeType: 3, data: 'init' } as unknown as CharacterData;
    assert.equal(domMod._lt(textNode, 'next', 'init'), 'next');
    assert.equal(textNode.data, 'next');
    assert.equal(domMod._lt(textNode, NaN, NaN), NaN);

    // 2. Sole-child Element starting empty -> textContent creates Text child -> subsequent updates mutate data in place
    let textContentWrites = 0;
    const mkSoleEl = (initial: string | null) => {
      let child: { nodeType: number; data: string; nextSibling: Node | null } | null =
        initial === null ? null : { nodeType: 3, data: initial, nextSibling: null };
      return {
        nodeType: 1,
        get firstChild() { return child; },
        get textContent() { return child ? child.data : ''; },
        set textContent(v: string) {
          textContentWrites++;
          child = v ? { nodeType: 3, data: v, nextSibling: null } : null;
        },
        setChild(c: typeof child) { child = c; },
      };
    };
    const el = mkSoleEl(null);
    assert.equal(domMod._lt(el as unknown as Node, 'alpha', ''), 'alpha');
    assert.equal(el.textContent, 'alpha');
    assert.equal(textContentWrites, 1);

    // In-place Text.data update (no extra textContent replacement)
    assert.equal(domMod._lt(el as unknown as Node, 'beta', 'alpha'), 'beta');
    assert.equal(el.firstChild?.data, 'beta');
    assert.equal(textContentWrites, 1);

    // SSR sentinel `_U` skips write when existing SSR text matches and updates in place when it differs
    assert.equal(domMod._lt(el as unknown as Node, 'beta', domMod._U), 'beta');
    assert.equal(textContentWrites, 1);
    assert.equal(domMod._lt(el as unknown as Node, 'gamma', domMod._U), 'gamma');
    assert.equal(el.firstChild?.data, 'gamma');
    assert.equal(textContentWrites, 1);

    // Mutable object always returns `_U` and re-evaluates toString()
    let tick = 1;
    const mutable = { toString: () => `v${tick++}` };
    assert.equal(domMod._lt(el as unknown as Node, mutable, domMod._U), domMod._U);
    assert.equal(el.firstChild?.data, 'v1');
    assert.equal(domMod._lt(el as unknown as Node, mutable, domMod._U), domMod._U);
    assert.equal(el.firstChild?.data, 'v2');

    // Non-Text child (e.g. externally injected Element) falls back cleanly to textContent
    el.setChild({ nodeType: 1, data: 'span', nextSibling: null });
    assert.equal(domMod._lt(el as unknown as Node, 'clean', 'v2'), 'clean');
    assert.equal(el.firstChild?.nodeType, 3);
    assert.equal(el.firstChild?.data, 'clean');
    assert.equal(textContentWrites, 2);
  });

  test('keyed _forF handles disjoint numeric prepend without Map fallback and rejects overlapping duplicate prepend keys', async () => {
    const diffMod = await import('./element/diff.js');
    const nodes: Array<{ id: number; parentNode: unknown; nextSibling: unknown }> = [];
    const anchor = { nodeType: 8, parentNode: null as unknown, nextSibling: null as unknown };
    const syncLinks = () => {
      anchor.nextSibling = nodes[0] ?? null;
      for (let i = 0; i < nodes.length; i++) nodes[i].nextSibling = nodes[i + 1] ?? null;
    };
    const container = {
      nodeType: 1,
      ownerDocument: {
        createDocumentFragment: () => {
          const fragItems: typeof nodes = [];
          return {
            nodeType: 11,
            appendChild(n: (typeof nodes)[number]) { fragItems.push(n); return n; },
            _items: fragItems,
          };
        },
      },
      get firstChild() { return anchor; },
      get lastChild() { return nodes[nodes.length - 1] ?? anchor; },
      insertBefore(n: { nodeType: number; _items?: typeof nodes } & (typeof nodes)[number], ref: unknown) {
        const idx = ref ? nodes.indexOf(ref as (typeof nodes)[number]) : nodes.length;
        const pos = idx < 0 ? nodes.length : idx;
        const batch = n.nodeType === 11 && n._items ? n._items : [n];
        for (const item of batch) item.parentNode = container;
        nodes.splice(pos, 0, ...batch);
        syncLinks();
        return n;
      },
      removeChild(n: (typeof nodes)[number]) {
        const idx = nodes.indexOf(n);
        if (idx >= 0) nodes.splice(idx, 1);
        n.parentNode = null;
        syncLinks();
        return n;
      },
    };
    anchor.parentNode = container;
    const spec: import('./element/aot-types.js').AotLeafSpec = {
      m: (v: unknown) => {
        const item = v as { id: number };
        const el = { id: item.id, parentNode: null, nextSibling: null };
        return { n: el as unknown as Element, v: item };
      },
      p: (r, v) => {
        const item = v as { id: number };
        (r.n as unknown as { id: number }).id = item.id;
        r.v = item;
      },
      y: () => null,
    };
    const host = { $i: () => false, $k: () => true } as unknown as import('./element/aot-types.js').AotHost;
    const rep = diffMod._rf(spec, (v) => (v as { id: number }).id, container as unknown as ParentNode & Node, anchor as unknown as Comment, 'rows');

    const base = [{ id: 1 }, { id: 2 }, { id: 3 }];
    diffMod._forF(host, rep, base);
    assert.deepEqual(nodes.map((n) => n.id), [1, 2, 3]);
    const old0 = nodes[0];

    // Disjoint higher numeric range prepended ([10, 11, 1, 2, 3]): preserves suffix node identity.
    diffMod._forF(host, rep, [{ id: 10 }, { id: 11 }, ...base]);
    assert.deepEqual(nodes.map((n) => n.id), [10, 11, 1, 2, 3]);
    assert.strictEqual(nodes[2], old0);

    // Overlapping duplicate key prepended ([1, 99, 10, 11, 1, 2, 3]): detected and falls back to positional reconciliation.
    const prevWarn = console.warn;
    console.warn = () => {};
    try {
      diffMod._forF(host, rep, [{ id: 1 }, { id: 99 }, ...rep.rs.map((r) => r.v)]);
    } finally {
      console.warn = prevWarn;
    }
    assert.deepEqual(nodes.map((n) => n.id), [1, 99, 10, 11, 1, 2, 3]);
    assert.equal(rep.ks.length, 0, 'duplicate prepend keys must clear key cache and fall back positionally');
  });

  test('anchorless _rf supports mount, index-0 swap, append, bulk textContent clear, and _ufc/_forF(_U) fused teardown', async () => {
    const diffMod = await import('./element/diff.js');
    const domMod = await import('./element/dom.js');
    type FakeNode = { nodeType: number; id?: number; data?: string; parentNode: unknown; nextSibling: FakeNode | null };
    const nodes: FakeNode[] = [];
    let textClears = 0;
    const sync = () => {
      for (let i = 0; i < nodes.length; i++) nodes[i].nextSibling = nodes[i + 1] ?? null;
    };
    const container = {
      nodeType: 1,
      isConnected: true,
      ownerDocument: {
        createDocumentFragment: () => {
          const items: FakeNode[] = [];
          return { nodeType: 11, appendChild(n: FakeNode) { items.push(n); return n; }, _items: items };
        },
      },
      get firstChild() { return nodes[0] ?? null; },
      get lastChild() { return nodes[nodes.length - 1] ?? null; },
      set textContent(v: string) {
        if (v === '') {
          textClears++;
          for (const n of nodes) { n.parentNode = null; n.nextSibling = null; }
          nodes.length = 0;
        }
      },
      insertBefore(n: FakeNode & { _items?: FakeNode[] }, ref: FakeNode | null) {
        const batch = n.nodeType === 11 && n._items ? n._items : [n];
        for (const item of batch) {
          const old = nodes.indexOf(item);
          if (old >= 0) nodes.splice(old, 1);
          item.parentNode = container;
        }
        const pos = ref ? nodes.indexOf(ref) : nodes.length;
        nodes.splice(pos < 0 ? nodes.length : pos, 0, ...batch);
        sync();
        return n;
      },
      removeChild(n: FakeNode) {
        const idx = nodes.indexOf(n);
        if (idx >= 0) nodes.splice(idx, 1);
        n.parentNode = null;
        n.nextSibling = null;
        sync();
        return n;
      },
    };
    const spec: import('./element/aot-types.js').AotLeafSpec = {
      m: (v: unknown) => {
        const item = v as { id: number };
        const el: FakeNode = { nodeType: 1, id: item.id, parentNode: null, nextSibling: null };
        return { n: el as unknown as Element, v: item };
      },
      p: (r, v) => { (r.n as unknown as FakeNode).id = (v as { id: number }).id; r.v = v; },
      y: () => null,
    };
    let known = true;
    const host = { $i: () => !known, $k: () => known } as unknown as import('./element/aot-types.js').AotHost;
    const rep = diffMod._rf(spec, (v) => (v as { id: number }).id, container as unknown as ParentNode & Node, null, 'rows');

    const a = { id: 1 }, b = { id: 2 }, c = { id: 3 };
    diffMod._forF(host, rep, [a, b, c]);
    assert.deepEqual(nodes.map((n) => n.id), [1, 2, 3]);
    const elA = nodes[0], elC = nodes[2];

    // Swap index 0 with index 2 via syncLeafFastKeyed with rep.a === null
    diffMod._forF(host, rep, [c, b, a]);
    assert.deepEqual(nodes.map((n) => n.id), [3, 2, 1]);
    assert.strictEqual(nodes[0], elC);
    assert.strictEqual(nodes[2], elA);

    // Forced teardown with `_U` clears via bulk `textContent = ''` even when collection is unknown/partial
    known = false;
    rep.y = false;
    diffMod._forF(host, rep, domMod._U);
    assert.equal(nodes.length, 0);
    assert.equal(textClears, 1, 'anchorless clearRepeatBulk must wipe via container.textContent = ""');

    // `_ufc` unwraps both empty `<!--wc--><!--/wc-->` and populated `<!--wc--><!--wr--><!--wi-->...<!--/wr--><!--/wc-->`
    const cEnd1: FakeNode = { nodeType: 8, data: '/wc', parentNode: container, nextSibling: null };
    const cStart1: FakeNode = { nodeType: 8, data: 'wc', parentNode: container, nextSibling: cEnd1 };
    const stale1: Node[] = [];
    const r1 = diffMod._ufc(cStart1 as unknown as Comment, cEnd1 as unknown as Comment, stale1);
    assert.equal(r1?.start, cStart1 as unknown as Comment);
    assert.equal(r1?.items.length, 0);
    assert.equal(cStart1.data, '');
    assert.deepEqual(stale1, [cEnd1 as unknown as Node]);

    const cEnd2: FakeNode = { nodeType: 8, data: '/wc', parentNode: container, nextSibling: null };
    const wrEnd: FakeNode = { nodeType: 8, data: '/wr', parentNode: container, nextSibling: cEnd2 };
    const wi0: FakeNode = { nodeType: 8, data: 'wi', parentNode: container, nextSibling: wrEnd };
    const wrStart: FakeNode = { nodeType: 8, data: 'wr', parentNode: container, nextSibling: wi0 };
    const cStart2: FakeNode = { nodeType: 8, data: 'wc', parentNode: container, nextSibling: wrStart };
    const stale2: Node[] = [];
    const r2 = diffMod._ufc(cStart2 as unknown as Comment, cEnd2 as unknown as Comment, stale2);
    assert.equal(r2?.start, wrStart as unknown as Comment);
    assert.equal(r2?.end, wrEnd as unknown as Comment);
    assert.deepEqual(r2?.items, [wi0 as unknown as Comment]);
    assert.deepEqual(stale2, [cEnd2 as unknown as Node, cStart2 as unknown as Node]);
  });

  test('bitmask dirty dispatch (bm: 1) coalesces multi-key writes, ORs wildcard getters, and patches via _pb mask mode', async () => {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const schedMod = await import('./render-scheduler.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    regMod.setAotRuntimeReady(true);
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return true; } },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { readyState: 'complete', head: null, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}, removeEventListener() {} },
    });
    const masks: Array<number | string | undefined> = [];
    const t0 = { nodeType: 3, data: '' } as unknown as CharacterData;
    const t1 = { nodeType: 3, data: '' } as unknown as CharacterData;
    const pbTable = [0, 0, 0, 1, 1, 0];
    try {
      const noop = () => {};
      const mkView = (rt: unknown) => ({
        c: rt, n: [], t: [t0, t1], cd: [], rp: [],
        up: (h: import('./element/aot-types.js').AotHost, v: import('./element/aot-types.js').AotView, s: undefined, k?: string) => {
          masks.push(k as unknown as number | string | undefined);
          if (typeof k === 'number') domMod._pb(h, v.t, s, k, false, pbTable);
        },
      });
      class BmHost extends mod.WebUIElement {
        get computed(): string { return 'derived'; }
        protected override $on(): ReadonlySet<string> { return new Set(['a', 'b']); }
      }
      const spec = {
        tr: ['a', 'b', 'computed'],
        dk: ['a', 'b', 'computed'],
        bm: 1 as const,
        r: { h: { h: '' }, m: () => mkView(null) as never, y: (_h: unknown, rt: unknown) => mkView(rt) as never, p: noop },
        bs: [{ h: '' }],
      };
      domMod._r1('bm-dispatch-host', spec, undefined, 'b1');
      const host = Object.create(BmHost.prototype) as BmHost & Record<string, unknown>;
      Object.assign(host, {
        a: 'alpha',
        b: 'beta',
        localName: 'bm-dispatch-host',
        isConnected: true,
        shadowRoot: null,
        firstChild: { nodeType: 3 },
        ownerDocument: document,
        hasAttribute: () => false,
        getRootNode: () => document,
        parentNode: null,
        parentElement: null,
        assignedSlot: null,
      });
      host.connectedCallback();

      // Multi-key write ('a' = 1, 'b' = 2) + wildcard ('computed' = 4) collapses into ONE up() call with mask 7.
      host[schedMod.REQUEST_UPDATE]('a');
      host[schedMod.REQUEST_UPDATE]('b');
      host.$flush();
      assert.deepEqual(masks, [7]);
      assert.equal(t0.data, 'alpha');
      assert.equal(t1.data, 'beta');

      // Unknown key with wildcard getter still triggers mask 4 without touching 'a' or 'b'.
      masks.length = 0;
      host.a = 'ignored';
      host[schedMod.REQUEST_UPDATE]('unrelated');
      host.$flush();
      assert.deepEqual(masks, [4]);
      assert.equal(t0.data, 'alpha');
    } finally {
      regMod.aotRegistry.delete('bm-dispatch-host');
      regMod.setAotRuntimeReady(prevReady);
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    }
  });
});

describe('symmetric component lifecycle, $signal, and cleanup return', () => {
  async function setupLifecycleHarness() {
    const mod = await import('./element.js');
    const domMod = await import('./element/dom.js');
    const regMod = await import('./element/registry.js');
    const lazyMod = await import('./lazy-hydration-contract.js');
    const streamMod = await import('./streaming-mode.js');
    const formMod = await import('./form.js');
    const prevReady = regMod.aotRuntimeReady;
    const prevCe = (globalThis as { customElements?: unknown }).customElements;
    const prevWin = (globalThis as { window?: unknown }).window;
    const prevDoc = (globalThis as { document?: unknown }).document;
    const defs = new Map<string, CustomElementConstructor>();
    const registeredTags: string[] = [];
    let streamingMeta = false;
    regMod.setAotRuntimeReady(true);
    streamMod.resetStreamingModeForTests();
    lazyMod.registerLazyHydrationCoordinator({
      supportsLazyHydration: () => true,
      observe: () => {},
      observeStreamed: () => {},
      disconnect: () => {},
      isStreamedActivation: () => false,
    });
    Object.defineProperty(globalThis, 'customElements', {
      configurable: true,
      value: {
        get: (t: string) => defs.get(t),
        define: (t: string, c: CustomElementConstructor) => { defs.set(t, c); },
      },
    });
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: {}, addEventListener() {}, removeEventListener() {}, dispatchEvent() { return true; } },
    });
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        readyState: 'complete',
        head: null,
        getElementById: () => null,
        querySelector: (s: string) => (streamingMeta && s.includes('webui-streaming') ? ({} as Element) : null),
        querySelectorAll: () => [],
        addEventListener() {},
        removeEventListener() {},
      },
    });
    const noop = () => {};
    const registerSpec = (tag: string, extra?: { wp?: 1 | 2 }) => {
      registeredTags.push(tag);
      domMod._r1(tag, {
        r: {
          h: { h: '' },
          m: () => ({ c: null, n: [], t: [], cd: [], rp: [], up: noop } as never),
          y: (_h: unknown, rt: unknown) => ({ c: rt, n: [], t: [], cd: [], rp: [], up: noop } as never),
          p: noop,
        },
        bs: [{ h: '' }],
        ...(extra ?? {}),
      }, undefined, 'b1');
    };
    const mkInstance = <T extends InstanceType<typeof mod.AotElement>>(
      Ctor: new () => T,
      tag: string,
      opts?: { ssr?: boolean; connected?: boolean; parent?: Element | null; attrs?: Record<string, string> },
    ): T & { _connected: boolean; _attrs: Map<string, string> } => {
      const attrs = new Map<string, string>(Object.entries(opts?.attrs ?? {}));
      const host = Object.create(Ctor.prototype) as T & { _connected: boolean; _attrs: Map<string, string> };
      host._connected = opts?.connected ?? true;
      host._attrs = attrs;
      Object.defineProperty(host, 'isConnected', {
        configurable: true,
        get() { return host._connected; },
        set(v: boolean) { host._connected = v; },
      });
      Object.assign(host, {
        localName: tag,
        shadowRoot: null,
        firstChild: opts?.ssr ? ({ nodeType: 3 } as ChildNode) : null,
        ownerDocument: document,
        hasAttribute: (k: string) => attrs.has(k),
        getAttribute: (k: string) => attrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        removeAttribute: (k: string) => { attrs.delete(k); },
        getRootNode: () => document,
        contains: (n: Node) => n === (host as unknown as Node),
        parentNode: opts?.parent ?? null,
        parentElement: opts?.parent ?? null,
        assignedSlot: null,
        remove() {
          host._connected = false;
          host.disconnectedCallback();
        },
      });
      return host;
    };
    const cleanup = () => {
      for (const tag of registeredTags) {
        regMod.aotRegistry.delete(tag);
        regMod.pendingDefinitions.delete(tag);
      }
      regMod.setAotRuntimeReady(prevReady);
      lazyMod.__resetLazyHydrationContractForTests();
      streamMod.resetStreamingModeForTests();
      Object.defineProperty(globalThis, 'customElements', { configurable: true, value: prevCe });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWin });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDoc });
    };
    return {
      mod, formMod, lazyMod, streamMod,
      registerSpec, mkInstance, cleanup,
      setStreaming(on: boolean) { streamingMeta = on; streamMod.resetStreamingModeForTests(); },
    };
  }

  test('non-overriding WebUIElement and WebUIFormElement subclasses stay on the 0-overhead fast path', async () => {
    const h = await setupLifecycleHarness();
    try {
      h.registerSpec('lf-plain-el');
      h.registerSpec('lf-plain-form');
      class PlainEl extends h.mod.WebUIElement {}
      class PlainForm extends h.formMod.WebUIFormElement {}
      PlainEl.define('lf-plain-el');
      PlainForm.define('lf-plain-form');

      assert.strictEqual(PlainEl.prototype.connectedCallback, h.mod.AotElement.prototype.connectedCallback);
      assert.strictEqual(PlainEl.prototype.disconnectedCallback, h.mod.WebUIElement.prototype.disconnectedCallback);
      assert.strictEqual(PlainEl.prototype.connectedMoveCallback, h.mod.AotElement.prototype.connectedMoveCallback);
      assert.strictEqual(PlainForm.prototype.connectedCallback, h.formMod.WebUIFormElement.prototype.connectedCallback);
      assert.strictEqual(PlainForm.prototype.disconnectedCallback, h.formMod.WebUIFormElement.prototype.disconnectedCallback);

      const inst = h.mkInstance(PlainEl, 'lf-plain-el');
      inst.connectedCallback();
      assert.equal(inst.$hydrated, true);
      assert.equal((inst as unknown as { $lf?: number }).$lf, 0, 'no LifeFlag mutation when mountedCallback and $signal are unused');
      assert.equal((inst as unknown as { $as?: unknown }).$as, undefined, 'no AbortController allocated when $signal unused');
      assert.equal((inst as unknown as { $cl?: unknown }).$cl, undefined, 'no cleanup slot allocated when unused');
    } finally {
      h.cleanup();
    }
  });

  test('native connectedCallback runs pre-super setup before mount/hydration and mountedCallback/unmountedCallback work with native customElements.define()', async () => {
    const h = await setupLifecycleHarness();
    try {
      h.registerSpec('lf-native-order');
      const log: string[] = [];
      class NativeOrderEl extends h.mod.WebUIElement {
        preMountReady = false;
        override connectedCallback(): void {
          log.push(`pre-super:hydrated=${this.$hydrated}`);
          this.preMountReady = true;
          super.connectedCallback();
          log.push(`post-super:hydrated=${this.$hydrated}`);
        }
        protected override hydratedCallback(): void {
          log.push(`hydrated:preMountReady=${this.preMountReady}`);
        }
        protected override mountedCallback(): () => void {
          log.push(`mounted:hydrated=${this.$hydrated}:sigAborted=${this.$signal.aborted}`);
          return () => log.push('cleanup');
        }
        protected override unmountedCallback(): void {
          log.push(`unmounted:sigAborted=${this.$signal.aborted}`);
        }
      }
      // Register directly via native customElements.define (without calling .define())
      customElements.define('lf-native-order', NativeOrderEl);

      const el = h.mkInstance(NativeOrderEl, 'lf-native-order');
      el.connectedCallback();
      assert.deepEqual(log, [
        'pre-super:hydrated=false',
        'hydrated:preMountReady=true',
        'mounted:hydrated=true:sigAborted=false',
        'post-super:hydrated=true',
      ]);

      log.length = 0;
      el._connected = false;
      el.disconnectedCallback();
      assert.deepEqual(log, ['cleanup', 'unmounted:sigAborted=true']);

      // Reconnect re-runs mountedCallback without re-running hydratedCallback
      log.length = 0;
      el._connected = true;
      el.connectedCallback();
      assert.deepEqual(log, [
        'pre-super:hydrated=true',
        'mounted:hydrated=true:sigAborted=false',
        'post-super:hydrated=true',
      ]);
    } finally {
      h.cleanup();
    }
  });

  test('multi-level inheritance works in every .define() order with standard super.mountedCallback() / super.unmountedCallback()', async () => {
    const h = await setupLifecycleHarness();
    try {
      for (const order of ['sub-first', 'base-first'] as const) {
        const log: string[] = [];
        const baseTag = `lf-inh-base-${order}`;
        const midTag = `lf-inh-mid-${order}`;
        const leafTag = `lf-inh-leaf-${order}`;
        h.registerSpec(baseTag);
        h.registerSpec(midTag);
        h.registerSpec(leafTag);

        class GrandBase extends h.mod.WebUIElement {
          protected override mountedCallback(): () => void {
            log.push(`base:mount:${this.$hydrated}`);
            return () => log.push('base:cleanup');
          }
          protected override unmountedCallback(): void {
            log.push('base:unmount');
          }
          override connectedMoveCallback(): void {
            log.push('base:move');
            super.connectedMoveCallback();
          }
        }
        class MidSilent extends GrandBase {}
        class LeafChild extends MidSilent {
          protected override mountedCallback(): () => void {
            log.push(`leaf:before:${this.$hydrated}`);
            const baseCleanup = super.mountedCallback();
            log.push(`leaf:after:${this.$hydrated}`);
            return () => {
              log.push('leaf:cleanup');
              baseCleanup();
            };
          }
          protected override unmountedCallback(): void {
            log.push('leaf:unmount');
            super.unmountedCallback();
          }
          override connectedMoveCallback(): void {
            log.push('leaf:move');
            super.connectedMoveCallback();
          }
        }

        if (order === 'sub-first') {
          LeafChild.define(leafTag);
          MidSilent.define(midTag);
          GrandBase.define(baseTag);
        } else {
          GrandBase.define(baseTag);
          MidSilent.define(midTag);
          LeafChild.define(leafTag);
        }

        const leaf = h.mkInstance(LeafChild, leafTag);
        leaf.connectedCallback();
        assert.deepEqual(log, [
          'leaf:before:true',
          'base:mount:true',
          'leaf:after:true',
        ], `${order}: leaf must run post-hydration with super chain intact`);

        log.length = 0;
        leaf.connectedMoveCallback();
        assert.deepEqual(log, ['leaf:move', 'base:move'], `${order}: move chain intact`);

        log.length = 0;
        leaf._connected = false;
        leaf.disconnectedCallback();
        assert.deepEqual(log, ['leaf:cleanup', 'base:cleanup', 'leaf:unmount', 'base:unmount'], `${order}: unmount chain intact`);

        log.length = 0;
        const base = h.mkInstance(GrandBase, baseTag);
        base.connectedCallback();
        assert.deepEqual(log, ['base:mount:true'], `${order}: base itself still works`);
      }
    } finally {
      h.cleanup();
    }
  });

  test('deferred (lazy, barrier, streamed) SSR gates mountedCallback, skips unpaired unmountedCallback, and runs hydratedCallback once before mountedCallback', async () => {
    const h = await setupLifecycleHarness();
    try {
      // 1. Lazy SSR: detach before activation never fires unmountedCallback; activation fires hydrated -> mounted
      h.registerSpec('lf-lazy', { wp: 1 });
      const lazyEvents: string[] = [];
      class LazyEl extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { lazyEvents.push('hydrated'); }
        protected override mountedCallback(): void { lazyEvents.push('mounted'); }
        protected override unmountedCallback(): void { lazyEvents.push('unmounted'); }
      }
      LazyEl.define('lf-lazy');

      const lazyDetached = h.mkInstance(LazyEl, 'lf-lazy', { ssr: true });
      lazyDetached.connectedCallback();
      assert.equal(lazyDetached.$hydrated, false);
      assert.equal(lazyDetached.$deferredSSR, true);
      lazyDetached.connectedMoveCallback();
      lazyDetached._connected = false;
      lazyDetached.disconnectedCallback();
      assert.deepEqual(lazyEvents, [], 'no post-hydration hooks may fire before deferred hydration');

      const lazyActive = h.mkInstance(LazyEl, 'lf-lazy', { ssr: true });
      lazyActive.connectedCallback();
      assert.deepEqual(lazyEvents, []);
      lazyActive[h.lazyMod.LAZY_HYDRATION_ACTIVATE](undefined);
      assert.deepEqual(lazyEvents, ['hydrated', 'mounted']);
      lazyActive._connected = false;
      lazyActive.disconnectedCallback();
      assert.deepEqual(lazyEvents, ['hydrated', 'mounted', 'unmounted']);

      // 2. Ancestor barrier SSR child waits until ancestor hydrates
      h.registerSpec('lf-barrier-parent', { wp: 1 });
      h.registerSpec('lf-barrier-child');
      const childEvents: string[] = [];
      class BarrierParent extends h.mod.WebUIElement {}
      class BarrierChild extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { childEvents.push('hydrated'); }
        protected override mountedCallback(): void { childEvents.push('mounted'); }
      }
      BarrierParent.define('lf-barrier-parent');
      BarrierChild.define('lf-barrier-child');
      const parent = h.mkInstance(BarrierParent, 'lf-barrier-parent', { ssr: true });
      parent.connectedCallback();
      const child = h.mkInstance(BarrierChild, 'lf-barrier-child', { ssr: true, parent });
      child.connectedCallback();
      assert.deepEqual(childEvents, [], 'barrier-deferred child must not run mountedCallback yet');
      parent[h.lazyMod.LAZY_HYDRATION_ACTIVATE](undefined);
      assert.deepEqual(childEvents, ['hydrated', 'mounted']);

      // 3. Streamed SSR waits for STREAMING_BOUNDARY_ACTIVATE
      h.setStreaming(true);
      h.registerSpec('lf-streamed');
      const streamEvents: string[] = [];
      class StreamedEl extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { streamEvents.push('hydrated'); }
        protected override mountedCallback(): void { streamEvents.push('mounted'); }
        protected override unmountedCallback(): void { streamEvents.push('unmounted'); }
      }
      StreamedEl.define('lf-streamed');
      const streamed = h.mkInstance(StreamedEl, 'lf-streamed', { ssr: true, attrs: { 'data-ws': '' } });
      streamed.connectedCallback();
      assert.deepEqual(streamEvents, []);
      streamed.removeAttribute('data-ws');
      streamed[h.streamMod.STREAMING_BOUNDARY_ACTIVATE](undefined);
      assert.deepEqual(streamEvents, ['hydrated', 'mounted']);
    } finally {
      h.cleanup();
    }
  });

  test('symmetric reconnect ($dq same-turn, post-$destroy, insertBefore move, and atomic moveBefore) plus $signal and cleanup return order', async () => {
    const h = await setupLifecycleHarness();
    try {
      h.registerSpec('lf-sym');
      const log: string[] = [];
      const signals: AbortSignal[] = [];
      class SymEl extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { log.push('hydrated'); }
        protected override mountedCallback(): () => void {
          const sig = this.$signal;
          assert.strictEqual(this.$signal, sig, '$signal must be memoized per connection');
          assert.equal(sig.aborted, false);
          signals.push(sig);
          sig.addEventListener('abort', () => log.push(`abort:${signals.length}`));
          const id = signals.length;
          log.push(`mount:${id}`);
          return () => log.push(`cleanup:${id}`);
        }
        protected override unmountedCallback(): void {
          log.push(`unmount:sigAborted=${this.$signal.aborted}`);
        }
        override connectedMoveCallback(): void {
          log.push(`move:sigAborted=${this.$signal.aborted}`);
          super.connectedMoveCallback();
        }
      }
      SymEl.define('lf-sym');

      const el = h.mkInstance(SymEl, 'lf-sym', { connected: false });
      // Reading $signal while detached before connect returns pre-aborted signal without allocating $as
      const preSig = el.$signal;
      assert.equal(preSig.aborted, true);
      assert.equal((el as unknown as { $as?: unknown }).$as, undefined);

      // 1. Initial connect
      el._connected = true;
      el.connectedCallback();
      assert.deepEqual(log, ['hydrated', 'mount:1']);

      // 2. Atomic moveBefore -> connectedMoveCallback preserves $signal & cleanup (no unmount/mount)
      log.length = 0;
      el.connectedMoveCallback();
      assert.deepEqual(log, ['move:sigAborted=false']);
      assert.equal(signals[0].aborted, false);

      // 3. Same-turn detach + reattach ($dq === 1)
      log.length = 0;
      el._connected = false;
      el.disconnectedCallback();
      assert.deepEqual(log, ['abort:1', 'cleanup:1', 'unmount:sigAborted=true']);
      assert.equal((el as unknown as { $as?: unknown }).$as, undefined, 'disconnect must not allocate new $as when reading $signal');

      log.length = 0;
      el._connected = true;
      el.connectedCallback();
      assert.deepEqual(log, ['mount:2'], 'same-turn reconnect re-runs mountedCallback without re-running hydratedCallback');
      assert.notStrictEqual(signals[1], signals[0]);
      assert.equal(signals[1].aborted, false);

      // 4. Post-$destroy (microtask drain) reconnect
      log.length = 0;
      el._connected = false;
      el.disconnectedCallback();
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(el.$hydrated, false, 'microtask drain must have run $destroy()');
      assert.deepEqual(log, ['abort:2', 'cleanup:2', 'unmount:sigAborted=true']);

      log.length = 0;
      el._connected = true;
      el.connectedCallback();
      assert.deepEqual(log, ['mount:3'], 'post-$destroy reconnect re-runs mountedCallback, hydratedCallback stays once-ever');

      // 5. Synchronous insertBefore reparenting (isConnected remains true during disconnectedCallback)
      log.length = 0;
      el._connected = true;
      el.disconnectedCallback();
      el.connectedCallback();
      assert.deepEqual(log, ['abort:3', 'cleanup:3', 'unmount:sigAborted=true', 'mount:4']);
      assert.equal(signals[3].aborted, false);

      // 6. Explicit $destroy() while connected aborts $signal, runs cleanup, and runs unmountedCallback once
      log.length = 0;
      el.$destroy();
      assert.deepEqual(log, ['abort:4', 'cleanup:4', 'unmount:sigAborted=true']);
      assert.equal(signals[3].aborted, true);
    } finally {
      h.cleanup();
    }
  });

  test('self-removal during mountedCallback/hydratedCallback and throwing callbacks preserve teardown invariants', async () => {
    const h = await setupLifecycleHarness();
    try {
      // 1. Self-remove inside mountedCallback runs returned cleanup immediately
      h.registerSpec('lf-self-rm');
      const rmLog: string[] = [];
      class SelfRemove extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          rmLog.push('mount');
          this.remove();
          return () => rmLog.push('late-cleanup');
        }
        protected override unmountedCallback(): void {
          rmLog.push('unmount');
        }
      }
      SelfRemove.define('lf-self-rm');
      const sr = h.mkInstance(SelfRemove, 'lf-self-rm');
      sr.connectedCallback();
      assert.deepEqual(rmLog, ['mount', 'unmount', 'late-cleanup']);
      assert.equal((sr as unknown as { $cl?: unknown }).$cl, undefined);

      // 1b. Self-remove + synchronous re-append inside mountedCallback runs outer cleanup
      //     immediately without overwriting the inner connection's cleanup, and $signal
      //     read inside that retiring cleanup sees an aborted signal without touching gen 2's live signal.
      h.registerSpec('lf-self-reappend');
      const reLog: string[] = [];
      let attempt = 0;
      let gen2Sig!: AbortSignal;
      class SelfReappend extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const n = ++attempt;
          const sig = this.$signal;
          if (n === 2) gen2Sig = sig;
          reLog.push(`mount:${n}`);
          if (n === 1) {
            this.remove();
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
          }
          return () => reLog.push(`cleanup:${n}:sigAborted=${this.$signal.aborted}`);
        }
        protected override unmountedCallback(): void {
          reLog.push(`unmount:${attempt}`);
        }
      }
      SelfReappend.define('lf-self-reappend');
      const sra = h.mkInstance(SelfReappend, 'lf-self-reappend');
      sra.connectedCallback();
      assert.deepEqual(reLog, ['mount:1', 'unmount:1', 'mount:2', 'cleanup:1:sigAborted=true']);
      assert.equal(gen2Sig.aborted, false, 'gen 2 live $signal must stay non-aborted after retiring gen 1 cleanup');
      assert.strictEqual(sra.$signal, gen2Sig, 'host $signal must remain gen 2 live signal');
      sra._connected = false;
      sra.disconnectedCallback();
      assert.deepEqual(reLog, ['mount:1', 'unmount:1', 'mount:2', 'cleanup:1:sigAborted=true', 'cleanup:2:sigAborted=true', 'unmount:2']);

      // 2. Self-remove inside hydratedCallback suppresses mountedCallback and unpaired unmountedCallback;
      //    native disconnectedCallback still runs cleanly.
      h.registerSpec('lf-hyd-rm');
      const hydRmLog: string[] = [];
      class HydRemove extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { hydRmLog.push('hydrated'); this.remove(); }
        protected override mountedCallback(): void { hydRmLog.push('must-not-run'); }
        protected override unmountedCallback(): void { hydRmLog.push('must-not-unmount'); }
      }
      HydRemove.define('lf-hyd-rm');
      h.mkInstance(HydRemove, 'lf-hyd-rm').connectedCallback();
      assert.deepEqual(hydRmLog, ['hydrated']);

      h.registerSpec('lf-disc-only');
      const discOnlyLog: string[] = [];
      class DiscOnly extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { discOnlyLog.push('hydrated'); this.remove(); }
        override disconnectedCallback(): void { discOnlyLog.push('disconnected'); super.disconnectedCallback(); }
      }
      DiscOnly.define('lf-disc-only');
      h.mkInstance(DiscOnly, 'lf-disc-only').connectedCallback();
      assert.deepEqual(discOnlyLog, ['hydrated', 'disconnected']);

      // 3. Throwing cleanup still runs unmountedCallback and framework teardown;
      //    throwing mountedCallback still allows later disconnect cleanup.
      h.registerSpec('lf-throw-clean');
      const throwLog: string[] = [];
      class ThrowClean extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const sig = this.$signal;
          sig.addEventListener('abort', () => throwLog.push('aborted'));
          return () => { throwLog.push('cleanup-throws'); throw new Error('cleanup boom'); };
        }
        protected override unmountedCallback(): void {
          throwLog.push('unmounted');
        }
      }
      ThrowClean.define('lf-throw-clean');
      const tc = h.mkInstance(ThrowClean, 'lf-throw-clean');
      tc.connectedCallback();
      tc._connected = false;
      assert.throws(() => tc.disconnectedCallback(), /cleanup boom/);
      assert.deepEqual(throwLog, ['aborted', 'cleanup-throws', 'unmounted']);
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(tc.$hydrated, false);

      h.registerSpec('lf-throw-conn');
      const connLog: string[] = [];
      class ThrowConn extends h.mod.WebUIElement {
        protected override mountedCallback(): void {
          this.$signal.addEventListener('abort', () => connLog.push('aborted'));
          throw new Error('mount boom');
        }
        protected override unmountedCallback(): void {
          connLog.push('unmounted');
        }
      }
      ThrowConn.define('lf-throw-conn');
      const tconn = h.mkInstance(ThrowConn, 'lf-throw-conn');
      assert.throws(() => tconn.connectedCallback(), /mount boom/);
      tconn._connected = false;
      tconn.disconnectedCallback();
      assert.deepEqual(connLog, ['aborted', 'unmounted']);
    } finally {
      h.cleanup();
    }
  });

  test('WeakRef GC gate: $signal and cleanup return closures release zero retained references after disconnect', async () => {
    const h = await setupLifecycleHarness();
    try {
      h.registerSpec('lf-gc');
      const { setFlagsFromString } = await import('node:v8');
      const { runInNewContext } = await import('node:vm');
      setFlagsFromString('--expose-gc');
      const gc = runInNewContext('gc') as () => void;

      class GcEl extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const payload = { buf: new Uint8Array(256) };
          lastPayloadRef = new WeakRef(payload);
          const sig = this.$signal;
          lastSignalRef = new WeakRef(sig);
          const onAbort = () => { void payload.buf.byteLength; };
          sig.addEventListener('abort', onAbort);
          return () => { void payload.buf.byteLength; };
        }
      }
      GcEl.define('lf-gc');

      let lastPayloadRef!: WeakRef<object>;
      let lastSignalRef!: WeakRef<AbortSignal>;
      const el = h.mkInstance(GcEl, 'lf-gc');
      el.connectedCallback();
      el._connected = false;
      el.disconnectedCallback();
      await Promise.resolve();
      await Promise.resolve();
      for (let i = 0; i < 4; i++) {
        await new Promise((r) => setTimeout(r, 0));
        gc();
      }
      assert.equal(lastPayloadRef.deref(), undefined, 'cleanup/signal closure payload must be GC-collected after disconnect');
      assert.equal(lastSignalRef.deref(), undefined, 'aborted AbortSignal must be GC-collected after disconnect');
    } finally {
      h.cleanup();
    }
  });

  test('review regressions: detached $signal isolation, non-overriding insertBefore $signal, virtual direct move, re-entrant teardown, detached re-attach in unmountedCallback, and native disconnect re-entry', async () => {
    const h = await setupLifecycleHarness();
    const virtMod = await import('./virtual-contract.js');
    const prevVirt = virtMod.aotVirtualEngine;
    try {
      // 1. Detached $signal returns fresh collectible AbortSignal instances (never retains closures globally)
      h.registerSpec('lf-det-sig');
      class DetSig extends h.mod.WebUIElement {}
      DetSig.define('lf-det-sig');
      const det = h.mkInstance(DetSig, 'lf-det-sig', { connected: false });
      const d1 = det.$signal;
      const d2 = det.$signal;
      assert.equal(d1.aborted, true);
      assert.equal(d2.aborted, true);
      assert.notStrictEqual(d1, d2, 'detached $signal must return independently collectible AbortSignal instances');

      // 2. Non-overriding component reading $signal in hydratedCallback aborts on insertBefore() move
      h.registerSpec('lf-plain-sig');
      let plainSig!: AbortSignal;
      class PlainSig extends h.mod.WebUIElement {
        protected override hydratedCallback(): void { plainSig = this.$signal; }
      }
      PlainSig.define('lf-plain-sig');
      const ps = h.mkInstance(PlainSig, 'lf-plain-sig');
      ps.connectedCallback();
      assert.equal(plainSig.aborted, false);
      ps._connected = true;
      ps.disconnectedCallback();
      assert.equal(plainSig.aborted, true, 'non-overriding host must abort $signal on connected insertBefore() move');
      ps.connectedCallback();
      assert.notStrictEqual(ps.$signal, plainSig);
      assert.equal(ps.$signal.aborted, false);

      // 3. Direct insertBefore() move of connected virtual host calls onDisconnect AND onConnect
      const virtCalls: string[] = [];
      virtMod.setAotVirtualEngine({
        sync: () => {},
        hydrate: () => false,
        dispose: () => {},
        onConnect: () => { virtCalls.push('onConnect'); },
        onDisconnect: () => { virtCalls.push('onDisconnect'); },
        scrollToIndex: async () => false,
        scrollToKey: async () => false,
      });
      ps._connected = true;
      ps.disconnectedCallback();
      ps.connectedCallback();
      assert.deepEqual(virtCalls, ['onDisconnect', 'onConnect']);

      // 4. Re-entrant abort / cleanup / unmountedCallback reconnects & $signal scoping
      h.registerSpec('lf-reent');
      const reentLog: string[] = [];
      let connGen = 0;
      let reconnectInAbort = false;
      let reconnectInUnm = false;
      let newSigInAbortReconnect: AbortSignal | undefined;
      let newSigInUnmReconnect: AbortSignal | undefined;
      class ReentEl extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const gen = ++connGen;
          const sig = this.$signal;
          reentLog.push(`mount:${gen}:aborted=${sig.aborted}`);
          if (gen === 2 && reconnectInAbort) newSigInAbortReconnect = sig;
          if (gen === 3 && reconnectInUnm) newSigInUnmReconnect = sig;
          sig.addEventListener('abort', () => {
            reentLog.push(`abort:${gen}:sigAborted=${this.$signal.aborted}`);
            if (gen === 1 && reconnectInAbort) {
              (this as unknown as { _connected: boolean })._connected = true;
              this.connectedCallback();
            }
          });
          return () => {
            reentLog.push(`clean:${gen}:sigAborted=${this.$signal.aborted}`);
          };
        }
        protected override unmountedCallback(): void {
          reentLog.push(`unm:start:sigAborted=${this.$signal.aborted}`);
          if (connGen === 2 && reconnectInUnm) {
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
            reentLog.push(`unm:afterReconnect:sigAborted=${this.$signal.aborted}`);
          }
        }
      }
      ReentEl.define('lf-reent');
      const re = h.mkInstance(ReentEl, 'lf-reent');
      re.connectedCallback();
      reconnectInAbort = true;
      re._connected = true;
      re.disconnectedCallback();
      assert.equal(newSigInAbortReconnect?.aborted, false, 'reconnect inside abort listener must receive a live $signal');
      assert.ok(
        reentLog.includes('abort:1:sigAborted=true') && reentLog.includes('clean:1:sigAborted=true'),
        `abort/cleanup reads of $signal must see aborted signal (log: ${JSON.stringify(reentLog)})`,
      );
      reconnectInAbort = false;
      reconnectInUnm = true;
      reentLog.length = 0;
      virtCalls.length = 0;
      // Detached element re-attached inside unmountedCallback must NOT run finishDisconnect afterwards
      re._connected = false;
      re.disconnectedCallback();
      assert.ok(reentLog.includes('clean:2:sigAborted=true'), 'gen 2 cleanup must survive gen 1 abort-reconnect');
      assert.equal(newSigInUnmReconnect?.aborted, false, 'reconnect inside unmountedCallback must receive a live $signal');
      assert.ok(reentLog.includes('unm:afterReconnect:sigAborted=true'), 'outer unmountedCallback still sees Unmounting');
      assert.equal((re as unknown as { $dq: number }).$dq, 0, 're-attach during detached unmountedCallback must not leave stale $dq');
      assert.deepEqual(virtCalls, ['onConnect'], 'finishDisconnect must not fire onDisconnect after synchronous re-attach');
      reconnectInUnm = false;
      re._connected = false;
      re.disconnectedCallback();
      assert.equal((re as unknown as { $as?: unknown }).$as, undefined, 'no leaked controller after final disconnect');

      // 5. Native re-entry into disconnectedCallback via this.remove() during insertBefore() never duplicates unmountedCallback
      h.registerSpec('lf-native-re');
      const nrLog: string[] = [];
      class NrBase extends h.mod.WebUIElement {
        protected override unmountedCallback(): void {
          nrLog.push('base:unm');
        }
      }
      class NrSub extends NrBase {
        protected override mountedCallback(): void { nrLog.push('sub:mount'); }
        protected override unmountedCallback(): void {
          nrLog.push('sub:unm');
          this.remove();
          super.unmountedCallback();
        }
      }
      NrSub.define('lf-native-re');
      const nr = h.mkInstance(NrSub, 'lf-native-re');
      nr.connectedCallback();
      nrLog.length = 0;
      nr._connected = true;
      nr.disconnectedCallback();
      assert.deepEqual(nrLog, ['sub:unm', 'base:unm'], 'native re-entry via this.remove() must not duplicate unmountedCallback, while preserving super chain');
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(nr.$hydrated, false, 'detached framework teardown must still run after this.remove() inside unmountedCallback');

      // 6. componentStyleRuntime.rl runs in finally even when hydratedCallback throws,
      //    and re-runs across same-turn reconnect until reverted.
      const srMod = await import('./element/style-runtime.js');
      const prevStyleRt = srMod.componentStyleRuntime;
      let lrCalls = 0;
      const rlMap = new WeakMap<HTMLElement, () => boolean>();
      const fakeRt: import('./element/style-runtime.js').ComponentStyleRuntime = {
        install: () => undefined,
        rl: (host) => { if (rlMap.get(host)?.()) rlMap.delete(host); },
      };
      if (prevStyleRt) {
        (prevStyleRt as { rl?: (host: HTMLElement) => void }).rl = fakeRt.rl;
      } else {
        srMod.installComponentStyleRuntime(fakeRt);
      }
      try {
        h.registerSpec('lf-lr-throw');
        let shouldRevert = false;
        class LrThrow extends h.mod.WebUIElement {
          protected override hydratedCallback(): void {
            throw new Error('hook boom after style append');
          }
        }
        LrThrow.define('lf-lr-throw');
        const lt = h.mkInstance(LrThrow, 'lf-lr-throw');
        rlMap.set(lt, () => { lrCalls++; return true; });
        assert.throws(() => lt.connectedCallback(), /hook boom after style append/);
        assert.equal(lrCalls, 1, 'rl must run in finally even when hydratedCallback throws');
        assert.equal(rlMap.has(lt), false, 'reconciler must clear once reverted');

        h.registerSpec('lf-lr-retain');
        lrCalls = 0;
        class LrRetain extends h.mod.WebUIElement {
          protected override mountedCallback(): void {}
        }
        LrRetain.define('lf-lr-retain');
        const lr = h.mkInstance(LrRetain, 'lf-lr-retain');
        rlMap.set(lr, () => { lrCalls++; return shouldRevert; });
        lr.connectedCallback();
        assert.equal(lrCalls, 1);
        assert.equal(rlMap.has(lr), true, 'reconciler stays retained while unchanged');
        lr._connected = false;
        lr.disconnectedCallback();
        shouldRevert = true;
        lr._connected = true;
        lr.connectedCallback();
        assert.equal(lrCalls, 2, 'reconciler must rerun on reconnect');
        assert.equal(rlMap.has(lr), false, 'reconciler clears after reverting');

        // Promoted host overriding hydratedCallback (not mountedCallback) still runs rl on insertBefore() move
        h.registerSpec('lf-lr-hyd-move');
        lrCalls = 0;
        shouldRevert = false;
        class LrHydMove extends h.mod.WebUIElement {
          protected override hydratedCallback(): void {}
        }
        LrHydMove.define('lf-lr-hyd-move');
        const lhm = h.mkInstance(LrHydMove, 'lf-lr-hyd-move');
        rlMap.set(lhm, () => { lrCalls++; return shouldRevert; });
        lhm.connectedCallback();
        assert.equal(lrCalls, 1);
        shouldRevert = true;
        lhm._connected = true;
        lhm.disconnectedCallback();
        lhm.connectedCallback();
        assert.equal(lrCalls, 2, 'insertBefore() move fast path must still run rl when mountedCallback is inherited');
        assert.equal(rlMap.has(lhm), false, 'reconciler clears after reverting on insertBefore() move');
      } finally {
        if (prevStyleRt) delete (prevStyleRt as { rl?: unknown }).rl;
      }
      // 7. Re-entrant reconnect inside live $destroy() preserves the reconnected view & resources;
      //    re-attach followed by immediate remove retires the second connection cleanly before disposal.
      h.registerSpec('lf-destroy-reconn');
      const drLog: string[] = [];
      let drMode: 'reconn' | 'reconn-then-remove' | 'none' = 'reconn';
      let drGen = 0;
      class DestroyReconn extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const g = ++drGen;
          const sig = this.$signal;
          drLog.push(`mount:${g}:aborted=${sig.aborted}`);
          return () => drLog.push(`clean:${g}`);
        }
        protected override unmountedCallback(): void {
          drLog.push(`unm:${drGen}`);
          if (drMode === 'reconn') {
            drMode = 'none';
            this.remove();
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
          } else if (drMode === 'reconn-then-remove') {
            drMode = 'none';
            this.remove();
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
            this.remove();
          }
        }
      }
      DestroyReconn.define('lf-destroy-reconn');
      const dr = h.mkInstance(DestroyReconn, 'lf-destroy-reconn');
      dr.connectedCallback();
      drLog.length = 0;
      dr.$destroy();
      assert.equal(dr.$hydrated, true, 'reconnected view during live $destroy() must not be disposed');
      assert.equal(dr.$signal.aborted, false, 'reconnected host must keep a live $signal');
      assert.deepEqual(drLog, ['clean:1', 'unm:1', 'mount:2:aborted=false']);

      drLog.length = 0;
      drMode = 'reconn-then-remove';
      dr.$destroy();
      assert.equal(dr.$hydrated, false, 'detached re-entry during $destroy() must finish disposing the view');
      assert.deepEqual(drLog, ['clean:2', 'unm:2', 'mount:3:aborted=false', 'clean:3', 'unm:3']);
      assert.equal((dr as unknown as { $as?: unknown }).$as, undefined);
      assert.equal((dr as unknown as { $cl?: unknown }).$cl, undefined);

      // 8. Reattach + remove inside unmountedCallback retires the new connection synchronously
      //    so a subsequent same-turn reattach before deferred destruction runs mountedCallback fresh.
      h.registerSpec('lf-unm-reattach-rm');
      const urLog: string[] = [];
      const urSignals: AbortSignal[] = [];
      let urGen = 0;
      let urTrigger = true;
      class UnmReattachRemove extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const g = ++urGen;
          const sig = this.$signal;
          urSignals.push(sig);
          urLog.push(`mount:${g}:aborted=${sig.aborted}`);
          return () => urLog.push(`clean:${g}`);
        }
        protected override unmountedCallback(): void {
          const g = urGen;
          urLog.push(`unm:${g}`);
          if (urTrigger) {
            urTrigger = false;
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
            this.remove();
          }
        }
      }
      UnmReattachRemove.define('lf-unm-reattach-rm');
      const ur = h.mkInstance(UnmReattachRemove, 'lf-unm-reattach-rm');
      ur.connectedCallback();
      urLog.length = 0;
      ur._connected = false;
      ur.disconnectedCallback();
      assert.deepEqual(urLog, ['clean:1', 'unm:1', 'mount:2:aborted=false', 'clean:2', 'unm:2']);
      assert.equal(urSignals[1].aborted, true, 'reattached-then-removed connection must abort its $signal synchronously');
      assert.equal((ur as unknown as { $as?: unknown }).$as, undefined);
      assert.equal((ur as unknown as { $cl?: unknown }).$cl, undefined);
      // Same-turn reattach before deferred destruction must run mountedCallback fresh (gen 3):
      urLog.length = 0;
      ur._connected = true;
      ur.connectedCallback();
      assert.deepEqual(urLog, ['mount:3:aborted=false']);
      assert.equal(urSignals[2].aborted, false);
      assert.notStrictEqual(urSignals[2], urSignals[1]);

      // 9. Retiring immediate cleanup (after mountedCallback removed & synchronously reconnected)
      //    calling this.remove() (even before throwing) must still complete finishDisconnect()
      //    bookkeeping (virtual onDisconnect + queued $destroy).
      for (const shouldThrow of [false, true]) {
        const tag = `lf-ret-cl-rm-${shouldThrow}`;
        h.registerSpec(tag);
        const log: string[] = [];
        let gen = 0;
        virtCalls.length = 0;
        class RetCleanupRemove extends h.mod.WebUIElement {
          protected override mountedCallback(): () => void {
            const g = ++gen;
            log.push(`mount:${g}`);
            if (g === 1) {
              this.remove();
              (this as unknown as { _connected: boolean })._connected = true;
              this.connectedCallback();
              return () => {
                log.push(`clean:1:sigAborted=${this.$signal.aborted}`);
                this.remove();
                if (shouldThrow) throw new Error('retiring cleanup boom');
              };
            }
            return () => log.push(`clean:${g}`);
          }
          protected override unmountedCallback(): void {
            log.push(`unm:${gen}`);
          }
        }
        RetCleanupRemove.define(tag);
        const inst = h.mkInstance(RetCleanupRemove, tag);
        if (shouldThrow) assert.throws(() => inst.connectedCallback(), /retiring cleanup boom/);
        else inst.connectedCallback();
        assert.deepEqual(log, ['mount:1', 'unm:1', 'mount:2', 'clean:1:sigAborted=true', 'clean:2', 'unm:2']);
        assert.equal((inst as unknown as { $dq: number }).$dq & 1, 1, 'skipped disconnect bookkeeping must still queue destroy');
        assert.equal(virtCalls.at(-1), 'onDisconnect', 'virtual onDisconnect must run after retiring cleanup removes host');
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(inst.$hydrated, false, 'deferred $destroy must dispose the detached host');
      }

      // 10. Pending guarded $whenRendered(cb) cancels BEFORE synchronous reattach in unmountedCallback().
      const rcMod = await import('./render-completion.js');
      rcMod.installRenderCompletionRuntime();
      h.registerSpec('lf-wr-reattach');
      let wrReattach = true;
      let wrCbRan = false;
      class WrReattach extends h.mod.WebUIElement {
        protected override mountedCallback(): void {}
        protected override unmountedCallback(): void {
          if (wrReattach) {
            wrReattach = false;
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
          }
        }
      }
      WrReattach.define('lf-wr-reattach');
      const wre = h.mkInstance(WrReattach, 'lf-wr-reattach');
      wre.connectedCallback();
      const wrPromise = wre.$whenRendered(() => { wrCbRan = true; return 'stale'; });
      wre._connected = false;
      wre.disconnectedCallback();
      const wrRes = await wrPromise;
      assert.equal(wrRes, undefined, 'retiring connection $whenRendered(cb) must resolve undefined before reattach');
      assert.equal(wrCbRan, false, 'retiring connection $whenRendered(cb) must not run on reattached connection');

      // 11. Disconnected connectedCallback() (queued by browser during insertBefore when unmountedCallback
      //     removed the host) must return early without clearing $dq or skipping drainDestroy.
      h.registerSpec('lf-move-rm');
      virtCalls.length = 0;
      class MoveRm extends h.mod.WebUIElement {
        protected override mountedCallback(): void {}
        protected override unmountedCallback(): void { this.remove(); }
      }
      MoveRm.define('lf-move-rm');
      const mr = h.mkInstance(MoveRm, 'lf-move-rm');
      mr.connectedCallback();
      mr._connected = true;
      mr.disconnectedCallback(); // unmountedCallback() sets _connected = false & queues $dq = 1
      assert.equal(mr.isConnected, false);
      assert.equal((mr as unknown as { $dq: number }).$dq & 1, 1);
      // Browser now delivers the already-queued connectedCallback while detached:
      mr.connectedCallback();
      assert.equal((mr as unknown as { $dq: number }).$dq & 1, 1, 'detached connectedCallback must not clear pendingDestroy');
      assert.equal(virtCalls.includes('onConnect'), false, 'detached connectedCallback must not resume virtual observers');
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(mr.$hydrated, false, 'drainDestroy must still dispose the detached host');

      // 12. Retiring cleanup starting DETACHED (mountedCallback removed host) that reattaches
      //     and removes the host again must detach global listeners ($g), set $dq & 1, and dispose.
      h.registerSpec('lf-det-cl-reattach-rm');
      const detClLog: string[] = [];
      let detClGen = 0;
      let globalAttached = false;
      virtCalls.length = 0;
      class DetCleanupReattachRemove extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const g = ++detClGen;
          detClLog.push(`mount:${g}:sigAborted=${this.$signal.aborted}`);
          if (g === 1) {
            this.remove();
            return () => {
              detClLog.push(`clean:1:sigAborted=${this.$signal.aborted}`);
              (this as unknown as { _connected: boolean })._connected = true;
              this.connectedCallback();
              assert.equal(globalAttached, true, 'reattach inside retiring cleanup must re-bind $g');
              this.remove();
            };
          }
          return () => detClLog.push(`clean:${g}`);
        }
        protected override unmountedCallback(): void {
          detClLog.push(`unm:${detClGen}`);
        }
      }
      DetCleanupReattachRemove.define('lf-det-cl-reattach-rm');
      const dcr = h.mkInstance(DetCleanupReattachRemove, 'lf-det-cl-reattach-rm');
      dcr.$g = () => { globalAttached = dcr.isConnected; };
      dcr.connectedCallback();
      assert.deepEqual(detClLog, [
        'mount:1:sigAborted=false',
        'unm:1',
        'clean:1:sigAborted=true',
        'mount:2:sigAborted=false',
        'clean:2',
        'unm:2',
      ]);
      assert.equal(globalAttached, false, 'global listeners ($g) must be detached after retiring cleanup removes host');
      assert.equal((dcr as unknown as { $dq: number }).$dq & 1, 1, 'detached host must remain queued for destroy');
      assert.equal(virtCalls.at(-1), 'onDisconnect', 'virtual onDisconnect must run on second removal');
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(dcr.$hydrated, false, 'drainDestroy must dispose view after detached-start retiring cleanup');

      // 13. Retiring cleanup starting CONNECTED that moves the host between connected containers
      //     (insertBefore) must still run virtual suspend/resume and the $dq |= 2 fast resume.
      h.registerSpec('lf-conn-cl-move');
      const cmLog: string[] = [];
      let cmGen = 0;
      let dqAfterMoveDisc = -1;
      virtCalls.length = 0;
      class ConnCleanupMove extends h.mod.WebUIElement {
        protected override mountedCallback(): () => void {
          const g = ++cmGen;
          cmLog.push(`mount:${g}:sigAborted=${this.$signal.aborted}`);
          if (g === 1) {
            this.remove();
            (this as unknown as { _connected: boolean })._connected = true;
            this.connectedCallback();
            return () => {
              cmLog.push(`clean:1:sigAborted=${this.$signal.aborted}`);
              // Simulate connected insertBefore() move while retiring cleanup runs:
              (this as unknown as { _connected: boolean })._connected = true;
              this.disconnectedCallback();
              dqAfterMoveDisc = (this as unknown as { $dq: number }).$dq;
              this.connectedCallback();
            };
          }
          return () => cmLog.push(`clean:${g}`);
        }
        protected override unmountedCallback(): void {
          cmLog.push(`unm:${cmGen}`);
        }
      }
      ConnCleanupMove.define('lf-conn-cl-move');
      const ccm = h.mkInstance(ConnCleanupMove, 'lf-conn-cl-move');
      ccm.connectedCallback();
      assert.deepEqual(cmLog, [
        'mount:1:sigAborted=false',
        'unm:1',
        'mount:2:sigAborted=false',
        'clean:1:sigAborted=true',
        'clean:2',
        'unm:2',
        'mount:3:sigAborted=false',
      ]);
      assert.equal(dqAfterMoveDisc & 2, 2, 'connected move inside retiring cleanup must set $dq |= 2 for fast resume');
      assert.deepEqual(
        virtCalls.slice(-2),
        ['onDisconnect', 'onConnect'],
        'connected move inside retiring cleanup must run virtual suspend/resume',
      );
      assert.equal(ccm.$signal.aborted, false, 'final mounted connection must have live $signal');
    } finally {
      virtMod.setAotVirtualEngine(prevVirt as import('./virtual-contract.js').AotVirtualEngine);
      h.cleanup();
    }
  });
});



