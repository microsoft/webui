// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('for Object.is row skipping, direct key, DocumentFragment batching, and stream-text', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/for-immutable-stream/fixture.html');
    await page.waitForFunction(() => {
      const host = document.querySelector('test-for-immutable-stream') as { $ready?: boolean } | null;
      return host?.$ready === true;
    });
  });

  test('hydrates <for key> and skips unchanged plain non-frozen rows by default while propagating outer state and reconciling native live controls', async ({ page }) => {
    await expect(page.locator('test-for-immutable-stream .turn')).toHaveCount(2);
    await expect(page.locator('test-for-immutable-stream .turn[data-active]')).toHaveAttribute('data-id', 't1');

    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-for-immutable-stream') as HTMLElement & {
        turns: Array<{ id: string; author: { name: string }; content: string }>;
        activeId: string;
        liveRows: Array<{ text: string }>;
      };
      const existingFirst = host.shadowRoot!.querySelector('.turn[data-id="t1"]');
      const win = window as unknown as { __cardSetCounts: Record<string, number> };
      win.__cardSetCounts = {};
      const flushedIds: string[] = [];
      const hostAny = host as unknown as {
        $r: {
          rp: Array<{
            rs: Array<{ up: (...args: unknown[]) => void }>;
            b: {
              m: (...args: unknown[]) => { up: (...args: unknown[]) => void };
              p: (h: unknown, v: unknown, s: { v?: { id?: string } } | undefined, dr: unknown, rk: unknown, full?: unknown) => void;
            };
          }>;
        };
      };
      const turnRep = hostAny.$r.rp[0];
      const turnSpec = turnRep.b;
      const origPatch = turnSpec.p;
      const wrappedPatch = (h: unknown, v: unknown, s: { v?: { id?: string } } | undefined, dr: unknown, rk: unknown, full?: unknown) => {
        if (s?.v?.id) flushedIds.push(s.v.id);
        origPatch(h, v, s, dr, rk, full);
      };
      turnSpec.p = wrappedPatch;
      for (const row of turnRep.rs) row.up = wrappedPatch as (...args: unknown[]) => void;
      const origMount = turnSpec.m;
      turnSpec.m = (...args: unknown[]) => {
        const s = args[1] as { v?: { id?: string } } | undefined;
        const before = flushedIds.length;
        const view = origMount.apply(turnSpec, args);
        if (flushedIds.length === before && s?.v?.id) flushedIds.push(s.v.id);
        view.up = wrappedPatch as (...args: unknown[]) => void;
        return view;
      };

      // Append a new plain non-frozen turn while reusing existing non-frozen turn objects.
      host.turns = [
        ...host.turns,
        { id: 't3', author: { name: 'Carol' }, content: 'Streamed' },
      ];
      await Promise.resolve();

      const afterAppendFlushed = [...flushedIds];
      const afterAppendCounts = { ...win.__cardSetCounts };
      const keptFirst = host.shadowRoot!.querySelector('.turn[data-id="t1"]') === existingFirst;

      // Replace only t2 with a new snapshot; t1 and t3 must stay skipped.
      win.__cardSetCounts = {};
      flushedIds.length = 0;
      host.turns = [
        host.turns[0],
        { id: 't2', author: { name: 'Robert' }, content: 'Updated' },
        host.turns[2],
      ];
      await Promise.resolve();
      const afterReplaceFlushed = [...flushedIds];
      const afterReplaceCounts = { ...win.__cardSetCounts };

      // Outer reactive root still propagates into <for> rows.
      host.activeId = 't3';
      await Promise.resolve();
      const activeId = host.shadowRoot!.querySelector('.turn[data-active]')?.getAttribute('data-id');

      // Rows binding a native live form-control property (`:value`) always reconcile against user edits even when the row reference is unchanged.
      const input = host.shadowRoot!.querySelector('.live-input') as HTMLInputElement;
      input.value = 'UserDraft';
      host.liveRows = [...host.liveRows];
      await Promise.resolve();
      const reconciledInputValue = input.value;

      return {
        afterAppendFlushed,
        afterAppendCounts,
        keptFirst,
        afterReplaceFlushed,
        afterReplaceCounts,
        activeId,
        reconciledInputValue,
      };
    });

    expect(result.keptFirst).toBe(true);
    expect(result.afterAppendFlushed).toEqual(['t3']);
    expect(result.afterAppendCounts.t1 ?? 0).toBe(0);
    expect(result.afterAppendCounts.t2 ?? 0).toBe(0);
    expect(result.afterAppendCounts.t3).toBe(1);
    expect(result.afterReplaceFlushed).toEqual(['t2']);
    expect(result.afterReplaceCounts.t1 ?? 0).toBe(0);
    expect(result.afterReplaceCounts.t2).toBe(1);
    expect(result.afterReplaceCounts.t3 ?? 0).toBe(0);
    expect(result.activeId).toBe('t3');
    expect(result.reconciledInputValue).toBe('Initial');
    await expect(page.locator('test-for-immutable-stream .turn[data-id="t2"] .author')).toHaveText('Robert');
  });

  test('keyed fs:3 rows short-circuit key extraction on Object.is-identical items while reconciling outer activeId state and handling swaps, deletes, prepends, appends, and duplicates', async ({ page }) => {
    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-for-immutable-stream') as HTMLElement & {
        turns: Array<{ id: string; author: { name: string }; content: string }>;
        activeId: string;
      };
      const reads: Record<string, number> = {};
      const mkTurn = (id: string, name: string, content: string) => ({
        author: { name },
        content,
        get id() {
          reads[id] = (reads[id] ?? 0) + 1;
          return id;
        },
      });
      const resetReads = () => {
        for (const k of Object.keys(reads)) delete reads[k];
      };
      const idsInDom = () => Array.from(host.shadowRoot!.querySelectorAll('.turn')).map((el) => el.getAttribute('data-id'));
      const activeInDom = () => host.shadowRoot!.querySelector('.turn[data-active]')?.getAttribute('data-id') ?? null;

      // Seed 5 keyed fs:3 rows.
      const base = [
        mkTurn('r1', 'A', '1'),
        mkTurn('r2', 'B', '2'),
        mkTurn('r3', 'C', '3'),
        mkTurn('r4', 'D', '4'),
        mkTurn('r5', 'E', '5'),
      ];
      host.turns = base;
      host.activeId = 'r2';
      await Promise.resolve();
      const beforeNodes = Array.from(host.shadowRoot!.querySelectorAll('.turn'));

      // 1. Replace only r3: r1, r2, r4, r5 must have 0 key getter reads; DOM nodes keep identity.
      resetReads();
      const r3Next = mkTurn('r3', 'C-updated', '3!');
      host.turns = [base[0], base[1], r3Next, base[3], base[4]];
      await Promise.resolve();
      const afterSingleReplaceReads = { ...reads };
      const afterNodes = Array.from(host.shadowRoot!.querySelectorAll('.turn'));
      const sameDomNodes = beforeNodes.every((n, i) => n === afterNodes[i]);

      // 2. Outer-scope activeId change batched with shallow-copied turns (all refs unchanged):
      //    [data-active] MUST move from r2 -> r4, and each row reads `turn.id` only once (for `?data-active`),
      //    not a second time for key extraction!
      resetReads();
      host.activeId = 'r4';
      host.turns = [...host.turns];
      await Promise.resolve();
      const afterOuterReads = { ...reads };
      const activeAfterBatched = activeInDom();

      // 3. Swap r2 and r5: untouched r1, r3Next, r4 have 0 key reads and DOM identity moves with r2/r5.
      resetReads();
      const cur = host.turns;
      host.turns = [cur[0], cur[4], cur[2], cur[3], cur[1]];
      await Promise.resolve();
      const afterSwapUntouchedReads = (reads.r1 ?? 0) + (reads.r3 ?? 0) + (reads.r4 ?? 0);
      const swapDomIds = idsInDom();
      const swapMovedR5Node = host.shadowRoot!.querySelectorAll('.turn')[1] === beforeNodes[4];

      // 4. Delete middle row r3Next: surviving prefix/suffix keep 0 key reads except boundary.
      resetReads();
      const cur2 = host.turns;
      host.turns = [cur2[0], cur2[1], cur2[3], cur2[4]];
      await Promise.resolve();
      const deleteDomIds = idsInDom();
      const afterDeleteTailReads = (reads.r1 ?? 0) + (reads.r5 ?? 0) + (reads.r2 ?? 0);

      // 5. Append + Prepend: untouched existing rows have 0 key reads.
      resetReads();
      const r6 = mkTurn('r6', 'F', '6');
      host.turns = [...host.turns, r6];
      await Promise.resolve();
      const appendExistingReads = (reads.r1 ?? 0) + (reads.r5 ?? 0) + (reads.r4 ?? 0) + (reads.r2 ?? 0);

      resetReads();
      const r0 = mkTurn('r0', 'Z', '0');
      host.turns = [r0, ...host.turns];
      await Promise.resolve();
      const prependExistingReads = (reads.r1 ?? 0) + (reads.r5 ?? 0) + (reads.r4 ?? 0) + (reads.r2 ?? 0) + (reads.r6 ?? 0);
      const finalDomIds = idsInDom();

      // 6. Duplicate key colliding with an untouched prefix item falls back cleanly to positional reconciliation.
      const origWarn = console.warn;
      let dupWarned = 0;
      console.warn = () => { dupWarned++; };
      try {
        host.turns = [...host.turns, mkTurn('r0', 'Dup', 'dup')];
        await Promise.resolve();
      } finally {
        console.warn = origWarn;
      }
      const dupDomIds = idsInDom();

      return {
        afterSingleReplaceReads,
        sameDomNodes,
        afterOuterReads,
        activeAfterBatched,
        afterSwapUntouchedReads,
        swapDomIds,
        swapMovedR5Node,
        deleteDomIds,
        afterDeleteTailReads,
        appendExistingReads,
        prependExistingReads,
        finalDomIds,
        dupWarned,
        dupDomIds,
      };
    });

    expect(result.sameDomNodes).toBe(true);
    expect(result.afterSingleReplaceReads.r1 ?? 0).toBe(0);
    expect(result.afterSingleReplaceReads.r2 ?? 0).toBe(0);
    expect(result.afterSingleReplaceReads.r4 ?? 0).toBe(0);
    expect(result.afterSingleReplaceReads.r5 ?? 0).toBe(0);
    expect(result.afterOuterReads).toEqual({ r1: 1, r2: 1, r3: 1, r4: 1, r5: 1 });
    expect(result.activeAfterBatched).toBe('r4');
    expect(result.afterSwapUntouchedReads).toBe(0);
    expect(result.swapDomIds).toEqual(['r1', 'r5', 'r3', 'r4', 'r2']);
    expect(result.swapMovedR5Node).toBe(true);
    expect(result.deleteDomIds).toEqual(['r1', 'r5', 'r4', 'r2']);
    expect(result.afterDeleteTailReads).toBe(0);
    expect(result.appendExistingReads).toBe(0);
    expect(result.prependExistingReads).toBe(0);
    expect(result.finalDomIds).toEqual(['r0', 'r1', 'r5', 'r4', 'r2', 'r6']);
    expect(result.dupWarned).toBe(1);
    expect(result.dupDomIds).toEqual(['r0', 'r1', 'r5', 'r4', 'r2', 'r6', 'r0']);
    await expect(page.locator('test-for-immutable-stream .turn[data-id="r3"]')).toHaveCount(0);
    await expect(page.locator('test-for-immutable-stream .turn[data-id="r4"]')).toHaveAttribute('data-active', '');
  });

  test('coalesces multi-node <for key> appends and keyed prepends into 1 live insertBefore with forward connectedCallback order', async ({ page }) => {
    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-for-immutable-stream') as HTMLElement & {
        pairs: Array<{ id: string; term: string; def: string }>;
      };
      const dl = host.shadowRoot!.querySelector('.pairs')!;
      let liveInserts = 0;
      const origInsert = dl.insertBefore;
      dl.insertBefore = function <T extends Node>(node: T, ref: Node | null): T {
        liveInserts++;
        return origInsert.call(this, node, ref) as T;
      };

      const win = window as unknown as { __connectOrder: string[] };

      // 1. Append 3 multi-node (<dt> + <dd>) rows -> 1 live insertBefore, forward order [10, 11, 12]
      win.__connectOrder = [];
      liveInserts = 0;
      host.pairs = [
        ...host.pairs,
        { id: '10', term: 'Term 10', def: 'Def 10' },
        { id: '11', term: 'Term 11', def: 'Def 11' },
        { id: '12', term: 'Term 12', def: 'Def 12' },
      ];
      await Promise.resolve();
      const appendInserts = liveInserts;
      const appendOrder = [...win.__connectOrder];

      // 2. Keyed prepend 3 multi-node rows -> 1 live insertBefore, forward order [1, 2, 3]
      win.__connectOrder = [];
      liveInserts = 0;
      host.pairs = [
        { id: '1', term: 'Term 1', def: 'Def 1' },
        { id: '2', term: 'Term 2', def: 'Def 2' },
        { id: '3', term: 'Term 3', def: 'Def 3' },
        ...host.pairs,
      ];
      await Promise.resolve();
      const prependInserts = liveInserts;
      const prependOrder = [...win.__connectOrder];
      const renderedIds = Array.from(dl.querySelectorAll('dt')).map((el) => el.getAttribute('data-id'));

      return { appendInserts, appendOrder, prependInserts, prependOrder, renderedIds };
    });

    expect(result.appendInserts).toBe(1);
    expect(result.appendOrder).toEqual(['10', '11', '12']);
    expect(result.prependInserts).toBe(1);
    expect(result.prependOrder).toEqual(['1', '2', '3']);
    expect(result.renderedIds).toEqual(['1', '2', '3', '5', '6', '10', '11', '12']);
  });

  test('stream-text adopts SSR Text node, coalesces tokens per rAF via appendData, preserves Selection, and resets cleanly', async ({ page }) => {
    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-for-immutable-stream')!;
      const p = host.shadowRoot!.querySelector('.stream-out')!;
      const win = window as unknown as {
        __ssrTextNode: Text;
        __streamCtrl: {
          node: Text | null;
          append(chunk: string): void;
          reset(text?: string): void;
          finalize(): string;
        };
      };
      const ctrl = win.__streamCtrl;
      const adoptedSameNode = ctrl.node === win.__ssrTextNode && p.childNodes.length === 1;

      const textNode = ctrl.node!;
      let appendCalls = 0;
      const origAppend = textNode.appendData;
      textNode.appendData = function (chunk: string): void {
        appendCalls++;
        origAppend.call(this, chunk);
      };

      // Select 'Prefix' inside the SSR Text node before streaming tokens.
      const sel = window.getSelection()!;
      sel.removeAllRanges();
      const range = document.createRange();
      range.setStart(textNode, 4);
      range.setEnd(textNode, 10);
      sel.addRange(range);
      const selectedBefore = sel.toString();

      ctrl.append('alpha ');
      ctrl.append('beta ');
      ctrl.append('gamma');

      // Wait for one animation frame so rAF coalesces all 3 appends into 1 appendData().
      await new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));

      const afterRafText = textNode.data;
      const afterRafAppendCalls = appendCalls;
      const selectedAfter = sel.toString();
      const offsetsPreserved = sel.anchorOffset === 4 && sel.focusOffset === 10;

      ctrl.append('!');
      const finalized = ctrl.finalize();
      ctrl.reset('Next block');
      const afterReset = textNode.data;

      // Queue an unflushed chunk right before disconnecting, plus an offline chunk
      // arriving while disconnected: flush-before-dispose + offline buffering preserve
      // committed, pending, and disconnected chunks across a structural remount.
      const parent = host.parentElement!;
      const hostWithApi = host as HTMLElement & { pushStreamChunk(delta: string): void };
      ctrl.append(' [pending]');
      host.remove();
      hostWithApi.pushStreamChunk(' [offline]');
      const detachedWhileOffline = win.__streamCtrl.node === null;
      await Promise.resolve();
      parent.appendChild(host);
      const liveP = host.shadowRoot!.querySelector('.stream-out')!;
      const reattachedCtrl = win.__streamCtrl;
      reattachedCtrl.append(' + reconnected');
      const afterReconnect = reattachedCtrl.finalize();
      const reattachedToLiveRef = reattachedCtrl.node?.parentNode === liveP && liveP.textContent === afterReconnect;

      return {
        adoptedSameNode,
        selectedBefore,
        afterRafText,
        afterRafAppendCalls,
        selectedAfter,
        offsetsPreserved,
        finalized,
        afterReset,
        detachedWhileOffline,
        afterReconnect,
        reattachedToLiveRef,
      };
    });

    expect(result.adoptedSameNode).toBe(true);
    expect(result.selectedBefore).toBe('Prefix');
    expect(result.afterRafText).toBe('SSR Prefix: alpha beta gamma');
    expect(result.afterRafAppendCalls).toBe(1);
    expect(result.selectedAfter).toBe('Prefix');
    expect(result.offsetsPreserved).toBe(true);
    expect(result.finalized).toBe('SSR Prefix: alpha beta gamma!');
    expect(result.afterReset).toBe('Next block');
    expect(result.detachedWhileOffline).toBe(true);
    expect(result.reattachedToLiveRef).toBe(true);
    expect(result.afterReconnect).toBe('Next block [pending] [offline] + reconnected');
  });
});
