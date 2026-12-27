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
    _rll(
      {
        'ctx-host::lazy:@0': async () => {
          loaded++;
          return { register() {} };
        },
      },
      { 'ctx-host::lazy:@0': { t: 4, o: 'ctx-host', p: ['ctxMenu'] } },
    );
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
});

