// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import './browser-shim.js';
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { acceptStyleInventory, clearStyleInventory, inventoryEpoch } from './inventory.js';

test('concurrent resource responses merge rather than replace unrelated bits', () => {
  window.__webui = { styleInventory: '01' };
  const epoch = inventoryEpoch();
  acceptStyleInventory('05', epoch);
  acceptStyleInventory('09', epoch);
  assert.equal(window.__webui.styleInventory, '0d');
  acceptStyleInventory('8001', epoch);
  assert.equal(window.__webui.styleInventory, '8d01');
});

test('an old resource response cannot resurrect style inventory after epoch reset', () => {
  window.__webui = { styleInventory: 'ff' };
  const epoch = inventoryEpoch();
  clearStyleInventory();
  assert.equal(window.__webui.styleInventory, '');
  assert.equal(inventoryEpoch(), epoch + 1);
  acceptStyleInventory('ff', epoch);
  assert.equal(window.__webui.styleInventory, '');
  acceptStyleInventory('02', inventoryEpoch());
  assert.equal(window.__webui.styleInventory, '02');
});

test('malformed inventories fail without mutating the committed value', () => {
  window.__webui = { styleInventory: '01' };
  assert.throws(() => acceptStyleInventory('0z', inventoryEpoch()), /Invalid style inventory/);
  assert.equal(window.__webui.styleInventory, '01');
});
