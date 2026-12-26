// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  FEATURE_ALL,
  FEATURE_CLIENT_MOUNT,
  FEATURE_CONDITIONS,
  FEATURE_FOR,
  FEATURE_FORMS,
  FEATURE_HYDRATE,
  FEATURE_LAZY,
  FEATURE_RAW_HTML,
  FEATURE_STREAMING,
  FEATURE_WORK_POLICY,
} from './features.js';
import {
  installRenderCompletionRuntime,
  renderCompletion,
  whenRendered,
} from './render-completion-entry.js';
import { lightLinkStyles } from './styles/light-link.js';
import { linkStyles } from './styles/link.js';
import { inlineStyles } from './styles/style.js';
import { moduleStyles } from './styles/module.js';
import { componentStyleRuntime } from './element/style-runtime.js';

test('feature bitmask constants are unique powers of two covering FEATURE_ALL', () => {
  const bits = [
    FEATURE_FOR,
    FEATURE_RAW_HTML,
    FEATURE_CLIENT_MOUNT,
    FEATURE_STREAMING,
    FEATURE_CONDITIONS,
    FEATURE_FORMS,
    FEATURE_HYDRATE,
    FEATURE_LAZY,
    FEATURE_WORK_POLICY,
  ];
  let combined = 0;
  for (const bit of bits) {
    assert.equal(bit & (bit - 1), 0, `${bit} must be a single power-of-two bit`);
    assert.equal(combined & bit, 0, `${bit} must not overlap another bit`);
    combined |= bit;
  }
  assert.equal(combined, FEATURE_ALL);
});

test('pure-ESM startRuntime installs only opted-in style, static-host, and render-completion runtimes', async () => {
  const savedHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedDoc = Object.getOwnPropertyDescriptor(globalThis, 'document');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');

  const mockWindow = Object.assign(new EventTarget(), { __webui: {} });
  Object.defineProperties(globalThis, {
    HTMLElement: { configurable: true, value: class {} },
    window: { configurable: true, value: mockWindow },
    document: { configurable: true, value: { readyState: 'complete', getElementById: () => null } },
    customElements: {
      configurable: true,
      value: { get: () => undefined, define() {} },
    },
  });

  try {
    const { startRuntime } = await import('./runtime.js');
    const { staticHosts } = await import('./static-hosts.js');
    const {
      hydrationCompletion,
      installHydrationCompletionRuntime,
      whenHydrated,
    } = await import('./hydration-completion.js');
    startRuntime();
    assert.equal(componentStyleRuntime, undefined, 'bare startRuntime() installs no CSS engine');

    for (const installer of [
      lightLinkStyles,
      linkStyles,
      inlineStyles,
      moduleStyles,
      staticHosts,
      renderCompletion,
      hydrationCompletion,
    ]) {
      assert.equal(typeof installer, 'function');
    }
    assert.equal(installHydrationCompletionRuntime, hydrationCompletion);
    assert.equal(typeof whenHydrated, 'function');
    startRuntime({ styles: inlineStyles, renderCompletion: hydrationCompletion });
    assert.ok(componentStyleRuntime, 'selected strategy installer activates the style runtime');
    assert.equal(typeof window.__webuiRegisterComponentStyles, 'function');
  } finally {
    for (const [name, desc] of [
      ['HTMLElement', savedHtml],
      ['window', savedWindow],
      ['document', savedDoc],
      ['customElements', savedCustom],
    ] as const) {
      if (desc) Object.defineProperty(globalThis, name, desc);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test('render-completion subpath exports whenRendered and installs cleanly when enabled', () => {
  installRenderCompletionRuntime();
  assert.equal(typeof whenRendered, 'function');
});
