// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { applyBoundaryBootstrap } from './streaming-bootstrap.js';
import { registerAotTemplates } from './element/dom.js';

test('progressive and AOT resource identity is checked before state can mutate', () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const runtime = { buildId: 'document-build', state: { kept: true } };
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: Object.assign(new EventTarget(), { __webui: runtime }),
  });
  try {
    assert.throws(() => registerAotTemplates({}, undefined, 'other-build'), /different builds/);
    assert.throws(() => applyBoundaryBootstrap({
      buildId: 'different-build',
      declarationId: 0,
      componentStyles: { version: 1, strategy: 'style', resources: {}, closures: {} },
    }), /different document build/);
    assert.deepEqual(runtime.state, { kept: true });
    assert.equal(runtime.buildId, 'document-build');
  } finally {
    if (previous) Object.defineProperty(globalThis, 'window', previous);
    else Reflect.deleteProperty(globalThis, 'window');
  }
});
