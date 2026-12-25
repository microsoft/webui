// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import fc from 'fast-check';

interface FcRow {
  id: string;
  label: string;
}

type ListOp =
  | { kind: 'insert'; at: number; row: FcRow }
  | { kind: 'remove'; at: number }
  | { kind: 'swap'; a: number; b: number }
  | { kind: 'reverse' }
  | { kind: 'rename'; at: number; label: string };

const arbId = fc.constantFrom('k0', 'k1', 'k2', 'k3', 'k4', 'k5', 'k6', 'k7');
const arbLabel = fc.constantFrom('Alpha', 'Beta', 'Gamma', 'Delta', 'A🙂', 'x<y>&z');

const arbOp: fc.Arbitrary<ListOp> = fc.oneof(
  fc.record({
    kind: fc.constant('insert' as const),
    at: fc.nat(8),
    row: fc.record({ id: arbId, label: arbLabel }),
  }),
  fc.record({ kind: fc.constant('remove' as const), at: fc.nat(8) }),
  fc.record({ kind: fc.constant('swap' as const), a: fc.nat(8), b: fc.nat(8) }),
  fc.constant({ kind: 'reverse' as const }),
  fc.record({ kind: fc.constant('rename' as const), at: fc.nat(8), label: arbLabel }),
);

test.describe('fast-check browser conformance oracles', () => {
  test('randomized <for> keyed mutations preserve DOM order, row identity, and focused input caret', async ({ page }) => {
    await page.goto('/fastcheck-oracle/fixture.html');
    await page.waitForSelector('test-fc-list');

    // Generate 12 deterministic randomized operation sequences (up to 15 ops each)
    // and execute them directly against the real hydrated browser component.
    const sequences = fc.sample(fc.array(arbOp, { minLength: 5, maxLength: 15 }), {
      numRuns: 12,
      seed: 0x2026_1219,
    });

    const summary = await page.evaluate(async (seqs: ListOp[][]) => {
      const host = document.querySelector('test-fc-list') as HTMLElement & {
        rows: FcRow[];
        $whenRendered(): Promise<void>;
      };
      const root = host.shadowRoot ?? host;

      const stampRowIdentity = (): Map<string, Element> => {
        const map = new Map<string, Element>();
        for (const li of root.querySelectorAll('li.row')) {
          const id = li.getAttribute('data-id');
          if (id) map.set(id, li);
        }
        return map;
      };

      let totalOps = 0;
      let focusChecks = 0;

      for (const ops of seqs) {
        let model: FcRow[] = [
          { id: 'k0', label: 'Alpha' },
          { id: 'k1', label: 'Beta' },
          { id: 'k2', label: 'Gamma' },
        ];
        host.rows = model.slice();
        await host.$whenRendered();

        for (const op of ops) {
          totalOps += 1;
          const prevMap = stampRowIdentity();

          // Focus the middle row's input and place the caret before reordering.
          let focusedKey: string | null = null;
          let expectedStart = 0;
          if (model.length > 0) {
            const targetRow = model[Math.floor(model.length / 2)];
            const targetLi = prevMap.get(targetRow.id);
            const input = targetLi?.querySelector('input.edit') as HTMLInputElement | null;
            if (input) {
              input.value = `draft-${targetRow.id}`;
              input.focus();
              expectedStart = 3;
              input.setSelectionRange(expectedStart, expectedStart);
              focusedKey = targetRow.id;
            }
          }

          switch (op.kind) {
            case 'insert': {
              // Keep keys unique so identity & focus preservation hold strictly.
              if (!model.some(r => r.id === op.row.id)) {
                const at = model.length === 0 ? 0 : op.at % (model.length + 1);
                model = [...model.slice(0, at), op.row, ...model.slice(at)];
              }
              break;
            }
            case 'remove': {
              if (model.length > 0) {
                const at = op.at % model.length;
                model = [...model.slice(0, at), ...model.slice(at + 1)];
              }
              break;
            }
            case 'swap': {
              if (model.length > 1) {
                const a = op.a % model.length;
                const b = op.b % model.length;
                const copy = model.slice();
                [copy[a], copy[b]] = [copy[b], copy[a]];
                model = copy;
              }
              break;
            }
            case 'reverse':
              model = model.slice().reverse();
              break;
            case 'rename': {
              if (model.length > 0) {
                const at = op.at % model.length;
                const copy = model.slice();
                copy[at] = { ...copy[at], label: op.label };
                model = copy;
              }
              break;
            }
          }

          host.rows = model;
          await host.$whenRendered();

          // Assert exact DOM order & text against reference model.
          const renderedLis = Array.from(root.querySelectorAll('li.row'));
          if (renderedLis.length !== model.length) {
            throw new Error(`row count mismatch: got ${renderedLis.length}, expected ${model.length}`);
          }
          for (let i = 0; i < model.length; i++) {
            const li = renderedLis[i];
            const id = li.getAttribute('data-id');
            const label = li.querySelector('.label')?.textContent ?? '';
            if (id !== model[i].id || label !== model[i].label) {
              throw new Error(`row[${i}] mismatch: got (${id}, ${label}), expected (${model[i].id}, ${model[i].label})`);
            }
            const prevLi = prevMap.get(model[i].id);
            if (prevLi && prevLi !== li) {
              throw new Error(`row ${model[i].id} lost DOM element identity`);
            }
          }

          // When the focused key survived the mutation, verify its input kept DOM focus & caret.
          if (focusedKey && model.some(r => r.id === focusedKey)) {
            const survivingLi = root.querySelector(`li.row[data-id="${focusedKey}"]`);
            const survivingInput = survivingLi?.querySelector('input.edit') as HTMLInputElement | null;
            const active = (root instanceof ShadowRoot ? root.activeElement : document.activeElement);
            if (active !== survivingInput) {
              throw new Error(`focused input for ${focusedKey} lost focus after ${op.kind}`);
            }
            if (survivingInput?.selectionStart !== expectedStart) {
              throw new Error(`caret drifted for ${focusedKey}: got ${survivingInput?.selectionStart}, expected ${expectedStart}`);
            }
            focusChecks += 1;
          }
        }
      }

      return { totalOps, focusChecks };
    }, sequences);

    expect(summary.totalOps).toBeGreaterThanOrEqual(60);
    expect(summary.focusChecks).toBeGreaterThan(20);
  });
});
