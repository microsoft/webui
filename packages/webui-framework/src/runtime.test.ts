// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { hydrationStart, hydrationEnd } from './lifecycle.js';
import {
  componentStyleRuntime,
  requireComponentStyleRuntime,
} from './element/style-runtime.js';
import { catalogFor, type ComponentStyles } from './element/style-catalog.js';

test('startup installs styles before early declarations and waits for missing metadata', async t => {
  const saved = ['HTMLElement', 'window', 'document', 'customElements'].map(name =>
    [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  const constructors = new Map<string, CustomElementConstructor>();
  const observedBootstrap: unknown[] = [];
  const completedAt: number[] = [];
  const styles: ComponentStyles = {
    version: 1,
    strategy: 'style',
    resources: { shared: { kind: 'style', css: 'p { color: red; }' } },
    closures: { 'early-widget': ['shared'] },
  };
  let bootstrapReads = 0;
  t.mock.timers.enable({ apis: ['setTimeout'] });
  Object.defineProperties(globalThis, {
    HTMLElement: { configurable: true, value: class {} },
    window: {
      configurable: true,
      value: Object.assign(new EventTarget(), {
        __webui: {
          state: { bootstrap: 'server' },
          componentStyles: styles,
          templates: { 'early-widget': { v: 8, h: '', th: 1, tr: ['title'], ta: ['title'] } },
        },
      }),
    },
    document: {
      configurable: true,
      value: {
        readyState: 'complete',
        getElementById() { bootstrapReads++; return null; },
      },
    },
    customElements: {
      configurable: true,
      value: {
        get: (name: string) => constructors.get(name),
        define(name: string, ctor: CustomElementConstructor) {
          assert.equal(constructors.has(name), false, 'a definition is installed once');
          constructors.set(name, ctor);
          if (name === 'early-widget' || name === 'arriving-widget') {
            assert.ok(componentStyleRuntime, 'normal startup installs styles before hydration');
            hydrationStart();
            observedBootstrap.push(window.__webui?.state?.bootstrap);
            hydrationEnd();
          }
        },
      },
    },
  });
  try {
    const { WebUIElement } = await import('./index.js');
    const { startRuntime } = await import('./runtime.js');
    const { inlineStyles } = await import('./styles/style.js');
    const { staticHosts } = await import('./static-hosts.js');
    const {
      registerTemplateData,
      releaseSSRBootstrapState,
      staticBootstrapState,
    } = await import('./template-registry.js');
    class EarlyWidget extends WebUIElement {}
    class ArrivingWidget extends WebUIElement {}
    class MissingWidget extends WebUIElement {}

    EarlyWidget.define('early-widget');
    ArrivingWidget.define('arriving-widget');
    MissingWidget.define('missing-widget');
    assert.equal(constructors.size, 0, 'declarations wait for explicit runtime startup');
    assert.throws(() => EarlyWidget.define('early-widget'), /already pending definition/);
    const preStartStyles: ComponentStyles = {
      version: 1,
      strategy: 'style',
      resources: { 'arriving-style': { kind: 'style', css: 'span { color: blue; }' } },
      closures: { 'arriving-widget': ['arriving-style'] },
    };
    registerTemplateData(
      { 'arriving-widget': { v: 8, h: '', tr: ['count'], ta: ['count'] } },
      preStartStyles,
    );
    assert.equal(constructors.size, 0, 'metadata delivery must not start queued declarations');
    assert.equal(bootstrapReads, 0, 'declarations do not consume metadata before installers');
    assert.throws(
      () => requireComponentStyleRuntime('arriving-widget', { v: 8, h: '<span></span>' }, document),
      /Pass \{ styles \} to startRuntime\(\) before mounting styled <arriving-widget>/,
      'pre-startup queued componentStyles still fail fast if no style runtime is installed',
    );
    assert.equal(
      requireComponentStyleRuntime('arriving-widget', { v: 8, h: '<span></span>' }, document, true),
      undefined,
      'Light DOM SSR-only Style/Link mounts do not require a client style runtime',
    );
    // Cross-payload pre-start lookup: closure in window.__webui referencing module resource in queued payload.
    window.__webui!.componentStyles!.closures['cross-mod'] = ['queued-mod'];
    registerTemplateData(
      { 'cross-mod': { v: 8, h: '<span></span>' } },
      {
        version: 1,
        strategy: 'module',
        resources: { 'queued-mod': { kind: 'module', specifier: '#webui-style/queued-mod', css: '.q{}' } },
        closures: {},
      },
    );
    assert.throws(
      () => requireComponentStyleRuntime('cross-mod', { v: 8, h: '<span></span>' }, document, true),
      /Pass \{ styles \} to startRuntime\(\) before mounting styled <cross-mod>/,
      'Light DOM SSR mount with module resource from another payload still requires moduleStyles',
    );
    delete window.__webui!.componentStyles!.closures['cross-mod'];
    delete (window.__webui!.componentStyles!.resources as Record<string, unknown>)['queued-mod'];

    await import('./template-cache-entry.js');
    assert.equal(componentStyleRuntime, undefined, 'pure imports do not install styles');
    assert.equal(Object.hasOwn(window, '__webuiRegisterComponentStyles'), false);
    window.addEventListener('webui:hydration-complete', () => completedAt.push(constructors.size));
    startRuntime({ styles: inlineStyles, staticHosts });
    const installedStyles = componentStyleRuntime;
    assert.equal(
      requireComponentStyleRuntime('link-tag', { v: 8, h: '<link rel="stylesheet" href="/a.css">' }, document),
      installedStyles,
      'installed style runtime must be returned even when Shadow Link capability bit is absent',
    );
    const registerStyles = window.__webuiRegisterComponentStyles;
    assert.equal(typeof registerStyles, 'function');
    assert.deepEqual(observedBootstrap, ['server', 'server'], 'queued roots retain the same initial SSR state');
    assert.deepEqual(completedAt, [2], 'startup completes only after the available declarations register');
    assert.equal(customElements.get('early-widget'), EarlyWidget);
    assert.equal(customElements.get('arriving-widget'), ArrivingWidget);
    assert.equal(customElements.get('missing-widget'), undefined);
    assert.deepEqual(Reflect.get(EarlyWidget, 'observedAttributes'), ['title']);
    assert.deepEqual(Reflect.get(ArrivingWidget, 'observedAttributes'), ['count']);

    assert.equal(window.__webui?.state, undefined, 'hydration completion releases global bootstrap state');
    assert.deepEqual(
      staticBootstrapState(),
      { bootstrap: 'server' },
      'scheduled static-host installer retains bootstrap state until the deferred tick',
    );
    // Repeated startRuntime() before the deferred timer fires must not clear the pending hold.
    startRuntime({ styles: inlineStyles, staticHosts });
    assert.deepEqual(
      staticBootstrapState(),
      { bootstrap: 'server' },
      'repeated startup before deferred static-host installation preserves held bootstrap state',
    );
    t.mock.timers.tick(0);
    assert.equal(staticBootstrapState(), undefined, 'static-host installer releases held bootstrap state');
    assert.equal(customElements.get('early-widget'), EarlyWidget, 'authored definitions win over static hosts');
    startRuntime({ styles: inlineStyles, staticHosts });
    assert.equal(componentStyleRuntime, installedStyles, 'repeated startup shares one style runtime');
    assert.equal(window.__webuiRegisterComponentStyles, registerStyles, 'repeated startup does not allocate another bridge');
    window.__webui!.state = { leaked: true };
    releaseSSRBootstrapState();
    assert.equal(
      staticBootstrapState(),
      undefined,
      'startup after activation must not leave a bootstrap hold that retains released state',
    );
    t.mock.timers.tick(0);
    assert.equal(constructors.size, 2, 'repeated startup does not repeat definitions');

    registerTemplateData({ 'missing-widget': { v: 8, h: '', tr: ['value'], ta: ['value'] } });
    assert.equal(customElements.get('missing-widget'), MissingWidget);
    assert.deepEqual(Reflect.get(MissingWidget, 'observedAttributes'), ['value']);

    class ImmediateWidget extends WebUIElement {}
    registerTemplateData({ 'immediate-widget': { v: 8, h: '' } });
    ImmediateWidget.define('immediate-widget');
    assert.equal(customElements.get('immediate-widget'), ImmediateWidget, 'later definitions are synchronous');

    const catalog = catalogFor(document);
    assert.equal(
      catalog.resources.size,
      3,
      'both pre-startup registerTemplateData() styles and SSR styles enter the shared document catalog',
    );
    assert.deepEqual(
      catalog.resources.get('arriving-style'),
      preStartStyles.resources['arriving-style'],
      'pre-startup componentStyles registered before startRuntime({ styles }) must be flushed into the catalog',
    );
    assert.deepEqual(catalog.closures.get('arriving-widget'), ['arriving-style']);
    assert.ok(registerStyles);
    await registerStyles({
      ...styles, closures: { 'route-widget': ['shared'] },
    });
    const { defineComponentAsset } = await import('./component-asset-runtime.js');
    const assetStyles: ComponentStyles = {
      ...styles, closures: { 'asset-widget': ['shared'] },
    };
    await defineComponentAsset({
      type: 'webui-component-asset', version: 4, root: 'asset-widget', externalComponents: [],
      imports: [{
        templates: { 'asset-widget': { v: 8, h: '<p>Asset</p>', th: 1 } },
        componentStyles: assetStyles,
      }],
      componentStyles: assetStyles,
    }).preload();
    assert.equal(catalogFor(document), catalog, 'asset and router registration share the SSR catalog');
    assert.equal(catalog.resources.size, 3, 'shared resource IDs are not duplicated by delivery paths');
    for (const tag of ['early-widget', 'route-widget', 'asset-widget']) {
      assert.deepEqual(catalog.closures.get(tag), ['shared']);
    }
  } finally {
    for (const [name, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
