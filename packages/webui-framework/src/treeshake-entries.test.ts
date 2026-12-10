// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  FEATURE_ALL,
  FEATURE_CLIENT_MOUNT,
  FEATURE_CONDITIONS,
  FEATURE_CSS_ANY,
  FEATURE_CSS_LIGHT_LINK,
  FEATURE_CSS_MODULE,
  FEATURE_CSS_SHADOW_LINK,
  FEATURE_CSS_STYLE,
  FEATURE_FOR,
  FEATURE_RAW_HTML,
  FEATURE_RENDER_COMPLETION,
  FEATURE_STATIC_HOSTS,
  FEATURE_STREAMING,
} from './features.js';
import { whenRenderedHook } from './render-completion-contract.js';
import { installRenderCompletionRuntime, whenRendered } from './render-completion-entry.js';
import { lightLinkStyles } from './styles/light-link.js';
import { linkStyles } from './styles/link.js';
import { inlineStyles } from './styles/style.js';
import { moduleStyles } from './styles/module.js';
import { componentStyleRuntime } from './element/style-runtime.js';

test('feature bitmask constants are unique powers of two covering FEATURE_ALL', () => {
  const bits = [
    FEATURE_CSS_LIGHT_LINK,
    FEATURE_CSS_SHADOW_LINK,
    FEATURE_CSS_STYLE,
    FEATURE_CSS_MODULE,
    FEATURE_RENDER_COMPLETION,
    FEATURE_FOR,
    FEATURE_RAW_HTML,
    FEATURE_CLIENT_MOUNT,
    FEATURE_STREAMING,
    FEATURE_STATIC_HOSTS,
    FEATURE_CONDITIONS,
  ];
  let combined = 0;
  for (const bit of bits) {
    assert.equal(bit & (bit - 1), 0, `${bit} must be a single power-of-two bit`);
    assert.equal(combined & bit, 0, `${bit} must not overlap another bit`);
    combined |= bit;
  }
  assert.equal(combined, FEATURE_ALL);
  assert.equal(
    FEATURE_CSS_ANY,
    FEATURE_CSS_LIGHT_LINK | FEATURE_CSS_SHADOW_LINK | FEATURE_CSS_STYLE | FEATURE_CSS_MODULE,
  );
});

test('explicit CSS strategy subpaths and startMinimalRuntime install cleanly without full runtime', async () => {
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
    const { startMinimalRuntime } = await import('./runtime.js');
    startMinimalRuntime();
    assert.equal(componentStyleRuntime, undefined, 'styleless minimal runtime installs no CSS engine');

    for (const installer of [lightLinkStyles, linkStyles, inlineStyles, moduleStyles]) {
      assert.equal(typeof installer, 'function');
    }
    startMinimalRuntime({ styles: lightLinkStyles });
    assert.ok(componentStyleRuntime, 'selected strategy installer registers style runtime');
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

test('render-completion subpath registers whenRendered hook', () => {
  installRenderCompletionRuntime();
  assert.equal(whenRenderedHook, whenRendered);
});
