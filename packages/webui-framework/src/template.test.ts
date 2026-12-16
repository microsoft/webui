// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import { isConditionTruthy } from './template-conditions.js';

import {
  getSSRState,
  getTemplate,
  registerTemplateData,
  prepareAssetTemplateData,
  releaseNonRoutedSSRBootstrapState,
  releaseSSRBootstrapState,
  retainSSRState,
  type TemplateMeta,
} from './template.js';
import { TEMPLATE_META_VERSION } from './template-types.js';

describe('compiled condition truthiness', () => {
  test('matches server scalar and collection semantics', () => {
    for (const value of [undefined, null, false, 0, '', [], {}]) {
      assert.equal(isConditionTruthy(value), false);
    }
    for (const value of [true, -1, 'false', [0], [''], { enabled: false }]) {
      assert.equal(isConditionTruthy(value), true);
    }
  });

  test('object presence counts only own enumerable fields', () => {
    assert.equal(isConditionTruthy(Object.create({ inherited: true })), false);
    assert.equal(isConditionTruthy(Object.create(null)), false);
    assert.equal(isConditionTruthy(Object.defineProperty({}, 'hidden', { value: true })), false);
    assert.equal(isConditionTruthy({ hasOwnProperty: false }), true);
  });
});

describe('template registry helpers', () => {
  test('component assets obey the same current-format validation as SSR templates', () => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: { templates: {} } },
    });
    try {
      for (const json of ['{"h":""}', '{"v":1,"h":""}', '{"v":3,"h":""}', '{"v":4,"h":""}', '{"v":5,"h":""}', '{"v":6,"h":""}', '{"v":7,"h":""}', '{"v":9,"h":""}']) {
        assert.throws(
          () => prepareAssetTemplateData({ invalid: JSON.parse(json) }),
          /Unsupported template metadata version/,
        );
      }
      const current: TemplateMeta = { v: TEMPLATE_META_VERSION, h: '<p>Current</p>', tr: ['displayValue'] };
      prepareAssetTemplateData({ current });
      registerTemplateData({ current });
      assert.equal(getTemplate('current'), current);
      assert.equal(current.ta, undefined, 'asset registration does not need to derive attributes before definition');
    } finally {
      if (previous) Object.defineProperty(globalThis, 'window', previous);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });

  test('only the current compiled format is accepted before publication', () => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: { templates: {} } },
    });
    try {
      for (const json of ['{"h":""}', '{"v":1,"h":""}', '{"v":2,"h":""}', '{"v":3,"h":""}', '{"v":4,"h":""}', '{"v":5,"h":""}', '{"v":6,"h":""}', '{"v":7,"h":""}', '{"v":9,"h":""}']) {
        assert.throws(
          () => registerTemplateData({ invalid: JSON.parse(json) }),
          /Unsupported template metadata version/,
        );
        assert.equal(window.__webui!.templates!.invalid, undefined);
      }
      registerTemplateData({ current: { v: TEMPLATE_META_VERSION, h: '<p>Current</p>' } });
      assert.equal(getTemplate('current')?.h, '<p>Current</p>');
    } finally {
      if (previous) Object.defineProperty(globalThis, 'window', previous);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });

  test('getTemplate returns registered metadata from window', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const template: TemplateMeta = { v: TEMPLATE_META_VERSION, h: '<p>Hello</p>' };

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            templates: {
              greeting: template,
            },
          },
        },
        configurable: true,
        writable: true,
      });

      assert.equal(getTemplate('greeting'), template);
      assert.equal(getTemplate('missing'), undefined);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('registerTemplateData preserves inline conditions', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const fn = (): boolean => true;
    const template: TemplateMeta = {
      v: TEMPLATE_META_VERSION,
      h: '<p></p>',
      b: [{ h: '<span></span>' }],
      c: [[[fn, [0]], 0, [0, 0]]],
      p: ['ready'],
    };

    try {
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: {} },
        configurable: true,
        writable: true,
      });

      registerTemplateData({ greeting: template });
      const registered = getTemplate('greeting')!;
      assert.equal((registered.c![0][0][0] as unknown), fn);
      assert.deepEqual(registered.c![0][0][1], [0]);
      assert.equal(window.__webui!.templateFns, undefined);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('registerTemplateData enumerates the template names once', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const template: TemplateMeta = { v: TEMPLATE_META_VERSION, h: '<p>Hello</p>' };
    let enumerations = 0;
    const templates = new Proxy({ greeting: template }, {
      ownKeys(target) {
        enumerations++;
        return Reflect.ownKeys(target);
      },
    });
    try {
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: {} },
        configurable: true,
      });
      registerTemplateData(templates);
      assert.equal(enumerations, 1);
      assert.equal(getTemplate('greeting'), template);
    } finally {
      if (previousWindow) Object.defineProperty(globalThis, 'window', previousWindow);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });

  test('registers root and nested conditions across the flat local block table', () => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const rootCondition = (): boolean => true;
    const childCondition = (): boolean => false;
    const attributeCondition = (): boolean => true;
    const template: TemplateMeta = {
      v: TEMPLATE_META_VERSION,
      h: '',
      c: [[[rootCondition, [0]], 0, [0, 0]]],
      b: [
        { h: '', c: [[[childCondition, [1]], 1, [0, 0]]] },
        { h: '<button></button>', a: [['disabled', 2, [attributeCondition, [2]]]] },
      ],
      p: ['visible', 'expanded', 'disabled'],
    };
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: {} },
    });
    try {
      registerTemplateData({ nested: template });
      assert.equal(template.c![0][0][0], rootCondition);
      assert.equal(template.b![0].c![0][0][0], childCondition);
      const attribute = template.b![1].a![0];
      assert.ok(attribute[1] === 2);
      assert.equal(attribute[2][0], attributeCondition);
    } finally {
      if (previous) Object.defineProperty(globalThis, 'window', previous);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });

  test('registerTemplateData rejects component styles in the removed third argument', () => {
    assert.throws(() => Reflect.apply(registerTemplateData, null, [{}, undefined, {}]),
      /Pass component styles as the second argument/);
  });

  test('incompatible template versions reject the whole template batch', () => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const registry = {};
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: { __webui: { templates: registry } },
    });
    try {
      const invalid = JSON.parse('{"v":6,"h":""}') as TemplateMeta;
      assert.throws(() => prepareAssetTemplateData({ invalid }), /Unsupported template metadata version/);
      assert.throws(
        () => registerTemplateData({ valid: { v: TEMPLATE_META_VERSION, h: '' }, invalid }),
        /Unsupported template metadata version/,
      );
      assert.deepEqual(registry, {});
    } finally {
      if (previous) Object.defineProperty(globalThis, 'window', previous);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });

  test('registerTemplateData does not re-announce styles it already registered', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    let announcedStyles: unknown = 'not-dispatched';

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {},
          dispatchEvent(event: Event): boolean {
            announcedStyles = (event as CustomEvent<{
              componentStyles?: unknown;
            }>).detail.componentStyles;
            return true;
          },
        },
        configurable: true,
        writable: true,
      });
      Object.defineProperty(globalThis, 'document', {
        value: { nodeType: 9 },
        configurable: true,
        writable: true,
      });

      registerTemplateData(
        { 'style-card': { v: TEMPLATE_META_VERSION, h: '<p>Styled</p>' } },
        {
          version: 1,
          strategy: 'style',
          resources: {
            'style-card': { kind: 'style', css: '.style-card{}' },
          },
          closures: { 'style-card': ['style-card'] },
        },
      );

      assert.equal(announcedStyles, undefined);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
      if (previousDocument) {
        Object.defineProperty(globalThis, 'document', previousDocument);
      } else {
        Reflect.deleteProperty(globalThis, 'document');
      }
    }
  });

  test('getTemplate loads inline condition plans from bootstrapped metadata', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const template: TemplateMeta = {
      v: TEMPLATE_META_VERSION,
      h: '<p></p>',
      b: [{ h: '<span></span>' }],
      c: [[[[0], [0]], 0, [0, 0]]],
      p: ['ready'],
    };

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            inventory: '0c',
            state: { title: 'Hello' },
            templates: { greeting: template },
          },
        },
        configurable: true,
        writable: true,
      });

      const registered = getTemplate('greeting')!;
      assert.deepEqual(registered.c![0][0][0], [0]);
      assert.equal(window.__webui!.inventory, '0c');
      assert.deepEqual(window.__webui!.state, { title: 'Hello' });
      assert.equal(window.__webui!.templateFns, undefined);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('independently registers early and late condition plans', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const template = (code: number): TemplateMeta => ({
      v: TEMPLATE_META_VERSION,
      h: '<p></p>',
      b: [{ h: '<span></span>' }],
      c: [[[[code], [0]], 0, [0, 0]]],
      p: ['ready'],
    });
    const first = template(0);
    const second = template(1);
    const late = template(0);

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            templates: { first, second },
          },
        },
        configurable: true,
        writable: true,
      });

      assert.equal(getTemplate('first'), first);
      window.__webui!.templates!.late = late;
      assert.equal(getTemplate('late'), late);
      assert.deepEqual(getTemplate('second')?.c?.[0][0][0], [1]);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('getTemplate loads webui-data without componentStyles and preserves eager runtime metadata', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    let removed = false;

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            componentAssetStyles: { 'lazy-panel': ['/lazy-panel.css'] },
          },
        },
        configurable: true,
        writable: true,
      });
      Object.defineProperty(globalThis, 'document', {
        value: {
          getElementById(id: string) {
            if (id !== 'webui-data') return null;
            return {
              textContent: '{"inventory":"0c","state":{"title":"Hello"},"templates":{"greeting":{"v":8,"h":"<p></p>","b":[{"h":"<span></span>"}],"c":[[[[0],[0]],0,[0,0]]],"p":["ready"]}}}',
              remove() { removed = true; },
            };
          },
        },
        configurable: true,
        writable: true,
      });

      const registered = getTemplate('greeting')!;
      assert.deepEqual(registered.c![0][0][0], [0]);
      assert.equal(window.__webui!.inventory, '0c');
      assert.deepEqual(window.__webui!.state, { title: 'Hello' });
      assert.equal(window.__webui!.componentStyles, undefined);
      assert.deepEqual(
        window.__webui!.componentAssetStyles,
        { 'lazy-panel': ['/lazy-panel.css'] },
      );
      assert.equal(removed, true);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
      if (previousDocument) {
        Object.defineProperty(globalThis, 'document', previousDocument);
      } else {
        Reflect.deleteProperty(globalThis, 'document');
      }
    }
  });

  test('releases one-shot SSR state without dropping template metadata', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const template: TemplateMeta = { v: TEMPLATE_META_VERSION, h: '<p>Hello</p>' };
    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            state: { title: 'Hello' },
            templates: { greeting: template },
          },
        },
        configurable: true,
        writable: true,
      });

      releaseSSRBootstrapState();

      assert.equal(window.__webui!.state, undefined);
      assert.equal(window.__webui!.templates!.greeting, template);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('keeps one-shot state while the router owns startup', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            chain: [{ component: 'lazy-route' }],
            state: { title: 'Server title' },
            templateHostExclusions: new Set(['lazy-route']),
          },
        },
        configurable: true,
        writable: true,
      });

      releaseNonRoutedSSRBootstrapState();
      assert.deepEqual(window.__webui!.state, { title: 'Server title' });
      delete window.__webui!.chain;
      releaseNonRoutedSSRBootstrapState();
      assert.deepEqual(
        window.__webui!.state,
        { title: 'Server title' },
        'the durable router marker must outlive its one-shot chain snapshot',
      );
      delete window.__webui!.templateHostExclusions;
      releaseNonRoutedSSRBootstrapState();
      assert.equal(window.__webui!.state, undefined);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('getSSRState reads bootstrap state and retainSSRState holds it until leases settle or expire', async () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    try {
      Object.defineProperty(globalThis, 'window', {
        value: {
          __webui: {
            state: { title: 'Hello', count: 42 },
          },
        },
        configurable: true,
        writable: true,
      });

      assert.deepEqual(getSSRState(), { title: 'Hello', count: 42 });
      assert.equal(getSSRState<string>('title'), 'Hello');
      assert.equal(getSSRState('toString'), undefined, 'prototype properties must not leak through getSSRState');

      let finishChunk!: () => void;
      const chunkWork = new Promise<void>((resolve) => { finishChunk = resolve; });
      const releaseManual = retainSSRState(undefined, 0);
      retainSSRState(chunkWork, 0);

      releaseNonRoutedSSRBootstrapState();
      assert.deepEqual(getSSRState(), { title: 'Hello', count: 42 }, 'active leases must defer bootstrap state release');

      finishChunk();
      await chunkWork;
      await Promise.resolve();
      assert.deepEqual(getSSRState(), { title: 'Hello', count: 42 }, 'remaining manual lease must still hold state');

      releaseManual();
      assert.equal(getSSRState(), undefined, 'state must release immediately when final lease settles');
      assert.equal((window.__webui as Record<string, unknown>)._sl, undefined);
      assert.equal((window.__webui as Record<string, unknown>)._rb, undefined);

      // Timeout safety cap releases an abandoned lease automatically.
      window.__webui!.state = { title: 'Timed' };
      retainSSRState(undefined, 20);
      releaseNonRoutedSSRBootstrapState();
      assert.equal(getSSRState('title'), 'Timed');
      await new Promise((resolve) => setTimeout(resolve, 45));
      assert.equal(getSSRState(), undefined, 'abandoned lease must auto-release on timeout');

      // Forced release cancels outstanding leases immediately.
      window.__webui!.state = { title: 'Forced' };
      retainSSRState(undefined, 60_000);
      releaseSSRBootstrapState();
      assert.equal(getSSRState(), undefined);
      assert.equal((window.__webui as Record<string, unknown>)._sl, undefined);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
    }
  });

  test('retainSSRState falls back to the 15s safety cap for 0, negative, NaN, and Infinity timeouts', (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    try {
      for (const badTimeout of [0, -100, Number.NaN, Number.POSITIVE_INFINITY]) {
        Object.defineProperty(globalThis, 'window', {
          value: { __webui: { state: { badTimeout } } },
          configurable: true,
          writable: true,
        });
        retainSSRState(undefined, badTimeout);
        releaseNonRoutedSSRBootstrapState();
        t.mock.timers.tick(14_999);
        assert.notEqual(getSSRState(), undefined, `lease must stay open until 15s cap (${String(badTimeout)})`);
        t.mock.timers.tick(1);
        assert.equal(getSSRState(), undefined, `invalid timeout ${String(badTimeout)} must fall back to 15s cap`);
      }

      // Clamping to signed 32-bit timer max prevents immediate overflow on Number.MAX_SAFE_INTEGER.
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: { state: { clamped: true } } },
        configurable: true,
        writable: true,
      });
      const releaseClamped = retainSSRState(undefined, Number.MAX_SAFE_INTEGER);
      releaseNonRoutedSSRBootstrapState();
      t.mock.timers.tick(60_000);
      assert.deepEqual(getSSRState(), { clamped: true }, 'clamped large timeout must not expire immediately');
      releaseClamped();
      assert.equal(getSSRState(), undefined);

      // Pre-runtime timeout deletes state even when startRuntime() never installed _rb.
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: { state: { preRuntime: true } } },
        configurable: true,
        writable: true,
      });
      retainSSRState(undefined, 15_000);
      t.mock.timers.tick(15_000);
      assert.equal(window.__webui!.state, undefined, 'pre-runtime safety timeout must free state when _rb was never installed');

      // Routed startup that already deleted `chain` and installed its own `_rb` while retaining
      // an empty `templateHostExclusions` Set must not have its `_rb` overwritten by `hydration-complete`.
      const routerBag: Record<string, unknown> = {
        state: { routed: true },
        templateHostExclusions: new Set<string>(),
      };
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: routerBag },
        configurable: true,
        writable: true,
      });
      const releaseRouted = retainSSRState(undefined, 15_000);
      let routerRbCalls = 0;
      routerBag._rb = () => {
        routerRbCalls++;
        if (!routerBag._sl) delete routerBag.state;
      };
      releaseNonRoutedSSRBootstrapState();
      releaseRouted();
      assert.equal(routerRbCalls, 1, 'existing router _rb callback must be preserved');
      assert.equal(routerBag.state, undefined, 'router _rb must release state once final lease settles');
    } finally {
      t.mock.timers.reset();
      if (previousWindow) Object.defineProperty(globalThis, 'window', previousWindow);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });

  test('registerTemplateData without template-cache preserves pre-registered full HTML over later se: 1 entries', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    try {
      Object.defineProperty(globalThis, 'window', {
        value: { __webui: {} },
        configurable: true,
        writable: true,
      });
      registerTemplateData({ 'full-first-el': { v: TEMPLATE_META_VERSION, h: '<p>Full</p>' } });
      registerTemplateData({ 'full-first-el': { v: TEMPLATE_META_VERSION, h: '', se: 1 } });
      assert.equal(window.__webui!.templates!['full-first-el'].h, '<p>Full</p>');
      assert.equal(window.__webui!.templates!['full-first-el'].se, undefined);
      // Conversely, a full template upgrades a prior se: 1 entry.
      registerTemplateData({ 'elided-first-el': { v: TEMPLATE_META_VERSION, h: '', se: 1 } });
      registerTemplateData({ 'elided-first-el': { v: TEMPLATE_META_VERSION, h: '<p>Upgraded</p>' } });
      assert.equal(window.__webui!.templates!['elided-first-el'].h, '<p>Upgraded</p>');
    } finally {
      if (previousWindow) Object.defineProperty(globalThis, 'window', previousWindow);
      else Reflect.deleteProperty(globalThis, 'window');
    }
  });
});
