// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('for immutable, direct key, DocumentFragment batching, and stream-text', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/for-immutable-stream/fixture.html');
    await page.waitForFunction(() => {
      const host = document.querySelector('test-for-immutable-stream') as { $ready?: boolean } | null;
      return host?.$ready === true;
    });
  });

  test('hydrates <for key immutable> and skips unchanged plain non-frozen rows while propagating outer state and preserving mutable default', async ({ page }) => {
    await expect(page.locator('test-for-immutable-stream .turn')).toHaveCount(2);
    await expect(page.locator('test-for-immutable-stream .turn[data-active]')).toHaveAttribute('data-id', 't1');

    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-for-immutable-stream') as HTMLElement & {
        turns: Array<{ id: string; author: { name: string }; content: string }>;
        activeId: string;
        mutableRows: Array<{ meta: { label: string } }>;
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

      // Outer reactive root still propagates into <for immutable> rows.
      host.activeId = 't3';
      await Promise.resolve();
      const activeId = host.shadowRoot!.querySelector('.turn[data-active]')?.getAttribute('data-id');

      // Default mutable <for> (no immutable attribute) still picks up in-place nested mutation.
      host.mutableRows[0].meta.label = 'MutatedInPlace';
      host.mutableRows = [...host.mutableRows];
      await Promise.resolve();
      const mutableText = host.shadowRoot!.querySelector('.mut-item')?.textContent;

      return {
        afterAppendFlushed,
        afterAppendCounts,
        keptFirst,
        afterReplaceFlushed,
        afterReplaceCounts,
        activeId,
        mutableText,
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
    expect(result.mutableText).toBe('MutatedInPlace');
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

  test('applies <for immutable> skipping across virtual fixed lists and 2D grids including leased cells, outer state, full refresh, and error retry', async ({ page }) => {
    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-for-immutable-stream') as HTMLElement & {
        vTheme: string;
        vrows: Array<{ id: string; meta: { label: string } }>;
        vcells: Array<{ id: string; meta: { label: string } }>;
        flushNow(): void;
        forceFullRefresh(): void;
      };
      const root = host.shadowRoot!;
      const hostAny = host as unknown as {
        $updateInstance(inst: { scope?: { value?: { id?: string } } }, rk?: boolean, rootKey?: string): void;
      };
      const origUpdate = hostAny.$updateInstance.bind(host);
      const updatedIds: string[] = [];
      let failId: string | null = null;
      hostAny.$updateInstance = (inst, rk, rootKey) => {
        const id = inst.scope?.value?.id;
        if (id) updatedIds.push(id);
        if (id && id === failId) {
          failId = null;
          throw new Error('injected-virtual-failure');
        }
        origUpdate(inst, rk, rootKey);
      };

      const waitFrame = () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      await waitFrame();

      // 1. Virtual fixed list: unchanged snapshots skip, replaced snapshot updates.
      updatedIds.length = 0;
      host.vrows = [...host.vrows];
      await Promise.resolve();
      const fixedUnchanged = [...updatedIds];

      updatedIds.length = 0;
      host.vrows = [
        host.vrows[0],
        { id: 'vr1', meta: { label: 'VRow 1 Updated' } },
        ...host.vrows.slice(2),
      ];
      await Promise.resolve();
      const fixedReplaced = [...updatedIds];
      const vr1Text = root.querySelector('.vrow[data-id="vr1"]')?.textContent;

      // 2. Virtual fixed list error retry: failed update must NOT skip when retrying the same snapshot.
      const failingSnap = { id: 'vr0', meta: { label: 'VRow 0 Retried' } };
      failId = 'vr0';
      updatedIds.length = 0;
      let caught = false;
      try {
        host.vrows = [failingSnap, ...host.vrows.slice(1)];
        host.flushNow();
      } catch {
        caught = true;
      }
      // Retry with the exact same `failingSnap` object reference: must still run `$updateInstance`!
      updatedIds.length = 0;
      host.vrows = [failingSnap, ...host.vrows.slice(1)];
      host.flushNow();
      const fixedRetryIds = [...updatedIds];
      const vr0AfterRetry = root.querySelector('.vrow[data-id="vr0"]')?.textContent;

      // 3. Virtual 2D grid: focus vc0 (creates interaction lease), scroll down so vc0 is off-viewport leased.
      const gridVp = root.querySelector('.imm-grid-vp') as HTMLElement;
      (root.querySelector('.vcell[data-id="vc0"]') as HTMLElement).focus({ preventScroll: true });
      await waitFrame();
      gridVp.scrollTop = 280;
      await waitFrame();
      const gridScrollTop = gridVp.scrollTop;
      const vc1Unmounted = root.querySelector('.vcell[data-id="vc1"]') === null;

      // Unchanged grid snapshots skip both visible cells and leased vc0.
      updatedIds.length = 0;
      host.vcells = [...host.vcells];
      await Promise.resolve();
      const gridUnchanged = [...updatedIds];

      // Replace leased vc0 + one visible cell: only those two flush.
      const visibleCellId = root.querySelector('.vcell:not([data-id="vc0"])')!.getAttribute('data-id')!;
      const visIdx = Number(visibleCellId.slice(2));
      updatedIds.length = 0;
      const nextCells = [...host.vcells];
      nextCells[0] = { id: 'vc0', meta: { label: 'Leased Updated' } };
      nextCells[visIdx] = { id: visibleCellId, meta: { label: 'Visible Updated' } };
      host.vcells = nextCells;
      await Promise.resolve();
      const gridReplaced = [...updatedIds];
      const leasedText = root.querySelector('.vcell[data-id="vc0"]')?.textContent;
      const visibleText = root.querySelector(`.vcell[data-id="${visibleCellId}"]`)?.textContent;

      // Grid error retry on leased vc0: thrown update must NOT skip on retry with the same snapshot.
      const failingCellSnap = { id: 'vc0', meta: { label: 'Leased Retried' } };
      failId = 'vc0';
      let gridCaught = false;
      try {
        host.vcells = [failingCellSnap, ...host.vcells.slice(1)];
        host.flushNow();
      } catch {
        gridCaught = true;
      }
      updatedIds.length = 0;
      host.vcells = [failingCellSnap, ...host.vcells.slice(1)];
      host.flushNow();
      const gridRetryIds = [...updatedIds];
      const leasedAfterRetry = root.querySelector('.vcell[data-id="vc0"]')?.textContent;

      // Grid insertion-before-failure: creating a new cell before a later reused cell throws
      // must clean up the newly inserted instance so retrying creates zero duplicate cells.
      const nextCellId = `vc${visIdx + 1}`;
      const insCells = [...host.vcells];
      insCells[visIdx] = { id: 'vc-new', meta: { label: 'New Cell' } };
      insCells[visIdx + 1] = { id: nextCellId, meta: { label: 'After New Retried' } };
      failId = nextCellId;
      let insertFailCaught = false;
      try {
        host.vcells = insCells;
        host.flushNow();
      } catch {
        insertFailCaught = true;
      }
      const newCountAfterFail = root.querySelectorAll('.vcell[data-id="vc-new"]').length;
      updatedIds.length = 0;
      host.vcells = [...insCells];
      host.flushNow();
      const newCountAfterRetry = root.querySelectorAll('.vcell[data-id="vc-new"]').length;
      const nextCellAfterRetry = root.querySelector(`.vcell[data-id="${nextCellId}"]`)?.textContent;

      // 4. Scheduled render replay while projected state is partial must preserve SSR text for
      // omitted fields in both virtual fixed rows and 2D grid cells (including leased vc0), and
      // promoting to authoritative state while reusing identical objects must reconcile them.
      const hostInternal = host as unknown as {
        $pr?: Set<string>;
        setState(s: Record<string, unknown>): void;
      };
      const partialRow = { id: 'vr0' } as unknown as { id: string; meta: { label: string } };
      const partialLeased = { id: 'vc0' } as unknown as { id: string; meta: { label: string } };
      const partialVis = { id: nextCellId } as unknown as { id: string; meta: { label: string } };
      const pRows = [partialRow, ...host.vrows.slice(1)];
      const pCells = [...host.vcells];
      pCells[0] = partialLeased;
      pCells[visIdx + 1] = partialVis;
      host.vrows = pRows;
      host.vcells = pCells;
      hostInternal.$pr = new Set(['vrows', 'vcells']);
      // Trigger a scheduled render flush + outer-state full replay while `$pr` is active.
      host.vTheme = 'dim';
      await Promise.resolve();
      // While partial, omitted `meta.label` preserved existing DOM text across scheduled replay.
      const partialRowTextBefore = root.querySelector('.vrow[data-id="vr0"]')?.textContent;
      const partialLeasedTextBefore = root.querySelector('.vcell[data-id="vc0"]')?.textContent;
      const partialVisTextBefore = root.querySelector(`.vcell[data-id="${nextCellId}"]`)?.textContent;
      // Promote to authoritative state (clearing projected partiality) while reusing the exact same row/cell objects.
      updatedIds.length = 0;
      hostInternal.$pr.clear();
      hostInternal.setState({ vrows: [...pRows], vcells: [...pCells] });
      host.flushNow();
      const partialPromoteIds = [...updatedIds];
      const partialRowTextAfter = root.querySelector('.vrow[data-id="vr0"]')?.textContent;
      const partialLeasedTextAfter = root.querySelector('.vcell[data-id="vc0"]')?.textContent;
      const partialVisTextAfter = root.querySelector(`.vcell[data-id="${nextCellId}"]`)?.textContent;
      // Subsequent unchanged sync after promotion skips again.
      updatedIds.length = 0;
      host.vrows = [...pRows];
      host.vcells = [...pCells];
      host.flushNow();
      const afterPromoteSkipIds = [...updatedIds];

      // 5. Outer-state update propagates into both immutable virtual fixed rows and grid cells.
      host.vTheme = 'dark';
      await Promise.resolve();
      const fixedTheme = root.querySelector('.vrow[data-id="vr0"]')?.getAttribute('data-theme');
      const gridTheme = root.querySelector(`.vcell[data-id="${nextCellId}"]`)?.getAttribute('data-theme');

      // 6. Explicit full refresh reconciles unchanged immutable virtual rows & cells.
      updatedIds.length = 0;
      host.forceFullRefresh();
      const fullRefreshIds = [...updatedIds];

      return {
        fixedUnchanged,
        fixedReplaced,
        vr1Text,
        caught,
        fixedRetryIds,
        vr0AfterRetry,
        gridScrollTop,
        vc1Unmounted,
        gridUnchanged,
        gridReplaced,
        visibleCellId,
        nextCellId,
        leasedText,
        visibleText,
        gridCaught,
        gridRetryIds,
        leasedAfterRetry,
        insertFailCaught,
        newCountAfterFail,
        newCountAfterRetry,
        nextCellAfterRetry,
        partialRowTextBefore,
        partialLeasedTextBefore,
        partialVisTextBefore,
        partialPromoteIds,
        partialRowTextAfter,
        partialLeasedTextAfter,
        partialVisTextAfter,
        afterPromoteSkipIds,
        fixedTheme,
        gridTheme,
        fullRefreshCount: fullRefreshIds.length,
        fullRefreshHasVr0: fullRefreshIds.includes('vr0'),
        fullRefreshHasVc0: fullRefreshIds.includes('vc0'),
      };
    });

    expect(result.fixedUnchanged).toEqual([]);
    expect(result.fixedReplaced).toEqual(['vr1']);
    expect(result.vr1Text).toBe('VRow 1 Updated');
    expect(result.fixedRetryIds).toEqual(['vr0']);
    expect(result.vr0AfterRetry).toBe('VRow 0 Retried');
    expect(result.gridScrollTop).toBeGreaterThanOrEqual(200);
    expect(result.vc1Unmounted).toBe(true);
    expect(result.gridUnchanged).toEqual([]);
    expect(result.gridReplaced.sort()).toEqual(['vc0', result.visibleCellId].sort());
    expect(result.leasedText).toBe('Leased Updated');
    expect(result.visibleText).toBe('Visible Updated');
    expect(result.gridCaught).toBe(true);
    expect(result.gridRetryIds).toEqual(['vc0']);
    expect(result.leasedAfterRetry).toBe('Leased Retried');
    expect(result.insertFailCaught).toBe(true);
    expect(result.newCountAfterFail).toBe(0);
    expect(result.newCountAfterRetry).toBe(1);
    expect(result.nextCellAfterRetry).toBe('After New Retried');
    expect(result.partialRowTextBefore).toBe('VRow 0 Retried');
    expect(result.partialLeasedTextBefore).toBe('Leased Retried');
    expect(result.partialVisTextBefore).toBe('After New Retried');
    expect(result.partialPromoteIds).toContain('vr0');
    expect(result.partialPromoteIds).toContain('vc0');
    expect(result.partialPromoteIds).toContain(result.nextCellId);
    expect(result.partialRowTextAfter).toBe('');
    expect(result.partialLeasedTextAfter).toBe('');
    expect(result.partialVisTextAfter).toBe('');
    expect(result.afterPromoteSkipIds).toEqual([]);
    expect(result.fixedTheme).toBe('dark');
    expect(result.gridTheme).toBe('dark');
    expect(result.fullRefreshHasVr0).toBe(true);
    expect(result.fullRefreshHasVc0).toBe(true);
  });
});
