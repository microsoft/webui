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
        $updateInstance(inst: { scope?: { value?: { id?: string } } }, rk?: boolean, root?: string): void;
      };
      const origUpdate = hostAny.$updateInstance.bind(host);
      hostAny.$updateInstance = (inst, rk, root) => {
        if (inst.scope?.value?.id) flushedIds.push(inst.scope.value.id);
        origUpdate(inst, rk, root);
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
