// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('nested repeat fixture', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForSelector('test-nested-repeat');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-nested-repeat');
      return el && (el as any).$ready === true;
    });
  });

  test('resolves outer scope values inside nested repeat items', async ({ page }) => {
    await page.locator('test-nested-repeat .load').click();

    await expect(page.locator('test-nested-repeat h2')).toHaveText(['Color', 'Size']);
    await expect(page.locator('test-nested-repeat .value')).toHaveText(['Black', 'Blue', 'S', 'M']);
    await expect(page.locator('test-nested-repeat .value').nth(1)).toBeDisabled();

    const groups = await page.locator('test-nested-repeat .value').evaluateAll((elements) => {
      return elements.map((element) => element.getAttribute('data-group'));
    });

    expect(groups).toEqual(['Color', 'Color', 'Size', 'Size']);
  });

  test('updating groups multiple times does not accumulate duplicates', async ({ page }) => {
    await page.locator('test-nested-repeat .load').click();
    await expect(page.locator('test-nested-repeat .value')).toHaveCount(4);

    for (let i = 0; i < 5; i++) {
      await page.evaluate(() => {
        (document.querySelector('test-nested-repeat') as any).updateGroups();
      });
    }

    await expect(page.locator('test-nested-repeat .value')).toHaveCount(4);
    await expect(page.locator('test-nested-repeat .value')).toHaveText(['Black', 'Blue', 'S', 'M']);

    const groups = await page.locator('test-nested-repeat .value').evaluateAll((elements) => {
      return elements.map((element) => element.getAttribute('data-group'));
    });
    expect(groups).toEqual(['Color', 'Color', 'Size', 'Size']);
  });

  test('shrinking an inner list removes items correctly', async ({ page }) => {
    await page.locator('test-nested-repeat .load').click();
    await expect(page.locator('test-nested-repeat .value')).toHaveCount(4);

    await page.evaluate(() => {
      (document.querySelector('test-nested-repeat') as any).shrinkFirstGroup();
    });

    await expect(page.locator('test-nested-repeat .value')).toHaveCount(3);
    await expect(page.locator('test-nested-repeat .value')).toHaveText(['Blue', 'S', 'M']);
  });
});

// ── SSR hydration regression (#175 / #176) ──────────────────────
// Exercises in-place hydration of a single-root block, where the walk
// starts at the block's own root element rather than at its section root.
// Bindings deeper than that root must still resolve, and the original
// defect left inner repeats unable to find their parent or markers.

test.describe('nested repeat SSR hydration', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForSelector('test-nested-repeat');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-nested-repeat');
      return el && (el as any).$ready === true;
    });
  });

  test('inner repeat items preserve attributes from SSR', async ({ page }) => {
    const groups = await page.locator('test-nested-repeat .value').evaluateAll(
      (els) => els.map((el) => el.getAttribute('data-group')),
    );
    expect(groups).toEqual(['Color', 'Color', 'Size', 'Size']);

    // The disabled attribute on "Blue" must survive hydration
    await expect(page.locator('test-nested-repeat .value').nth(1)).toBeDisabled();
    await expect(page.locator('test-nested-repeat .value').nth(0)).toBeEnabled();
  });

  test('reactive update after SSR hydration does not duplicate inner items', async ({ page }) => {
    await expect(page.locator('test-nested-repeat .value')).toHaveCount(4);

    // Trigger a reactive update with new object references
    await page.evaluate(() => {
      (document.querySelector('test-nested-repeat') as any).updateGroups();
    });

    // Must still be exactly 4 — no SSR ghosts left behind
    await expect(page.locator('test-nested-repeat .value')).toHaveCount(4);
    await expect(page.locator('test-nested-repeat .value')).toHaveText([
      'Black', 'Blue', 'S', 'M',
    ]);
  });

  test('growing inner list after SSR hydration works correctly', async ({ page }) => {
    await expect(page.locator('test-nested-repeat .value')).toHaveCount(4);

    await page.evaluate(() => {
      (document.querySelector('test-nested-repeat') as any).growFirstGroup();
    });

    await expect(page.locator('test-nested-repeat .value')).toHaveCount(5);
    await expect(page.locator('test-nested-repeat .value')).toHaveText([
      'Black', 'Blue', 'Red', 'S', 'M',
    ]);
  });

  test('innermost keyed repeat hydrates and reorders through nested directives', async ({ page }) => {
    await page.waitForFunction(() => {
      const element = document.querySelector('test-nested-repeat-keyed-chain');
      return element && (element as any).$ready === true;
    });

    const items = page.locator('test-nested-repeat-keyed-chain .keyed-chain-item');
    await expect(items).toHaveCount(4);
    await expect(items).toHaveText(['G1 A', 'G1 B', 'G2 A', 'G2 C']);

    await page.evaluate(() => {
      const parent = document.querySelector(
        'test-nested-repeat-keyed-chain',
      ) as HTMLElement & { reverseItems(): void };
      const elements = parent.shadowRoot?.querySelectorAll('.keyed-chain-item');
      const nodes = new Map<string, Element>();
      elements?.forEach((element) => {
        nodes.set(
          `${element.getAttribute('data-group')}:${element.getAttribute('data-id')}`,
          element,
        );
      });
      (window as unknown as { __keyedChainNodes?: Map<string, Element> })
        .__keyedChainNodes = nodes;
      parent.reverseItems();
    });

    await expect(items).toHaveText([
      'G1 B updated',
      'G1 A updated',
      'G2 C updated',
      'G2 A updated',
    ]);
    const preserved = await page.evaluate(() => {
      const parent = document.querySelector('test-nested-repeat-keyed-chain');
      const elements = parent?.shadowRoot?.querySelectorAll('.keyed-chain-item');
      const nodes = (window as unknown as {
        __keyedChainNodes?: Map<string, Element>;
      }).__keyedChainNodes;
      return Array.from(elements ?? []).every((element) => (
        nodes?.get(
          `${element.getAttribute('data-group')}:${element.getAttribute('data-id')}`,
        ) === element
      ));
    });

    expect(preserved).toBe(true);
  });
});

test.describe('sibling repeat after root-level nested repeat (#405)', () => {
  test('hydrates the second repeat against its own marker', async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-repeat-siblings');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });

    const host = page.locator('test-repeat-siblings');
    const others = host.locator('.other');

    await expect(others).toHaveCount(2);
    await expect(others).toHaveText(['One', 'Two']);

    await others.first().click();
    await expect(host.locator('.selected')).toHaveText('One');

    await page.evaluate(() => {
      (document.querySelector('test-repeat-siblings') as HTMLElement & {
        replaceOthers(): void;
      }).replaceOthers();
    });

    await expect(others).toHaveCount(2);
    await expect(others).toHaveText(['Three', 'Four']);
  });
});

test.describe('repeat that revisits an earlier parent (#431)', () => {
  test('hydrates the trailing repeat against its own marker', async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-repeat-interleaved');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });

    const host = page.locator('test-repeat-interleaved');

    await expect(host.locator('.head-item')).toHaveText(['H1', 'H2']);
    await expect(host.locator('.panel-head .inner-item')).toHaveText(['I1', 'I2']);
    await expect(host.locator('.tail-item')).toHaveText(['T1', 'T2']);

    await page.evaluate(() => {
      (document.querySelector('test-repeat-interleaved') as HTMLElement & {
        replaceTail(): void;
      }).replaceTail();
    });

    await expect(host.locator('.tail-item')).toHaveText(['T3', 'T4', 'T5']);
    await expect(host.locator('.head-item')).toHaveText(['H1', 'H2']);
    await expect(host.locator('.panel-head .inner-item')).toHaveText(['I1', 'I2']);
  });
});

test.describe('repeat after a root-level conditional-nested repeat', () => {
  test('hydrates the trailing repeat against its own marker', async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-repeat-after-conditional');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });

    const host = page.locator('test-repeat-after-conditional');

    await expect(host.locator('.nested-row')).toHaveText(['X1', 'X2']);
    await expect(host.locator('.nested-label')).toHaveText('label');
    await expect(host.locator('.tail-row')).toHaveText(['Y1', 'Y2']);

    await page.evaluate(() => {
      (document.querySelector('test-repeat-after-conditional') as HTMLElement & {
        replaceTailRows(): void;
      }).replaceTailRows();
    });

    // The trailing repeat owns its own <!--wr--> range; the repeat nested
    // inside the conditional branch must be untouched.
    await expect(host.locator('.tail-row')).toHaveText(['Y3', 'Y4', 'Y5']);
    await expect(host.locator('.nested-row')).toHaveText(['X1', 'X2']);
    await expect(host.locator('.nested-label')).toHaveText('label');
  });
});

test.describe('outer <for> rows ending in root structural blocks (SSR & CSR)', () => {
  test('SSR-hydrated empty and non-empty nested <for> with root <if> grows, shrinks, re-grows, appends, and reorders with zero spurious moves', async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-nested-root-trailing');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });

    const result = await page.evaluate(async () => {
      const flush = () => new Promise<void>((r) => queueMicrotask(() => queueMicrotask(r)));
      const el = document.querySelector('test-nested-root-trailing') as HTMLElement & {
        trailingRows: Array<{ id: string; title: string; blocks: Array<{ id: string; text: string; cite: string }> }>;
      };
      const root = el.shadowRoot!;
      const read = () => Array.from(root.children).map((c) => `${c.className}:${c.textContent}`);
      const initial = read();

      let existingMoves = 0;
      let row1Moves = 0;
      const movable = root as ShadowRoot & { moveBefore?: (node: Node, ref: Node | null) => void };
      const origInsert = root.insertBefore.bind(root);
      const origMove = movable.moveBefore?.bind(root);
      root.insertBefore = function <T extends Node>(node: T, ref: Node | null): T {
        if (node.parentNode === root) existingMoves += 1;
        return origInsert(node, ref);
      };
      if (origMove) {
        movable.moveBefore = function (node: Node, ref: Node | null): void {
          if (node.parentNode === root) existingMoves += 1;
          return origMove(node, ref);
        };
      }
      const obs = new MutationObserver((records) => {
        for (const rec of records) {
          for (const rem of rec.removedNodes) {
            if (rem.nodeType === 1 && (rem as Element).getAttribute('data-row') === 'r1') row1Moves += 1;
          }
        }
      });
      obs.observe(root, { childList: true });

      const seqs: string[][] = [];
      // Grow initially-empty row 0 across 4 updates (toggling inner <if> cite on odd/even blocks)
      const blocks0: Array<{ id: string; text: string; cite: string }> = [];
      for (let i = 0; i < 4; i++) {
        blocks0.push({ id: `b0-${i}`, text: `B0-${i}`, cite: i % 2 === 0 ? `[${i}]` : '' });
        el.trailingRows = [
          { id: 'r0', title: 'Row 0', blocks: [...blocks0] },
          { id: 'r1', title: 'Row 1', blocks: [{ id: 'b1-0', text: 'B1-0', cite: '[1]' }] },
          { id: 'r2', title: 'Row 2', blocks: [{ id: 'b2-0', text: 'B2-0', cite: '' }] },
        ];
        await flush();
        seqs.push(read());
      }
      // Shrink row 0 back to 0, then re-grow and append row 3 after row 2 grows too
      el.trailingRows = [
        { id: 'r0', title: 'Row 0', blocks: [] },
        { id: 'r1', title: 'Row 1', blocks: [{ id: 'b1-0', text: 'B1-0', cite: '[1]' }] },
        { id: 'r2', title: 'Row 2', blocks: [{ id: 'b2-0', text: 'B2-0', cite: '' }] },
      ];
      await flush();
      seqs.push(read());

      el.trailingRows = [
        { id: 'r0', title: 'Row 0', blocks: [{ id: 'b0-9', text: 'B0-9', cite: '[9]' }] },
        { id: 'r1', title: 'Row 1', blocks: [{ id: 'b1-0', text: 'B1-0', cite: '[1]' }] },
        { id: 'r2', title: 'Row 2', blocks: [{ id: 'b2-0', text: 'B2-0', cite: '' }, { id: 'b2-1', text: 'B2-1', cite: '[2]' }] },
        { id: 'r3', title: 'Row 3', blocks: [{ id: 'b3-0', text: 'B3-0', cite: '' }] },
      ];
      await flush();
      seqs.push(read());

      const movesDuringStable = existingMoves;
      const row1MovedDuringStable = row1Moves;
      obs.disconnect();
      root.insertBefore = origInsert;
      if (origMove) movable.moveBefore = origMove;

      // Keyed outer reorder after SSR hydration + nested growth: move r2 to front
      const r2HeadBefore = root.querySelector('[data-row="r2"]') as HTMLElement;
      const b21Before = root.querySelector('[data-blk="b2-1"]');
      el.trailingRows = [
        el.trailingRows[2],
        el.trailingRows[0],
        el.trailingRows[1],
        el.trailingRows[3],
      ];
      await flush();
      const afterReorder = read();
      const preserved = root.querySelector('[data-row="r2"]') === r2HeadBefore
        && root.querySelector('[data-blk="b2-1"]') === b21Before;

      // LIS minimum-move + atomic moveBefore() focus preservation:
      // focus r2's head, then rotate [r2, r0, r1, r3] -> [r0, r1, r3, r2].
      // Only r2's elements move (via moveBefore when supported), and r2 stays focused!
      r2HeadBefore.focus();
      const focusedBefore = root.activeElement === r2HeadBefore;
      const movedEls: string[] = [];
      let usedMoveBefore = false;
      const orig2Insert = root.insertBefore.bind(root);
      const orig2Move = movable.moveBefore?.bind(root);
      root.insertBefore = function <T extends Node>(node: T, ref: Node | null): T {
        if (node.parentNode === root && node.nodeType === 1) {
          const elNode = node as unknown as Element;
          movedEls.push(`${elNode.className}:${elNode.textContent}`);
        }
        return orig2Insert(node, ref);
      };
      if (orig2Move) {
        movable.moveBefore = function (node: Node, ref: Node | null): void {
          usedMoveBefore = true;
          if (node.parentNode === root && node.nodeType === 1) {
            const elNode = node as unknown as Element;
            movedEls.push(`${elNode.className}:${elNode.textContent}`);
          }
          return orig2Move(node, ref);
        };
      }
      el.trailingRows = [
        el.trailingRows[1],
        el.trailingRows[2],
        el.trailingRows[3],
        el.trailingRows[0],
      ];
      await flush();
      const afterRotate = read();
      const rotateMoved = movedEls.splice(0);
      const focusPreservedAfterRotate = root.activeElement === r2HeadBefore;

      // Swap-first-and-last [r0, r1, r3, r2] -> [r2, r1, r3, r0] moves ONLY r2 and r0; r1 and r3 stay stationary.
      el.trailingRows = [
        el.trailingRows[3],
        el.trailingRows[1],
        el.trailingRows[2],
        el.trailingRows[0],
      ];
      await flush();
      const afterSwapEnds = read();
      const swapEndsMoved = movedEls.splice(0);
      const focusPreservedAfterSwap = root.activeElement === r2HeadBefore;
      root.insertBefore = orig2Insert;
      if (orig2Move) movable.moveBefore = orig2Move;

      // Simulate Safari/iOS (no moveBefore): focus restoration on insertBefore() fallback!
      Object.defineProperty(root, 'moveBefore', { value: undefined, configurable: true });
      r2HeadBefore.focus();
      el.trailingRows = [
        el.trailingRows[1],
        el.trailingRows[2],
        el.trailingRows[3],
        el.trailingRows[0],
      ];
      await flush();
      const focusPreservedFallback = root.activeElement === r2HeadBefore;
      delete (root as unknown as Record<string, unknown>).moveBefore;

      return {
        initial, seqs, movesDuringStable, row1MovedDuringStable,
        afterReorder, preserved, afterRotate, rotateMoved, afterSwapEnds, swapEndsMoved,
        focusedBefore, usedMoveBefore, focusPreservedAfterRotate, focusPreservedAfterSwap,
        focusPreservedFallback,
      };
    });

    expect(result.initial).toEqual([
      'row-head:Row 0',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 2', 'blk:B2-0',
    ]);
    expect(result.movesDuringStable).toBe(0);
    expect(result.row1MovedDuringStable).toBe(0);
    expect(result.seqs[0]).toEqual([
      'row-head:Row 0', 'blk:B0-0', 'cite:[0]',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 2', 'blk:B2-0',
    ]);
    expect(result.seqs[3]).toEqual([
      'row-head:Row 0', 'blk:B0-0', 'cite:[0]', 'blk:B0-1', 'blk:B0-2', 'cite:[2]', 'blk:B0-3',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 2', 'blk:B2-0',
    ]);
    expect(result.seqs[4]).toEqual([
      'row-head:Row 0',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 2', 'blk:B2-0',
    ]);
    expect(result.seqs[5]).toEqual([
      'row-head:Row 0', 'blk:B0-9', 'cite:[9]',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 2', 'blk:B2-0', 'blk:B2-1', 'cite:[2]',
      'row-head:Row 3', 'blk:B3-0',
    ]);
    expect(result.afterReorder).toEqual([
      'row-head:Row 2', 'blk:B2-0', 'blk:B2-1', 'cite:[2]',
      'row-head:Row 0', 'blk:B0-9', 'cite:[9]',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 3', 'blk:B3-0',
    ]);
    expect(result.preserved).toBe(true);
    expect(result.afterRotate).toEqual([
      'row-head:Row 0', 'blk:B0-9', 'cite:[9]',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 3', 'blk:B3-0',
      'row-head:Row 2', 'blk:B2-0', 'blk:B2-1', 'cite:[2]',
    ]);
    expect(result.rotateMoved).toEqual([
      'row-head:Row 2', 'blk:B2-0', 'blk:B2-1', 'cite:[2]',
    ]);
    expect(result.afterSwapEnds).toEqual([
      'row-head:Row 2', 'blk:B2-0', 'blk:B2-1', 'cite:[2]',
      'row-head:Row 1', 'blk:B1-0', 'cite:[1]',
      'row-head:Row 3', 'blk:B3-0',
      'row-head:Row 0', 'blk:B0-9', 'cite:[9]',
    ]);
    expect(result.swapEndsMoved).toEqual([
      'row-head:Row 0', 'blk:B0-9', 'cite:[9]',
      'row-head:Row 2', 'blk:B2-0', 'blk:B2-1', 'cite:[2]',
    ]);
    expect(result.focusedBefore).toBe(true);
    if (result.usedMoveBefore) {
      expect(result.focusPreservedAfterRotate).toBe(true);
      expect(result.focusPreservedAfterSwap).toBe(true);
    }
    expect(result.focusPreservedFallback).toBe(true);
  });

  test('handles <if><for>, trailing <if>, raw {{{...}}}, sibling root <for>s, and root recursive <for> in both SSR and CSR', async ({ page }) => {
    await page.goto('/nested-repeat/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-nested-root-shapes');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });

    const summary = await page.evaluate(async () => {
      const flush = () => new Promise<void>((r) => queueMicrotask(() => queueMicrotask(r)));

      async function exercise(el: HTMLElement & Record<string, unknown>, isCSR: boolean) {
        if (isCSR) {
          el.ifForRows = [
            { id: 'r0', show: true, xs: [] },
            { id: 'r1', show: true, xs: [{ id: 'x1', v: 'X1' }] },
          ];
          el.ifEndRows = [
            { id: 'e0', flag: true, tag: 'T0' },
            { id: 'e1', flag: false, tag: 'T1' },
          ];
          el.rawEndRows = [
            { id: 'w0', html: '<em class="raw-piece">W0-A</em>' },
            { id: 'w1', html: '<em class="raw-piece">W1-A</em>' },
          ];
          el.siblingForRows = [
            { id: 's0', as: [{ id: 'a0', v: 'A0' }], bs: [] },
            { id: 's1', as: [], bs: [{ id: 'b0', v: 'B0' }] },
          ];
          el.flatTree = [
            { id: 'n0', label: 'N0', children: [{ id: 'n0-0', label: 'N0-0', children: [] }] },
            { id: 'n1', label: 'N1', children: [] },
          ];
          await flush();
        }

        const root = el.shadowRoot!;
        const readBox = (sel: string) => Array.from(root.querySelector(sel)!.children).map((c) => c.textContent);
        const trackMoves = (sel: string) => {
          const box = root.querySelector(sel)! as Element & { moveBefore?: (node: Node, ref: Node | null) => void };
          let moves = 0;
          const origInsert = box.insertBefore.bind(box);
          const origMove = box.moveBefore?.bind(box);
          box.insertBefore = function <T extends Node>(node: T, ref: Node | null): T {
            if (node.parentNode === box) moves += 1;
            return origInsert(node, ref);
          };
          if (origMove) {
            box.moveBefore = function (node: Node, ref: Node | null): void {
              if (node.parentNode === box) moves += 1;
              return origMove(node, ref);
            };
          }
          return {
            read: () => moves,
            restore: () => {
              box.insertBefore = origInsert;
              if (origMove) box.moveBefore = origMove;
            },
          };
        };

        // 1. <for> ending in <if><for>: grow inner, toggle <if> off/on, append tail, swap outer
        const pIfFor = trackMoves('.if-for-box');
        el.ifForRows = [
          { id: 'r0', show: true, xs: [{ id: 'x0', v: 'X0' }, { id: 'x0b', v: 'X0B' }] },
          { id: 'r1', show: true, xs: [{ id: 'x1', v: 'X1' }] },
        ];
        await flush();
        const ifForGrown = readBox('.if-for-box');
        el.ifForRows = [
          { id: 'r0', show: false, xs: [{ id: 'x0', v: 'X0' }, { id: 'x0b', v: 'X0B' }] },
          { id: 'r1', show: true, xs: [{ id: 'x1', v: 'X1' }] },
          { id: 'r2', show: true, xs: [{ id: 'x2', v: 'X2' }] },
        ];
        await flush();
        const ifForHidden = readBox('.if-for-box');
        el.ifForRows = [
          { id: 'r0', show: true, xs: [{ id: 'x0', v: 'X0' }, { id: 'x0c', v: 'X0C' }] },
          { id: 'r1', show: true, xs: [{ id: 'x1', v: 'X1' }] },
          { id: 'r2', show: true, xs: [{ id: 'x2', v: 'X2' }] },
        ];
        await flush();
        const ifForMoves = pIfFor.read();
        pIfFor.restore();
        el.ifForRows = [
          (el.ifForRows as unknown[])[2],
          (el.ifForRows as unknown[])[0],
          (el.ifForRows as unknown[])[1],
        ];
        await flush();
        const ifForSwapped = readBox('.if-for-box');

        // 2. <for> ending in <if>: toggle, append, swap
        const pIfEnd = trackMoves('.if-end-box');
        el.ifEndRows = [
          { id: 'e0', flag: false, tag: 'T0' },
          { id: 'e1', flag: true, tag: 'T1' },
          { id: 'e2', flag: true, tag: 'T2' },
        ];
        await flush();
        const ifEndMoves = pIfEnd.read();
        pIfEnd.restore();
        const ifEndGrown = readBox('.if-end-box');
        el.ifEndRows = [
          (el.ifEndRows as unknown[])[1],
          (el.ifEndRows as unknown[])[2],
          (el.ifEndRows as unknown[])[0],
        ];
        await flush();
        const ifEndSwapped = readBox('.if-end-box');

        // 3. <for> ending in raw {{{...}}}: multi-node -> empty -> multi-node, append, swap
        const pRaw = trackMoves('.raw-end-box');
        el.rawEndRows = [
          { id: 'w0', html: '<em>W0-1</em><em>W0-2</em>' },
          { id: 'w1', html: '<em>W1-A</em>' },
        ];
        await flush();
        el.rawEndRows = [
          { id: 'w0', html: '' },
          { id: 'w1', html: '<em>W1-A</em>' },
        ];
        await flush();
        el.rawEndRows = [
          { id: 'w0', html: '<em>W0-X</em><em>W0-Y</em>' },
          { id: 'w1', html: '<em>W1-A</em>' },
          { id: 'w2', html: '<em>W2-A</em>' },
        ];
        await flush();
        const rawMoves = pRaw.read();
        pRaw.restore();
        const rawGrown = readBox('.raw-end-box');
        el.rawEndRows = [
          (el.rawEndRows as unknown[])[1],
          (el.rawEndRows as unknown[])[0],
          (el.rawEndRows as unknown[])[2],
        ];
        await flush();
        const rawSwapped = readBox('.raw-end-box');

        // 4. Multiple sibling root <for>s in one row
        const pSib = trackMoves('.sibling-for-box');
        el.siblingForRows = [
          { id: 's0', as: [{ id: 'a0', v: 'A0' }, { id: 'a1', v: 'A1' }], bs: [] },
          { id: 's1', as: [], bs: [{ id: 'b0', v: 'B0' }] },
        ];
        await flush();
        el.siblingForRows = [
          { id: 's0', as: [{ id: 'a0', v: 'A0' }, { id: 'a1', v: 'A1' }], bs: [{ id: 'b9', v: 'B9' }] },
          { id: 's1', as: [{ id: 'a2', v: 'A2' }], bs: [] },
          { id: 's2', as: [{ id: 'a3', v: 'A3' }], bs: [{ id: 'b3', v: 'B3' }] },
        ];
        await flush();
        const sibMoves = pSib.read();
        pSib.restore();
        const sibGrown = readBox('.sibling-for-box');
        el.siblingForRows = [
          (el.siblingForRows as unknown[])[1],
          (el.siblingForRows as unknown[])[0],
          (el.siblingForRows as unknown[])[2],
        ];
        await flush();
        const sibSwapped = readBox('.sibling-for-box');

        // 5. Root-ending recursive <for id="flat-node" />
        const pRec = trackMoves('.recursive-root-box');
        el.flatTree = [
          {
            id: 'n0',
            label: 'N0',
            children: [
              { id: 'n0-0', label: 'N0-0', children: [{ id: 'n0-0-0', label: 'N0-0-0', children: [] }] },
              { id: 'n0-1', label: 'N0-1', children: [] },
            ],
          },
          { id: 'n1', label: 'N1', children: [] },
          { id: 'n2', label: 'N2', children: [{ id: 'n2-0', label: 'N2-0', children: [] }] },
        ];
        await flush();
        const recMoves = pRec.read();
        pRec.restore();
        const recGrown = readBox('.recursive-root-box');
        el.flatTree = [
          (el.flatTree as unknown[])[1],
          (el.flatTree as unknown[])[0],
          (el.flatTree as unknown[])[2],
        ];
        await flush();
        const recSwapped = readBox('.recursive-root-box');

        return {
          ifForGrown, ifForHidden, ifForMoves, ifForSwapped,
          ifEndMoves, ifEndGrown, ifEndSwapped,
          rawMoves, rawGrown, rawSwapped,
          sibMoves, sibGrown, sibSwapped,
          recMoves, recGrown, recSwapped,
        };
      }

      const ssrHost = document.querySelector('test-nested-root-shapes') as HTMLElement & Record<string, unknown>;
      const ssr = await exercise(ssrHost, false);

      const csrHost = document.createElement('test-nested-root-shapes') as HTMLElement & Record<string, unknown>;
      document.body.appendChild(csrHost);
      await flush();
      const csr = await exercise(csrHost, true);

      return { ssr, csr };
    });

    for (const mode of ['ssr', 'csr'] as const) {
      const r = summary[mode];
      expect(r.ifForMoves, `${mode}: if+for moves`).toBe(0);
      expect(r.ifForGrown, `${mode}: if+for grown`).toEqual(['r0', 'X0', 'X0B', 'r1', 'X1']);
      expect(r.ifForHidden, `${mode}: if+for hidden`).toEqual(['r0', 'r1', 'X1', 'r2', 'X2']);
      expect(r.ifForSwapped, `${mode}: if+for swapped`).toEqual(['r2', 'X2', 'r0', 'X0', 'X0C', 'r1', 'X1']);

      expect(r.ifEndMoves, `${mode}: trailing if moves`).toBe(0);
      expect(r.ifEndGrown, `${mode}: trailing if grown`).toEqual(['e0', 'e1', 'T1', 'e2', 'T2']);
      expect(r.ifEndSwapped, `${mode}: trailing if swapped`).toEqual(['e1', 'T1', 'e2', 'T2', 'e0']);

      expect(r.rawMoves, `${mode}: raw moves`).toBe(0);
      expect(r.rawGrown, `${mode}: raw grown`).toEqual(['w0', 'W0-X', 'W0-Y', 'w1', 'W1-A', 'w2', 'W2-A']);
      expect(r.rawSwapped, `${mode}: raw swapped`).toEqual(['w1', 'W1-A', 'w0', 'W0-X', 'W0-Y', 'w2', 'W2-A']);

      expect(r.sibMoves, `${mode}: sibling for moves`).toBe(0);
      expect(r.sibGrown, `${mode}: sibling for grown`).toEqual(['s0', 'A0', 'A1', 'B9', 's1', 'A2', 's2', 'A3', 'B3']);
      expect(r.sibSwapped, `${mode}: sibling for swapped`).toEqual(['s1', 'A2', 's0', 'A0', 'A1', 'B9', 's2', 'A3', 'B3']);

      expect(r.recMoves, `${mode}: recursive root for moves`).toBe(0);
      expect(r.recGrown, `${mode}: recursive root grown`).toEqual(['N0', 'N0-0', 'N0-0-0', 'N0-1', 'N1', 'N2', 'N2-0']);
      expect(r.recSwapped, `${mode}: recursive root swapped`).toEqual(['N1', 'N0', 'N0-0', 'N0-0-0', 'N0-1', 'N2', 'N2-0']);
    }
  });
});
