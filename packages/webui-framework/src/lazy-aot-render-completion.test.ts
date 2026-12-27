// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { requestWhenRendered } from './render-completion-contract.js';
import { _rll } from './element/lazy-aot.js';

test('_rll auto-installs renderCompletion so $whenRendered works without explicit opt-in', async () => {
  const fakeHost = {
    isConnected: true,
    localName: 'lazy-dialog-host',
    shadowRoot: null,
    parentNode: null,
    assignedSlot: null,
    getRootNode() { return this; },
    contains(other: unknown) { return other === this; },
  } as unknown as Element;

  _rll({
    'lazy-dialog-host::lazy:@0': async () => ({ register() {} }),
  }, {
    'lazy-dialog-host::lazy:@0': { t: 4, o: 'lazy-dialog-host', p: ['open'] },
  });

  // Must resolve instead of rejecting with the missing-renderCompletion error.
  await assert.doesNotReject(() => requestWhenRendered(fakeHost));
});
