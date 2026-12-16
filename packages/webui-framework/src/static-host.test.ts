// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import type { TemplateMeta } from './template.js';

const registry = new Map<string, CustomElementConstructor>();
const windowListeners = new Map<string, Array<(event: Event) => void>>();
let streamingMode = false;

Object.defineProperty(globalThis, 'HTMLElement', {
  value: class HTMLElement {
    private readonly attributes = new Set<string>();
    tagName = '';
    localName = '';
    isConnected = false;
    childNodes: unknown[] = [];
    shadowRoot = null;

    hasAttribute(name: string): boolean {
      return this.attributes.has(name);
    }

    setAttribute(name: string): void {
      this.attributes.add(name);
    }
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'customElements', {
  value: {
    get(name: string): CustomElementConstructor | undefined {
      return registry.get(name);
    },
    define(name: string, ctor: CustomElementConstructor): void {
      registry.set(name, ctor);
    },
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'document', {
  value: {
    readyState: 'complete',
    getElementById() {
      return null;
    },
    querySelector() {
      return streamingMode ? {} : null;
    },
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'CustomEvent', {
  value: class CustomEvent<T = unknown> extends Event {
    detail: T;

    constructor(type: string, init?: CustomEventInit<T>) {
      super(type);
      this.detail = init?.detail as T;
    }
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'window', {
  value: {
    __webui: { templates: {} },
    addEventListener(type: string, listener: (event: Event) => void) {
      const listeners = windowListeners.get(type);
      if (listeners) {
        listeners.push(listener);
      } else {
        windowListeners.set(type, [listener]);
      }
    },
    dispatchEvent(event: Event): boolean {
      const listeners = windowListeners.get(event.type);
      if (!listeners) return true;
      for (let i = 0; i < listeners.length; i++) listeners[i](event);
      return true;
    },
  },
  configurable: true,
});

const { installTemplateElementRuntime } = await import('./static-host.js');
const { installLinkStylesRuntime } = await import('./element/link-only-styles.js');
const { installInlineStylesRuntime } = await import('./element/inline-styles.js');
installLinkStylesRuntime();
installInlineStylesRuntime();
const { deferTemplateDefinition } = await import('./template.js');
const { TemplateElement, writeComplexProperty } = await import('./template-element.js');
const {
  ACTIVATION_STATIC_HOST_OPT_OUT,
  resetStreamingModeForTests,
  STREAMING_BOUNDARY_ACTIVATE,
} = await import('./streaming-mode.js');
const { registerComponentStyles } = await import('./element/styles.js');

function registerTemplate(tag: string, meta: TemplateMeta): TemplateMeta {
  const webui = window.__webui ?? (window.__webui = {});
  const templates = webui.templates ?? (webui.templates = {});
  templates[tag] = meta;
  return meta;
}

describe('dormant template host runtime', () => {
  test('native definition failures reject the resource readiness barrier', async t => {
    installTemplateElementRuntime();
    const failure = new Error('native definition failed');
    t.mock.method(customElements, 'define', () => { throw failure; });
    const waits: PromiseLike<unknown>[] = [];
    assert.doesNotThrow(() => window.dispatchEvent(new CustomEvent('webui:templates-registered', {
      detail: {
        templates: { 'failed-native-definition': { v: 8, h: '', th: 1 } },
        waitUntil: (promise: PromiseLike<unknown>) => { waits.push(promise); },
      },
    })));
    assert.equal(waits.length, 1);
    await assert.rejects(Promise.all(waits), failure);
  });

  test('defines compiler-owned hosts without authored stubs', () => {
    const tag = `dormant-unit-${Date.now()}`;
    registerTemplate(tag, {
      v: 8,
      h: '<p></p>',
      th: 1,
      tr: ['message'],
      ta: ['message'],
    });

    installTemplateElementRuntime();

    const ctor = registry.get(tag);
    assert.ok(ctor);
    const instance = new ctor() as HTMLElement & {
      $shouldDeferSSRHydration(): boolean;
      $shouldApplySSRBootstrapState(): boolean;
      $shouldActivateOnBoundaryCommit(): boolean;
      setState(state: Record<string, unknown>): void;
    };
    assert.equal(instance.$shouldDeferSSRHydration(), true);
    assert.equal(instance.$shouldApplySSRBootstrapState(), false);
    assert.equal(
      instance.$shouldActivateOnBoundaryCommit(),
      false,
      'a compiler-owned host must stay dormant on a streaming boundary commit; only a client state write wakes it',
    );
    assert.equal(typeof instance.setState, 'function');
  });

  test('defines fully static templates for client-created navigation', () => {
    const tag = `static-unit-${Date.now()}`;
    registerTemplate(tag, { v: 8, h: '<p>Static</p>', th: 1 });

    installTemplateElementRuntime();

    const ctor = registry.get(tag);
    assert.ok(ctor);
    assert.equal(ctor.prototype instanceof TemplateElement, true);
  });

  test('defines empty compiler-owned hosts without TemplateElement state', () => {
    const tag = `empty-static-unit-${Date.now()}`;
    registerTemplate(tag, { v: 8, h: '', th: 1 });

    installTemplateElementRuntime();

    const ctor = registry.get(tag);
    assert.ok(ctor);
    assert.equal(ctor.prototype instanceof TemplateElement, false);
    const instance = new ctor() as HTMLElement & {
      [STREAMING_BOUNDARY_ACTIVATE](): number;
      setState?: unknown;
    };
    assert.deepEqual(
      Object.keys(instance),
      Object.keys(new HTMLElement()),
      'the minimal class adds no per-instance fields',
    );
    assert.equal(instance.setState, undefined);
    assert.equal(
      instance[STREAMING_BOUNDARY_ACTIVATE](),
      ACTIVATION_STATIC_HOST_OPT_OUT,
    );
  });

  test('preserves parent properties queued before an empty host upgrades', () => {
    const tag = `empty-pending-property-${Date.now()}`;
    registerTemplate(tag, { v: 8, h: '', th: 1 });
    const child = new HTMLElement() as HTMLElement & {
      later?: { answer: number };
      payload?: { answer: number };
    };
    (child as unknown as { localName: string }).localName = tag;
    const ownKeysBefore = Object.keys(child);
    const payload = { answer: 42 };

    writeComplexProperty(child, 'payload', payload, false);
    assert.equal(Object.hasOwn(child, 'payload'), false);

    installTemplateElementRuntime();
    const ctor = registry.get(tag);
    assert.ok(ctor);
    Object.setPrototypeOf(child, ctor.prototype);
    (child as HTMLElement & { connectedCallback(): void }).connectedCallback();

    assert.equal(child.payload, payload);
    assert.deepEqual(
      Object.keys(child).filter((key) => !ownKeysBefore.includes(key)),
      ['payload'],
      'only the queued key becomes instance state',
    );

    writeComplexProperty(child, 'later', { answer: 43 }, false);
    assert.deepEqual(child.later, { answer: 43 });
  });

  test('defers queued properties with a streamed empty host', () => {
    const tag = `empty-pending-streamed-${Date.now()}`;
    registerTemplate(tag, { v: 8, h: '', th: 1 });
    const child = new HTMLElement();
    (child as unknown as { localName: string }).localName = tag;
    child.setAttribute('data-ws', '');
    writeComplexProperty(
      child,
      'hasAttribute',
      'queued',
      false,
    );

    streamingMode = true;
    resetStreamingModeForTests();
    try {
      installTemplateElementRuntime();
      const ctor = registry.get(tag);
      assert.ok(ctor);
      Object.setPrototypeOf(child, ctor.prototype);
      const streamed = child as HTMLElement & {
        connectedCallback(): void;
        [STREAMING_BOUNDARY_ACTIVATE](): number;
      };

      streamed.connectedCallback();
      assert.equal(Object.hasOwn(child, 'hasAttribute'), false);
      writeComplexProperty(
        child,
        'hasAttribute',
        'newer',
        false,
      );
      assert.equal(
        streamed[STREAMING_BOUNDARY_ACTIVATE](),
        ACTIVATION_STATIC_HOST_OPT_OUT,
      );
      assert.equal(
        (child as unknown as Record<string, unknown>)['hasAttribute'],
        'newer',
      );
    } finally {
      streamingMode = false;
      resetStreamingModeForTests();
    }
  });

  test('keeps CSS-bearing empty templates on TemplateElement', () => {
    const tag = `empty-style-${Date.now()}`;
    const resource = `${tag}-css`;
    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: {
        [resource]: { kind: 'style', css: ':host{display:block}' },
      },
      closures: {
        [tag]: [resource],
      },
    });
    registerTemplate(tag, { v: 8, h: '', th: 1 });

    installTemplateElementRuntime();

    const ctor = registry.get(tag);
    assert.ok(ctor);
    assert.equal(ctor.prototype instanceof TemplateElement, true);
  });

  test('keeps behavior-bearing empty templates on TemplateElement', () => {
    const cases: Array<[string, Partial<TemplateMeta>]> = [
      ['text', { tx: [[[0, 0], [0]]], p: ['message'], dp: { message: [0] } }],
      ['attribute', { a: [['title', 1, 0]], p: ['title'], dp: { title: [0] } }],
      ['conditional', { c: [[[() => true, []], 0, [0, 0]]] }],
      ['repeat', { r: [[0, 'item', 0, [0, 0]]], p: ['items'], dp: { items: [0] } }],
      ['element event', { eg: [['click', [['handle', [], 0]]]] }],
      ['block', { b: [{ h: '' }] }],
      ['root event', { re: [['click', 'handle', []]] }],
      ['state root', { tr: ['message'] }],
      ['shadow root', { sd: 1 }],
    ];

    for (let i = 0; i < cases.length; i++) {
      const [name, behavior] = cases[i];
      const tag = `empty-${name.replace(' ', '-')}-${Date.now()}-${i}`;
      registerTemplate(tag, { v: 8, h: '', th: 1, ...behavior });

      installTemplateElementRuntime();

      const ctor = registry.get(tag);
      assert.ok(ctor);
      assert.equal(
        ctor.prototype instanceof TemplateElement,
        true,
        `${name} metadata requires TemplateElement`,
      );
    }
  });

  test('does not claim authored or already registered elements', () => {
    const authoredTag = `authored-unit-${Date.now()}`;
    const existingTag = `existing-unit-${Date.now()}`;
    const existing = class ExistingElement extends HTMLElement {};
    customElements.define(existingTag, existing);

    registerTemplate(authoredTag, { v: 8, h: '<p></p>', tr: ['message'] });
    registerTemplate(existingTag, { v: 8, h: '<p></p>', th: 1 });

    installTemplateElementRuntime();

    assert.equal(customElements.get(authoredTag), undefined);
    assert.equal(customElements.get(existingTag), existing);
  });

  test('claims templates registered after startup', () => {
    const tag = `event-unit-${Date.now()}`;
    const meta = registerTemplate(tag, { v: 8, h: '<p></p>', th: 1 });

    window.dispatchEvent(new CustomEvent('webui:templates-registered', {
      detail: { templates: { [tag]: meta } },
    }));

    assert.ok(customElements.get(tag));
  });

  test('router-style registration defines a pending authored class before a static host can claim it', () => {
    const tag = `router-authored-unit-${Date.now()}`;
    const authored = class AuthoredRouteElement extends HTMLElement {};
    const meta = registerTemplate(tag, { v: 8, h: '<p></p>', th: 1 });
    deferTemplateDefinition(tag, authored, () => customElements.define(tag, authored));

    window.dispatchEvent(new CustomEvent('webui:templates-registered', {
      detail: { templates: { [tag]: meta } },
    }));

    assert.equal(customElements.get(tag), authored);
  });

  test('does not claim tags reserved for authored lazy loaders', () => {
    const tag = `loader-unit-${Date.now()}`;
    const meta = registerTemplate(tag, { v: 8, h: '<p></p>', th: 1 });
    window.__webui!.templateHostExclusions = new Set([tag]);

    window.dispatchEvent(new CustomEvent('webui:templates-registered', {
      detail: { templates: { [tag]: meta } },
    }));

    assert.equal(customElements.get(tag), undefined);
    const authored = class AuthoredLazyElement extends HTMLElement {};
    customElements.define(tag, authored);
    assert.equal(customElements.get(tag), authored);
  });

  test('wakes a compiler-owned host when a live parent write was queued before upgrade, while staying dormant for SSR seeding', () => {
    const seededTag = `static-seeded-before-upgrade-${Date.now()}`;
    const liveTag = `static-live-before-upgrade-${Date.now()}`;
    const meta: TemplateMeta = { v: 8, h: '<p></p>', th: 1, tr: ['message'], ta: ['message'] };
    registerTemplate(seededTag, meta);
    registerTemplate(liveTag, meta);

    const seeded = new HTMLElement() as HTMLElement & { localName: string };
    seeded.localName = seededTag;
    writeComplexProperty(seeded, 'message', 'from SSR', false);

    const live = new HTMLElement() as HTMLElement & { localName: string };
    live.localName = liveTag;
    writeComplexProperty(live, 'message', 'live update', true);

    installTemplateElementRuntime();

    const SeededCtor = registry.get(seededTag)!;
    Object.setPrototypeOf(seeded, SeededCtor.prototype);
    const seededHost = seeded as unknown as {
      $dd(): void;
      $shouldActivateOnBoundaryCommit(): boolean;
      $activateDeferredSSR(): void;
    };
    let seededActivations = 0;
    seededHost.$activateDeferredSSR = () => { seededActivations++; };
    seededHost.$dd();
    assert.equal(seededActivations, 0, 'SSR seeding must keep the static host dormant');
    assert.equal(seededHost.$shouldActivateOnBoundaryCommit(), false);

    const LiveCtor = registry.get(liveTag)!;
    Object.setPrototypeOf(live, LiveCtor.prototype);
    const liveHost = live as unknown as {
      $dd(): void;
      $shouldActivateOnBoundaryCommit(): boolean;
      $activateDeferredSSR(): void;
    };
    let liveActivations = 0;
    liveHost.$activateDeferredSSR = () => { liveActivations++; };
    assert.equal(liveHost.$shouldActivateOnBoundaryCommit(), true);
    liveHost.$dd();
    assert.equal(liveActivations, 1, 'a pre-upgrade live write must wake the static host on upgrade');
  });

  test('noop host preserves live delta over older SSR seed on inherited setters like title', () => {
    const tag = `noop-inherited-setter-${Date.now()}`;
    registerTemplate(tag, { v: 8, h: '', se: 1, th: 1 });

    // Pre-upgrade parent writes arrive BEFORE the static host is defined.
    const host = Object.assign(new HTMLElement(), {
      localName: tag,
      tagName: tag.toUpperCase(),
      isConnected: true,
      firstChild: {},
    }) as HTMLElement & { title?: string };
    writeComplexProperty(host, 'title', 'SSR Seed Title', false);
    writeComplexProperty(host, 'title', 'Live Delta Title', true);

    // Now the static-host runtime defines the NoopTemplateHost subclass.
    window.dispatchEvent(new CustomEvent('webui:templates-registered', {
      detail: { templates: { [tag]: window.__webui!.templates![tag] } },
    }));
    const NoopCtor = registry.get(tag)!;
    let titleValue = '';
    Object.defineProperty(NoopCtor.prototype, 'title', {
      get() { return titleValue; },
      set(v: string) { titleValue = v; },
      configurable: true,
    });

    Object.setPrototypeOf(host, NoopCtor.prototype);
    (host as unknown as { connectedCallback(): void }).connectedCallback();

    assert.equal(titleValue, 'Live Delta Title', 'older SSR seed must not overwrite newer live delta on inherited setter');
  });
});
