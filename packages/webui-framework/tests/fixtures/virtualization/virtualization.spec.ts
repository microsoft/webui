// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { chromium, expect, test } from '@playwright/test';
import type {
  TestVirtualChat,
  TestVirtualFixed,
  TestVirtualMeasured,
  TestVirtualSparse,
  TestVirtualTree,
} from './element.js';

test.describe('virtualization E2E', () => {
  test('SSR windows initial HTML, adopts rows in place with zero remounts, and keeps logical DOM order', async ({ page }) => {
    // Capture SSR HTML directly before client JS executes.
    const resp = await page.request.get('/virtualization/fixture.html');
    expect(resp.ok()).toBe(true);
    const ssrHtml = await resp.text();
    expect(ssrHtml).toContain('data-wv-spacer="start"');
    expect(ssrHtml).toContain('data-wv-spacer="end"');
    expect(ssrHtml).toContain('virtualSeeds');
    // Resident 500-item list must be windowed to 40 rows in SSR, never 500.
    expect((ssrHtml.match(/class="row"/g) ?? []).length).toBe(40);
    // Record parser-created SSR row element reference at `interactive`, strictly
    // BEFORE deferred `<script type="module">` hydration executes.
    await page.addInitScript(() => {
      const capture = () => {
        if (document.readyState !== 'interactive') return;
        const host = document.querySelector('test-virtual-fixed') as (Element & { $ready?: boolean }) | null;
        const row0 = host?.shadowRoot?.querySelector('.row[data-idx="0"]') ?? null;
        (window as unknown as { __ssrRow0?: Element | null; __capturedBeforeHydration?: boolean }).__ssrRow0 = row0;
        (window as unknown as { __capturedBeforeHydration?: boolean }).__capturedBeforeHydration = host?.$ready !== true;
      };
      document.addEventListener('readystatechange', capture);
    });

    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => {
      const host = document.querySelector('test-virtual-fixed');
      return host && (host as unknown as { $ready?: boolean }).$ready === true;
    });

    const adoption = await page.evaluate(() => {
      const host = document.querySelector('test-virtual-fixed')!;
      const vp = host.shadowRoot!.querySelector('.vp')!;
      const rows = Array.from(vp.querySelectorAll('.row'));
      const indices = rows.map(r => Number(r.getAttribute('data-idx')));
      const row0 = vp.querySelector('.row[data-idx="0"]');
      const win = window as unknown as { __ssrRow0?: Element | null; __capturedBeforeHydration?: boolean };
      const ariaPos = row0?.getAttribute('aria-posinset');
      const ariaSet = row0?.getAttribute('aria-setsize');
      return {
        capturedBeforeHydration: win.__capturedBeforeHydration === true,
        sameNode: win.__ssrRow0 !== null && row0 === win.__ssrRow0,
        count: rows.length,
        ascending: indices.every((v, i) => i === 0 || v > indices[i - 1]),
        ariaPos,
        ariaSet,
      };
    });
    expect(adoption.capturedBeforeHydration).toBe(true);
    expect(adoption.sameNode).toBe(true);
    expect(adoption.count).toBeLessThan(30);
    expect(adoption.ascending).toBe(true);
    expect(adoption.ariaPos).toBe('1');
    expect(adoption.ariaSet).toBe('500');
  });

  test('scrolls 1D fixed + pure-flat lists with bounded O(K) DOM and supports $scrollToKey', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);

    await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      vp.scrollTop = 10_000;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const pureVp = host.shadowRoot!.querySelector('.pure-vp') as HTMLElement;
      pureVp.scrollTop = 6_400;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    });

    const state = await page.evaluate(() => {
      const host = document.querySelector('test-virtual-fixed')!;
      const rows = Array.from(host.shadowRoot!.querySelectorAll('.vp .row'));
      const idxs = rows.map(r => Number(r.getAttribute('data-idx')));
      const pureRows = Array.from(host.shadowRoot!.querySelectorAll('.pure-vp .pure-row'));
      const pureIdxs = pureRows.map(r => Number(r.getAttribute('data-idx')));
      return {
        count: rows.length,
        minIdx: idxs[0],
        maxIdx: idxs[idxs.length - 1],
        ascending: idxs.every((v, i) => i === 0 || v > idxs[i - 1]),
        pureCount: pureRows.length,
        pureMin: pureIdxs[0],
        pureAscending: pureIdxs.every((v, i) => i === 0 || v > pureIdxs[i - 1]),
      };
    });
    expect(state.count).toBeLessThan(35);
    expect(state.minIdx).toBeGreaterThanOrEqual(240);
    expect(state.maxIdx).toBeLessThanOrEqual(275);
    expect(state.ascending).toBe(true);
    expect(state.pureCount).toBeLessThan(35);
    expect(state.pureMin).toBeGreaterThanOrEqual(190);
    expect(state.pureAscending).toBe(true);

    const jumped = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const ok = await host.$scrollToKey('item-420', { align: 'center', focus: true });
      const row420 = host.shadowRoot!.querySelector('.vp .row[data-idx="420"]');
      const focused = host.shadowRoot!.activeElement === row420;
      // Target the second virtual repeat inside the same host by repeat index.
      const okSecond = await host.$scrollToIndex(320, { align: 'start', target: 1 });
      const pure320 = host.shadowRoot!.querySelector('.pure-vp .pure-row[data-idx="320"]');
      return {
        ok,
        present: row420 !== null,
        focused,
        okSecond,
        pure320Present: pure320 !== null,
      };
    });
    expect(jumped.ok).toBe(true);
    expect(jumped.present).toBe(true);
    expect(jumped.focused).toBe(true);
    expect(jumped.okSecond).toBe(true);
    expect(jumped.pure320Present).toBe(true);
  });

  test('smooth $scrollToIndex/$scrollToKey waits for scroll settlement before focusing and handles cancellation', async ({ baseURL }) => {
    const smoothBrowser = await chromium.launch({
      args: ['--enable-blink-features=DeclarativeCSSModules', '--enable-smooth-scrolling'],
    });
    try {
      const page = await smoothBrowser.newPage({ baseURL });
      await page.goto('/virtualization/fixture.html');
      await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);

      const res = await page.evaluate(async () => {
        const host = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
        const root = host.shadowRoot!;
        const vp = root.querySelector('.vp') as HTMLElement;

        // 1. Distant smooth jump with focus: starts asynchronously (scrollTop stays 0 initially),
        // waits until row 420 enters the window, transfers focus to row 420, and resolves true.
        vp.scrollTop = 0;
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        const jump420 = host.$scrollToKey('item-420', { align: 'center', behavior: 'smooth', focus: true });
        const topImmediately = vp.scrollTop;
        const ok = await jump420;
        const row420 = vp.querySelector('.row[data-idx="420"]');
        const focused420 = root.activeElement === row420;
        const topAfter420 = vp.scrollTop;

        // 2. Superseded smooth jump: starting a second jump mid-flight cancels the first (false) and focuses the second.
        const p1 = host.$scrollToIndex(20, { align: 'start', behavior: 'smooth', focus: true });
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        const p2 = host.$scrollToIndex(260, { align: 'center', behavior: 'smooth', focus: true });
        const [firstOk, secondOk] = await Promise.all([p1, p2]);
        const row260 = vp.querySelector('.row[data-idx="260"]');
        const focused260 = root.activeElement === row260;

        // 3. User wheel interruption mid-flight: cancels smooth jump (false) without stealing focus to the container.
        const p3 = host.$scrollToIndex(5, { align: 'start', behavior: 'smooth', focus: true });
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        vp.dispatchEvent(new WheelEvent('wheel', { deltaY: 20, bubbles: true, cancelable: true }));
        const abortedOk = await p3;
        const focusedAfterAbort = root.activeElement === vp;

        // 4. External script interruption mid-flight: snapping scrollTop away cancels without stealing focus.
        const p4 = host.$scrollToIndex(480, { align: 'start', behavior: 'smooth', focus: true });
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        vp.scrollTop = 0;
        const scriptAbortOk = await p4;
        const focusedAfterScriptAbort = root.activeElement === vp;

        // 5. CSS `scroll-behavior: smooth` on an element scroll root with default `behavior: 'auto'`.
        // Also verifies that passing an already-focused leased row (row 260) mid-flight does not
        // interrupt or retarget the smooth scroll animation.
        vp.scrollTo({ top: 0, behavior: 'instant' });
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        vp.style.scrollBehavior = 'smooth';
        const cssElemJump = host.$scrollToKey('item-450', { align: 'center', focus: true });
        const cssElemTopImmediately = vp.scrollTop;
        const cssElemOk = await cssElemJump;
        const row450 = vp.querySelector('.row[data-idx="450"]');
        const cssElemFocused = root.activeElement === row450;
        const cssElemTopAfter = vp.scrollTop;

        // Explicit `behavior: 'instant'` bypasses CSS `scroll-behavior: smooth`.
        const instantJump = host.$scrollToIndex(10, { align: 'start', behavior: 'instant', focus: true });
        const instantTopImmediately = vp.scrollTop;
        const instantOk = await instantJump;
        vp.style.scrollBehavior = '';

        // 6. CSS `scroll-behavior: smooth` on `:root` for a `virtual-scroll-root="window"` list with default `behavior: 'auto'`.
        const tableHost = document.querySelector('test-virtual-table') as any;
        const tableRoot = tableHost.shadowRoot as ShadowRoot;
        window.scrollTo({ top: 0, behavior: 'instant' });
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.documentElement.style.scrollBehavior = 'smooth';

        // 6a. Jumping from above the list (scrollY = 0 < s.oy) to index 0 must wait for viewport arrival at s.oy.
        const cssWinStartJump = tableHost.$scrollToIndex(0, { align: 'start', focus: true, target: 1 });
        const cssWinStartYImmediately = window.scrollY;
        const cssWinStartOk = await cssWinStartJump;
        const cssWinStartYAfter = window.scrollY;
        const wrow0 = tableRoot.querySelector('.wrow[data-idx="0"]');
        const cssWinStartFocused = tableRoot.activeElement === wrow0;

        // 6b. Distant jump on window root with default `behavior: 'auto'` waits for smooth settlement before focusing.
        const cssWinJump = tableHost.$scrollToIndex(160, { align: 'start', focus: true, target: 1 });
        const cssWinYImmediately = window.scrollY;
        const cssWinOk = await cssWinJump;
        const wrow160 = tableRoot.querySelector('.wrow[data-idx="160"]');
        const cssWinFocused = tableRoot.activeElement === wrow160;
        const cssWinYAfter = window.scrollY;
        document.documentElement.style.scrollBehavior = '';

        return {
          topImmediately,
          ok,
          has420: row420 !== null,
          focused420,
          topAfter420,
          firstOk,
          secondOk,
          has260: row260 !== null,
          focused260,
          abortedOk,
          focusedAfterAbort,
          scriptAbortOk,
          focusedAfterScriptAbort,
          cssElemTopImmediately,
          cssElemOk,
          has450: row450 !== null,
          cssElemFocused,
          cssElemTopAfter,
          instantTopImmediately,
          instantOk,
          cssWinStartYImmediately,
          cssWinStartOk,
          cssWinStartYAfter,
          cssWinStartFocused,
          cssWinYImmediately,
          cssWinOk,
          hasWrow160: wrow160 !== null,
          cssWinFocused,
          cssWinYAfter,
        };
      });

      expect(res.topImmediately).toBe(0);
      expect(res.ok).toBe(true);
      expect(res.has420).toBe(true);
      expect(res.focused420).toBe(true);
      expect(res.topAfter420).toBeGreaterThan(15_000);

      expect(res.firstOk).toBe(false);
      expect(res.secondOk).toBe(true);
      expect(res.has260).toBe(true);
      expect(res.focused260).toBe(true);

      expect(res.abortedOk).toBe(false);
      expect(res.focusedAfterAbort).toBe(false);

      expect(res.scriptAbortOk).toBe(false);
      expect(res.focusedAfterScriptAbort).toBe(false);

      expect(res.cssElemTopImmediately).toBe(0);
      expect(res.cssElemOk).toBe(true);
      expect(res.has450).toBe(true);
      expect(res.cssElemFocused).toBe(true);
      expect(res.cssElemTopAfter).toBeGreaterThan(16_000);

      expect(res.instantOk).toBe(true);
      expect(res.instantTopImmediately).toBeLessThan(1000);

      expect(res.cssWinStartYImmediately).toBe(0);
      expect(res.cssWinStartOk).toBe(true);
      expect(res.cssWinStartYAfter).toBeGreaterThan(100);
      expect(res.cssWinStartFocused).toBe(true);

      expect(res.cssWinYImmediately).toBe(res.cssWinStartYAfter);
      expect(res.cssWinOk).toBe(true);
      expect(res.hasWrow160).toBe(true);
      expect(res.cssWinFocused).toBe(true);
      expect(res.cssWinYAfter).toBeGreaterThan(res.cssWinStartYAfter + 5_000);
    } finally {
      await smoothBrowser.close();
    }
  });

  test('preserves focus lease across scroll-away and recovers focus on confirmed deletion', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);

    const leaseState = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      const input0 = vp.querySelector('.row[data-idx="0"] .edit') as HTMLInputElement;
      input0.focus();
      input0.setSelectionRange(1, 4);

      vp.scrollTop = 10_000;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const row0StillMounted = vp.querySelector('.row[data-idx="0"]');
      const rows = Array.from(vp.querySelectorAll('.row'));
      const idxs = rows.map(r => Number(r.getAttribute('data-idx')));
      const stillFocused = host.shadowRoot!.activeElement === input0;
      const selStart = input0.selectionStart;
      const selEnd = input0.selectionEnd;

      // Now confirm deletion of leased focused row 0.
      host.deleteByIndex(0);
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const activeAfterDelete = host.shadowRoot!.activeElement;
      return {
        leaseKept: row0StillMounted !== null,
        stillFocused,
        selStart,
        selEnd,
        ascendingWithLease: idxs.every((v, i) => i === 0 || v > idxs[i - 1]),
        focusRecoveredOffBody: document.activeElement !== document.body && activeAfterDelete !== null,
        recoveredCount: host.recoveredEvents.length,
        recoveredDeletedKey: host.recoveredEvents[0]?.deletedKey,
      };
    });
    expect(leaseState.leaseKept).toBe(true);
    expect(leaseState.stillFocused).toBe(true);
    expect(leaseState.selStart).toBe(1);
    expect(leaseState.selEnd).toBe(4);
    expect(leaseState.ascendingWithLease).toBe(true);
    expect(leaseState.focusRecoveredOffBody).toBe(true);
    expect(leaseState.recoveredCount).toBe(1);
    expect(leaseState.recoveredDeletedKey).toBe('item-0');
  });

  test('measured feed preserves anchor when an offscreen/above row grows', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-measured') as any)?.$ready === true);

    const drift = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-measured') as TestVirtualMeasured;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      vp.scrollTop = 1200;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const vpRect = vp.getBoundingClientRect();
      const visibleCards = Array.from(vp.querySelectorAll('.card'))
        .map(el => ({ el, idx: Number(el.getAttribute('data-idx')), top: el.getBoundingClientRect().top - vpRect.top }))
        .filter(c => c.top >= 0 && c.top < 240);
      const anchor = visibleCards[0];
      const aboveIdx = anchor.idx - 1;
      const beforeTop = anchor.top;

      const beforeScroll = vp.scrollTop;
      const beforeSpacer = (vp.querySelector('[data-wv-spacer="start"]') as HTMLElement)?.style.blockSize;
      const beforeFirst = Number(vp.querySelector('.card')?.getAttribute('data-idx') ?? -1);

      // Grow the row strictly above the visual anchor (sm 32px -> xl 180px).
      host.growIndex(aboveIdx, 'xl');
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));

      const afterEl = vp.querySelector(`.card[data-idx="${anchor.idx}"]`)!;
      const afterTop = afterEl.getBoundingClientRect().top - vpRect.top;
      const afterSpacer = (vp.querySelector('[data-wv-spacer="start"]') as HTMLElement)?.style.blockSize;
      const afterFirst = Number(vp.querySelector('.card')?.getAttribute('data-idx') ?? -1);
      return {
        drift: Math.abs(afterTop - beforeTop),
        anchorIdx: anchor.idx,
        aboveIdx,
        beforeTop,
        afterTop,
        beforeScroll,
        afterScroll: vp.scrollTop,
        beforeSpacer,
        afterSpacer,
        beforeFirst,
        afterFirst,
      };
    });
    expect(drift.drift, JSON.stringify(drift)).toBeLessThanOrEqual(1.5);
  });

  test('bottom-anchored chat opens at bottom, auto-follows appends, detaches on scroll-up, and preserves reading anchor on prepend', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-chat') as any)?.$ready === true);

    const result = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-chat') as TestVirtualChat;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const initialAtBottom = Math.abs((vp.scrollHeight - vp.clientHeight) - vp.scrollTop) <= 4;
      const hasLastInitially = vp.querySelector('.msg[data-idx="119"]') !== null;

      // Append while pinned -> stays pinned to bottom.
      host.appendMessage('Fresh message');
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const pinnedAfterAppend = Math.abs((vp.scrollHeight - vp.clientHeight) - vp.scrollTop) <= 4;

      // Scroll up to detach auto-follow.
      vp.scrollTop = 1800;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const vpRect = vp.getBoundingClientRect();
      const firstVis = Array.from(vp.querySelectorAll('.msg'))
        .map(el => ({ el, text: el.textContent, top: el.getBoundingClientRect().top - vpRect.top }))
        .find(x => x.top >= 0)!;

      // Prepend 20 older messages while detached -> reading row stays visually anchored!
      host.prependOlder(20);
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const matchingAfter = Array.from(vp.querySelectorAll('.msg'))
        .find(el => el.textContent === firstVis.text);
      const afterTop = matchingAfter ? matchingAfter.getBoundingClientRect().top - vpRect.top : 9999;

      return {
        initialAtBottom,
        hasLastInitially,
        pinnedAfterAppend,
        prependDrift: Math.abs(afterTop - firstVis.top),
      };
    });
    expect(result.initialAtBottom).toBe(true);
    expect(result.hasLastInitially).toBe(true);
    expect(result.pinnedAfterAppend).toBe(true);
    expect(result.prependDrift).toBeLessThanOrEqual(1.5);
  });

  test('outer virtual-scroll-root="#table-scroll" virtualizes <tbody> with colspan spacers', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-table') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-table')!;
      const root = host.shadowRoot!;
      const scroller = root.getElementById('table-scroll') as HTMLElement;
      scroller.scrollTop = 3600;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rows = Array.from(root.querySelectorAll('tbody .trow'));
      const table = root.querySelector('table');
      const spacerTd = root.querySelector('tbody tr[data-wv-spacer="start"] > td');
      return {
        count: rows.length,
        minIdx: Number(rows[0]?.getAttribute('data-idx') ?? -1),
        colspan: spacerTd?.getAttribute('colspan'),
        tableRowCount: table?.getAttribute('aria-rowcount'),
        firstRowIndex: rows[0]?.getAttribute('aria-rowindex'),
        firstRowPosInSet: rows[0]?.getAttribute('aria-posinset'),
      };
    });
    expect(res.count).toBeLessThan(35);
    expect(res.minIdx).toBeGreaterThanOrEqual(90);
    expect(res.colspan).toBe('3');
    expect(res.tableRowCount).toBe('201');
    expect(res.firstRowIndex).toBe(String(res.minIdx + 2));
    expect(res.firstRowPosInSet).toBeNull();
  });

  test('sparse 10M-row list uses rail.js + @virtual-range and jumps accurately to row 5,000,000', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sparse') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      const ok = await host.$scrollToIndex(5_000_000, { align: 'start', focus: true });
      const row5m = vp.querySelector('.srow[data-idx="5000000"]');
      return {
        ok,
        scrollHeight: vp.scrollHeight,
        domCount: vp.querySelectorAll('.srow').length,
        foundRow5m: row5m?.textContent?.trim(),
        rangeCalls: host.rangeCalls.length,
      };
    });
    expect(res.ok).toBe(true);
    expect(res.scrollHeight).toBeLessThanOrEqual(8_005_000);
    expect(res.domCount).toBeLessThan(60);
    expect(res.foundRow5m).toBe('Sparse 5000000');
    expect(res.rangeCalls).toBeGreaterThanOrEqual(1);
  });

  test('1D sparse mode preserves exact scroll extent and row offsets across missing leading, trailing, interior, and all-missing async spans', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sparse') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const root = host.shadowRoot!;
      const vp = root.querySelector('.vp') as HTMLElement;
      const waitFrames = async () => {
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      };

      // Switch to a 500-row non-railed sparse list (500 * 40px = 20,000px exact extent) with async/deferred fetches.
      host.deferRange = true;
      host.sparseTotal = 500;
      host.loadSlice(0, 20);
      await host.$whenRendered();
      await waitFrames();

      // 1. All-missing active window: scroll to row 100 (4000px) while slice stays [0, 20).
      vp.scrollTop = 4000;
      await waitFrames();
      const allMissing = {
        scrollHeight: vp.scrollHeight,
        scrollTop: vp.scrollTop,
        domCount: vp.querySelectorAll('.srow').length,
      };

      const rowTop = (el: HTMLElement | null): number =>
        el ? Math.round(el.getBoundingClientRect().top - vp.getBoundingClientRect().top + vp.scrollTop) : -1;

      // 2. Leading-missing span: slice covers trailing portion [103, 115) of window [98, 108).
      host.loadSlice(103, 12);
      await host.$whenRendered();
      await waitFrames();
      const leadingMissing = {
        scrollHeight: vp.scrollHeight,
        scrollTop: vp.scrollTop,
        row103Top: rowTop(vp.querySelector('.srow[data-idx="103"]')),
      };

      // 3. Trailing-missing span: slice covers leading portion [95, 103) of window [98, 108).
      host.loadSlice(95, 8);
      await host.$whenRendered();
      await waitFrames();
      const row100 = vp.querySelector('.srow[data-idx="100"]') as HTMLElement | null;
      const trailingMissing = {
        scrollHeight: vp.scrollHeight,
        scrollTop: vp.scrollTop,
        row100Top: rowTop(row100),
      };

      // 4. Interior hole: focus row 100 (retaining it via focus lease) while slice shifts to [104, 115).
      row100!.focus({ preventScroll: true });
      await waitFrames();
      host.loadSlice(104, 11);
      await host.$whenRendered();
      await waitFrames();
      const interiorHole = {
        scrollHeight: vp.scrollHeight,
        scrollTop: vp.scrollTop,
        row100Top: rowTop(vp.querySelector('.srow[data-idx="100"]')),
        row104Top: rowTop(vp.querySelector('.srow[data-idx="104"]')),
      };

      // 5. Async resolution of the full window restores all rows with zero scroll drift.
      (root.activeElement as HTMLElement | null)?.blur?.();
      vp.scrollTop = 12_000; // row 300, completely outside [104, 115)
      await waitFrames();
      const pending300 = { scrollHeight: vp.scrollHeight, scrollTop: vp.scrollTop, domCount: vp.querySelectorAll('.srow').length };
      host.loadSlice(295, 25);
      await host.$whenRendered();
      await waitFrames();
      const resolved300 = {
        scrollHeight: vp.scrollHeight,
        scrollTop: vp.scrollTop,
        row300Top: rowTop(vp.querySelector('.srow[data-idx="300"]')),
      };

      // 6. Railed (>8M px) all-missing active window keeps full 8,000,000px physical extent without collapse.
      host.sparseTotal = 10_000_000;
      host.loadSlice(0, 20);
      await host.$whenRendered();
      await waitFrames();
      vp.scrollTop = 4_000_000;
      await waitFrames();
      const railedAllMissing = {
        scrollHeight: vp.scrollHeight,
        domCount: vp.querySelectorAll('.srow').length,
      };

      return { allMissing, leadingMissing, trailingMissing, interiorHole, pending300, resolved300, railedAllMissing };
    });

    expect(res.allMissing).toEqual({ scrollHeight: 20_000, scrollTop: 4000, domCount: 0 });
    expect(res.leadingMissing.scrollHeight).toBe(20_000);
    expect(res.leadingMissing.scrollTop).toBe(4000);
    expect(Math.abs(res.leadingMissing.row103Top - 4120)).toBeLessThanOrEqual(2);
    expect(res.trailingMissing.scrollHeight).toBe(20_000);
    expect(res.trailingMissing.scrollTop).toBe(4000);
    expect(Math.abs(res.trailingMissing.row100Top - 4000)).toBeLessThanOrEqual(2);
    expect(res.interiorHole.scrollHeight).toBe(20_000);
    expect(res.interiorHole.scrollTop).toBe(4000);
    expect(Math.abs(res.interiorHole.row100Top - 4000)).toBeLessThanOrEqual(2);
    expect(Math.abs(res.interiorHole.row104Top - 4160)).toBeLessThanOrEqual(2);
    expect(res.pending300).toEqual({ scrollHeight: 20_000, scrollTop: 12_000, domCount: 0 });
    expect(res.resolved300.scrollHeight).toBe(20_000);
    expect(res.resolved300.scrollTop).toBe(12_000);
    expect(Math.abs(res.resolved300.row300Top - 12_000)).toBeLessThanOrEqual(2);
    expect(res.railedAllMissing.scrollHeight).toBe(8_000_000);
    expect(res.railedAllMissing.domCount).toBe(0);
  });

  test('2D ARIA grid uses single container inline padding (zero per-row horizontal spacers) and valid ARIA row/col indices', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-grid') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-grid')!;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      vp.scrollTop = 2000;
      vp.scrollLeft = 800;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rows = Array.from(vp.querySelectorAll('[role="row"]'));
      const cells = Array.from(vp.querySelectorAll('.gcell'));
      const firstRow = rows[0];
      const firstCell = firstRow?.querySelector('.gcell');
      return {
        rowCount: vp.getAttribute('aria-rowcount'),
        colCount: vp.getAttribute('aria-colcount'),
        renderedRows: rows.length,
        renderedCells: cells.length,
        inlineOffset: parseFloat((firstRow as HTMLElement | undefined)?.style.marginInlineStart || vp.style.paddingInlineStart || '0'),
        rowSpacers: vp.querySelectorAll('[role="row"] [data-wv-spacer]').length,
        firstRowIndex: Number(firstRow?.getAttribute('aria-rowindex') ?? 0),
        firstColIndex: Number(firstCell?.getAttribute('aria-colindex') ?? 0),
      };
    });
    expect(res.rowCount).toBe('200');
    expect(res.colCount).toBe('20');
    // 5 visible rows + up to 2 trailing + 16 velocity-aware leading overscan = max 23 rows.
    expect(res.renderedRows).toBeLessThanOrEqual(25);
    expect(res.renderedCells).toBeLessThan(200);
    expect(res.inlineOffset).toBeGreaterThan(0);
    expect(res.rowSpacers).toBe(0);
    expect(res.firstRowIndex).toBeGreaterThanOrEqual(45);
    expect(res.firstColIndex).toBeGreaterThanOrEqual(5);
  });

  test('non-ARIA 2D CSS Grid SSR places cells at exact logical offsets with zero JS (start=0 and nonzero offset)', async ({ browser }) => {
    const context = await browser.newContext({ javaScriptEnabled: false });
    try {
      const page = await context.newPage();
      await page.goto('/virtualization/fixture.html');

      const geom = await page.evaluate(() => {
        const host = document.querySelector('test-virtual-grid')!;
        const root = host.shadowRoot!;

        // 1. Resident non-ARIA grid (global_start = 0, 200 rows x 20 cols, 40px x 100px)
        const flatVp = root.querySelector('.flat-vp') as HTMLElement;
        const flatRect = flatVp.getBoundingClientRect();
        const flatCell0 = flatVp.querySelector('.fcell[data-idx="0"]')!;
        const flatCell20 = flatVp.querySelector('.fcell[data-idx="20"]')!;

        // 2. Sparse non-ARIA grid (global_start = 200 -> row 10, top_px = 400px, 200 rows total)
        const sparseVp = root.querySelector('.flat-sparse-vp') as HTMLElement;
        const sparseRect = sparseVp.getBoundingClientRect();
        const sparseCell200 = sparseVp.querySelector('.fscell[data-idx="200"]')!;
        const sparseCell220 = sparseVp.querySelector('.fscell[data-idx="220"]')!;

        return {
          flatCell0Top: Math.round(flatCell0.getBoundingClientRect().top - flatRect.top - flatVp.clientTop),
          flatCell0Left: Math.round(flatCell0.getBoundingClientRect().left - flatRect.left - flatVp.clientLeft),
          flatCell20Top: Math.round(flatCell20.getBoundingClientRect().top - flatRect.top - flatVp.clientTop),
          flatCell20Left: Math.round(flatCell20.getBoundingClientRect().left - flatRect.left - flatVp.clientLeft),
          flatScrollHeight: flatVp.scrollHeight,
          flatScrollWidth: flatVp.scrollWidth,
          sparseCell200Top: Math.round(sparseCell200.getBoundingClientRect().top - sparseRect.top - sparseVp.clientTop),
          sparseCell200Left: Math.round(sparseCell200.getBoundingClientRect().left - sparseRect.left - sparseVp.clientLeft),
          sparseCell220Top: Math.round(sparseCell220.getBoundingClientRect().top - sparseRect.top - sparseVp.clientTop),
          sparseCell220Left: Math.round(sparseCell220.getBoundingClientRect().left - sparseRect.left - sparseVp.clientLeft),
          sparseScrollHeight: sparseVp.scrollHeight,
          sparseScrollWidth: sparseVp.scrollWidth,
        };
      });

      // global_start = 0: first cell must start at y = 0, x = 0 (NOT shifted down by one row pitch),
      // and row 1 col 0 must wrap to x = 0 instead of spilling into the trailing inline_end track.
      expect(geom.flatCell0Top).toBe(0);
      expect(geom.flatCell0Left).toBe(0);
      expect(geom.flatCell20Top).toBe(40);
      expect(geom.flatCell20Left).toBe(0);
      expect(geom.flatScrollHeight).toBe(8000);
      expect(geom.flatScrollWidth).toBe(2000);

      // global_start = 200 (row 10): first cell must start at y = 400px (top_px), row 11 at 440px, x = 0.
      expect(geom.sparseCell200Top).toBe(400);
      expect(geom.sparseCell200Left).toBe(0);
      expect(geom.sparseCell220Top).toBe(440);
      expect(geom.sparseCell220Left).toBe(0);
      expect(geom.sparseScrollHeight).toBe(8000);
      expect(geom.sparseScrollWidth).toBe(2000);
    } finally {
      await context.close();
    }
  });

  test('sticky section headers stay pinned in exact logical order with zero duplicate headings', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sticky') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-sticky')!;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      // Scroll to index 35 (inside Section 3, whose header is index 30).
      vp.scrollTop = 35 * 40;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const headers = Array.from(vp.querySelectorAll('h2[data-wv-sticky]'));
      const allNodes = Array.from(vp.querySelectorAll('[data-idx]'));
      const idxs = allNodes.map(n => Number(n.getAttribute('data-idx')));
      return {
        headerTexts: headers.map(h => h.textContent?.trim()),
        ascending: idxs.every((v, i) => i === 0 || v > idxs[i - 1]),
      };
    });
    expect(res.headerTexts).toContain('Section 3');
    // No duplicated heading text.
    expect(new Set(res.headerTexts).size).toBe(res.headerTexts.length);
    expect(res.ascending).toBe(true);
  });

  test('sticky prefix lookup reuses cached heading across range shifts (O(delta) scans) and invalidates on data or predicate dependency updates', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sticky') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitFrames = () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      const host = document.querySelector('test-virtual-sticky') as HTMLElement & {
        groupedRows: Array<{ id: string; idx: number; isHeader: boolean; label: string }>;
        activeStickyKind: string;
        depRows: Array<{ id: string; idx: number; kind: string; label: string }>;
      };
      const root = host.shadowRoot!;
      const vp = root.querySelector('.vp') as HTMLElement;
      const vpDep = root.querySelector('.vp-dep') as HTMLElement;

      // 4,000 rows with only TWO headers (at index 0 and index 2,000), tracking
      // how many times isHeader is evaluated on rows in the prefix [0..1999].
      let prefixHeaderReads = 0;
      const rows = Array.from({ length: 4000 }, (_, i) => {
        const header = i === 0 || i === 2000;
        const row = { id: `big-${i}`, idx: i, label: header ? `Big Header ${i}` : `Row ${i}` } as {
          id: string; idx: number; isHeader: boolean; label: string;
        };
        Object.defineProperty(row, 'isHeader', {
          enumerable: true,
          get() {
            if (i < 2000) prefixHeaderReads++;
            return header;
          },
        });
        return row;
      });
      host.groupedRows = rows;
      await waitFrames();

      // Step downward across 20 distinct range shifts inside [100..1900].
      // Without caching, each step would rescan back to 0 (~20,000+ prefix reads).
      // With O(delta) caching, each crossed row is scanned at most once.
      vp.scrollTop = 100 * 40;
      await waitFrames();
      prefixHeaderReads = 0;

      for (let step = 1; step <= 20; step++) {
        vp.scrollTop = (100 + step * 80) * 40;
        await waitFrames();
      }
      const readsDuringDownwardScroll = prefixHeaderReads;
      const headerAt1700 = vp.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      // Scroll slightly back up (still below header 0): O(1), zero prefix re-scans.
      prefixHeaderReads = 0;
      vp.scrollTop = 1200 * 40;
      await waitFrames();
      const readsDuringUpwardSameSection = prefixHeaderReads;
      const headerAt1200 = vp.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      // Cross past header 2000 downward, then cross back up past 2000 -> restores header 0.
      vp.scrollTop = 2100 * 40;
      await waitFrames();
      const headerAt2100 = vp.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;
      vp.scrollTop = 1900 * 40;
      await waitFrames();
      const headerBackAt1900 = vp.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      // Collection replacement invalidates cache and updates pinned heading immediately.
      host.groupedRows = Array.from({ length: 4000 }, (_, i) => ({
        id: `v2-${i}`,
        idx: i,
        isHeader: i === 1800,
        label: i === 1800 ? 'Updated Header 1800' : `Row2 ${i}`,
      }));
      await waitFrames();
      const headerAfterDataUpdate = vp.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      // External reactive predicate dependency (`activeStickyKind`) invalidates cache without mutating array.
      host.depRows = Array.from({ length: 200 }, (_, i) => ({
        id: `dep-${i}`,
        idx: i,
        kind: i === 5 ? 'primary' : i === 15 ? 'secondary' : 'item',
        label: `Dep ${i}`,
      }));
      host.activeStickyKind = 'primary';
      await waitFrames();
      vpDep.scrollTop = 40 * 40;
      await waitFrames();
      const depHeaderPrimary = vpDep.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      host.activeStickyKind = 'secondary';
      await waitFrames();
      const depHeaderSecondary = vpDep.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      host.activeStickyKind = 'none';
      await waitFrames();
      const depHeaderNone = vpDep.querySelector('h2[data-wv-sticky]')?.textContent?.trim() ?? null;

      return {
        readsDuringDownwardScroll,
        readsDuringUpwardSameSection,
        headerAt1700,
        headerAt1200,
        headerAt2100,
        headerBackAt1900,
        headerAfterDataUpdate,
        depHeaderPrimary,
        depHeaderSecondary,
        depHeaderNone,
      };
    });

    // 20 steps covering rows 100..1700 (= 1,600 rows) + small visible-row reads, strictly << O(steps * rs) (~18,000+).
    expect(res.readsDuringDownwardScroll).toBeLessThan(3500);
    // Upward scroll within the same section does not rescan the prefix (only newly mounted visible rows read isHeader).
    expect(res.readsDuringUpwardSameSection).toBeLessThan(100);
    expect(res.headerAt1700).toBe('Big Header 0');
    expect(res.headerAt1200).toBe('Big Header 0');
    expect(res.headerAt2100).toBe('Big Header 2000');
    expect(res.headerBackAt1900).toBe('Big Header 0');
    expect(res.headerAfterDataUpdate).toBe('Updated Header 1800');
    expect(res.depHeaderPrimary).toBe('Dep 5');
    expect(res.depHeaderSecondary).toBe('Dep 15');
    expect(res.depHeaderNone).toBeNull();
  });

  test('virtualized Favorites tree preserves sibling ARIA attributes, bounds DOM on large folder expand, supports $scrollToKey, and recovers focus on collapse', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-tree') as any)?.$ready === true);

    const initial = await page.evaluate(() => {
      const host = document.querySelector('test-virtual-tree')!;
      const vp = host.shadowRoot!.querySelector('.vp')!;
      const getAria = (id: string) => {
        const el = vp.querySelector(`.tree-row[data-id="${id}"]`);
        return el ? {
          level: el.getAttribute('aria-level'),
          setsize: el.getAttribute('aria-setsize'),
          posinset: el.getAttribute('aria-posinset'),
          expanded: el.getAttribute('aria-expanded'),
          depth: el.getAttribute('data-depth'),
        } : null;
      };
      return {
        rowCount: vp.querySelectorAll('.tree-row').length,
        bar: getAria('folder-bar'),
        eng: getAria('folder-eng'),
        deep1: getAria('fav-deep-1'),
        other: getAria('folder-other'),
      };
    });

    // Initial expanded tree has 10 visible rows; sibling aria-setsize/aria-posinset
    // MUST reflect each node's parent folder, NEVER the flat list total (10).
    expect(initial.rowCount).toBe(10);
    expect(initial.bar).toEqual({ level: '1', setsize: '2', posinset: '1', expanded: 'true', depth: '1' });
    expect(initial.eng).toEqual({ level: '2', setsize: '3', posinset: '2', expanded: 'true', depth: '2' });
    expect(initial.deep1).toEqual({ level: '4', setsize: '3', posinset: '2', expanded: null, depth: '4' });
    expect(initial.other).toEqual({ level: '1', setsize: '2', posinset: '2', expanded: 'false', depth: '1' });

    // Expand the 1,500-bookmark Work folder: DOM stays strictly O(K) and sibling ARIA stays intact.
    const expandedState = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-tree') as TestVirtualTree;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
      host.toggleFolder('folder-work');
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const domCountAfterExpand = vp.querySelectorAll('.tree-row').length;
      const totalLogical = host.favoriteRows.length;

      // Jump directly to bookmark #1200 inside the expanded folder and focus it.
      const jumped = await host.$scrollToKey('fav-work-1200', { align: 'center', focus: true });
      const row1200 = vp.querySelector('.tree-row[data-id="fav-work-1200"]');
      const aria1200 = row1200 ? {
        level: row1200.getAttribute('aria-level'),
        setsize: row1200.getAttribute('aria-setsize'),
        posinset: row1200.getAttribute('aria-posinset'),
        focused: host.shadowRoot!.activeElement === row1200,
      } : null;

      // Collapse the folder while focus is on fav-work-1200 -> focus recovers cleanly.
      host.toggleFolder('folder-work');
      await host.$whenRendered();
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      return {
        domCountAfterExpand,
        totalLogical,
        jumped,
        aria1200,
        focusOffBody: document.activeElement !== document.body && host.shadowRoot!.activeElement !== null,
        recoveredDeletedKey: host.recoveredEvents[0]?.deletedKey,
        rowsAfterCollapse: host.favoriteRows.length,
      };
    });

    expect(expandedState.totalLogical).toBe(1510);
    expect(expandedState.domCountAfterExpand).toBeLessThan(35);
    expect(expandedState.jumped).toBe(true);
    expect(expandedState.aria1200).toEqual({
      level: '4',
      setsize: '1500',
      posinset: '1201',
      focused: true,
    });
    expect(expandedState.focusOffBody).toBe(true);
    expect(expandedState.recoveredDeletedKey).toBe('fav-work-1200');
    expect(expandedState.rowsAfterCollapse).toBe(10);
  });

  test('supports non-pixel CSS length units (rem) in SSR and live root font-size scaling without scroll style readbacks', async ({ page }) => {
    const resp = await page.request.get('/virtualization/fixture.html');
    expect(resp.ok()).toBe(true);
    const ssrHtml = await resp.text();
    // 500 items, 40 SSR rows -> 460 remaining * 2.5rem = 1150rem native CSS spacer in SSR.
    expect(ssrHtml).toContain('block-size:1150rem');

    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-grid') as any)?.$ready === true);

    const scaling = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-fixed')!;
      const remVp = host.shadowRoot!.querySelector('.rem-vp') as HTMLElement;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const scrollHeightAt16 = remVp.scrollHeight;

      // Scale root font-size from 16px -> 24px (2.5rem changes from 40px -> 60px).
      document.documentElement.style.fontSize = '24px';
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const scrollHeightAt24 = remVp.scrollHeight;

      remVp.scrollTop = 60 * 200; // row 200 at 60px pitch
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const firstIdx = Number(remVp.querySelector('.rem-row')?.getAttribute('data-idx') ?? -1);

      // Reset root font-size and verify 0 getComputedStyle / 0 getBoundingClientRect during scrolling.
      document.documentElement.style.fontSize = '';
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      let computedStyleCalls = 0;
      let rectCalls = 0;
      const origGcs = window.getComputedStyle;
      const origRect = Element.prototype.getBoundingClientRect;
      window.getComputedStyle = function (...args: Parameters<typeof origGcs>) {
        computedStyleCalls++;
        return origGcs.apply(this, args);
      };
      Element.prototype.getBoundingClientRect = function (...args: Parameters<typeof origRect>) {
        rectCalls++;
        return origRect.apply(this, args);
      };

      try {
        const fixedVp = host.shadowRoot!.querySelector('.vp') as HTMLElement;
        const gridVp = document.querySelector('test-virtual-grid')!.shadowRoot!.querySelector('.vp') as HTMLElement;
        for (let i = 1; i <= 15; i++) {
          fixedVp.scrollTop = i * 400;
          gridVp.scrollTop = i * 200;
          gridVp.scrollLeft = i * 60;
          await new Promise(r => requestAnimationFrame(r));
        }
      } finally {
        window.getComputedStyle = origGcs;
        Element.prototype.getBoundingClientRect = origRect;
      }

      return { scrollHeightAt16, scrollHeightAt24, firstIdx, computedStyleCalls, rectCalls };
    });

    // 500 * 40px = 20,000px at 16px root; 500 * 60px = 30,000px at 24px root.
    expect(Math.abs(scaling.scrollHeightAt16 - 20_000)).toBeLessThanOrEqual(8);
    expect(Math.abs(scaling.scrollHeightAt24 - 30_000)).toBeLessThanOrEqual(8);
    expect(scaling.firstIdx).toBeGreaterThanOrEqual(190);
    expect(scaling.firstIdx).toBeLessThanOrEqual(205);
    expect(scaling.computedStyleCalls).toBe(0);
    expect(scaling.rectCalls).toBe(0);
  });

  test('text and nested descendant ARIA attributes do not suppress generated root ARIA positions on lists or grids', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-grid') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const fixedRoot = document.querySelector('test-virtual-fixed')!.shadowRoot!;
      const nestedVp = fixedRoot.querySelector('.aria-nested-vp') as HTMLElement;
      const rootVp = fixedRoot.querySelector('.aria-root-vp') as HTMLElement;
      const gridVp = document.querySelector('test-virtual-grid')!.shadowRoot!.querySelector('.aria-nested-grid') as HTMLElement;

      const an0 = nestedVp.querySelector('.an-row[data-idx="0"]')!;
      const ar0 = rootVp.querySelector('.ar-row[data-idx="0"]')!;
      const ag0 = gridVp.querySelector('.angcell[data-idx="0"]')!;

      const an0Pos = an0.getAttribute('aria-posinset');
      const an0Set = an0.getAttribute('aria-setsize');
      const ar0Pos = ar0.getAttribute('aria-posinset');
      const ar0Set = ar0.getAttribute('aria-setsize');
      const ag0Col = ag0.getAttribute('aria-colindex');

      nestedVp.scrollTop = 3200; // row 100
      gridVp.scrollLeft = 600;   // col 6
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

      const an100 = nestedVp.querySelector('.an-row[data-idx="100"]');
      const scrolledGridCell = gridVp.querySelector('.angcell[data-idx="6"]');
      return {
        an0Pos,
        an0Set,
        an100Pos: an100?.getAttribute('aria-posinset') ?? null,
        an100Set: an100?.getAttribute('aria-setsize') ?? null,
        ar0Pos,
        ar0Set,
        ag0Col,
        ag6Col: scrolledGridCell?.getAttribute('aria-colindex') ?? null,
      };
    });

    // Nested static/dynamic aria-posinset/aria-setsize + text must NOT suppress root generation.
    expect(res.an0Pos).toBe('1');
    expect(res.an0Set).toBe('500');
    expect(res.an100Pos).toBe('101');
    expect(res.an100Set).toBe('500');

    // Authored root aria-setsize="999" is preserved while root aria-posinset is still generated.
    expect(res.ar0Set).toBe('999');
    expect(res.ar0Pos).toBe('1');

    // Nested static/dynamic aria-colindex + text must NOT suppress generated root gridcell aria-colindex.
    expect(res.ag0Col).toBe('1');
    expect(res.ag6Col).toBe('7');
  });

  test('measured mode handles 0px (display: none) row collapse/expand and invalidates offscreen Fenwick heights on container width resize', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-measured') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-measured') as any;
      const root = host.shadowRoot as ShadowRoot;
      const vp = root.querySelector('.vp') as HTMLElement;
      const waitFrames = async () => {
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      };
      vp.style.width = '360px';
      await waitFrames();

      // 1. Collapse active row 1 to display: none (0px) and verify scrollHeight & zero gap.
      const row1Before = root.querySelector('.card[data-idx="1"]') as HTMLElement;
      const row1HeightBefore = row1Before.getBoundingClientRect().height;
      const scrollHeightBeforeCollapse = vp.scrollHeight;

      host.growIndex(1, 'none');
      await host.$whenRendered();
      await waitFrames();

      const scrollHeightCollapsed = vp.scrollHeight;
      const row0Rect = root.querySelector('.card[data-idx="0"]')!.getBoundingClientRect();
      const row2Rect = root.querySelector('.card[data-idx="2"]')!.getBoundingClientRect();
      const collapsedGap = Math.abs(row2Rect.top - row0Rect.bottom);

      // Expand row 1 back to 120px (lg).
      host.growIndex(1, 'lg');
      await host.$whenRendered();
      await waitFrames();
      const scrollHeightRestored = vp.scrollHeight;

      // 2. Responsive container width resize invalidates offscreen Fenwick heights.
      const copy = host.measuredItems.slice();
      copy[0] = { ...copy[0], size: 'wrap', label: 'ResponsiveWord '.repeat(35) };
      host.measuredItems = copy;
      await host.$whenRendered();
      await waitFrames();
      const wideRow0H = root.querySelector('.card[data-idx="0"]')!.getBoundingClientRect().height;

      // Scroll far down so row 0 is unmounted while its wide-layout height sits in the Fenwick tree.
      vp.scrollTop = 4000;
      await waitFrames();
      const row0MountedDown = root.querySelector('.card[data-idx="0"]') !== null;

      // Shrink container width while row 0 is offscreen; ResizeObserver invalidates offscreen heights.
      vp.style.width = '110px';
      await waitFrames();

      // Scroll back to top: row 0 must re-measure cleanly at narrow width (significantly taller).
      vp.scrollTop = 0;
      await waitFrames();
      const narrowRow0H = root.querySelector('.card[data-idx="0"]')!.getBoundingClientRect().height;
      const row0Bottom = root.querySelector('.card[data-idx="0"]')!.getBoundingClientRect().bottom;
      const row1Top = root.querySelector('.card[data-idx="1"]')!.getBoundingClientRect().top;

      return {
        row1HeightBefore,
        scrollHeightBeforeCollapse,
        scrollHeightCollapsed,
        collapsedGap,
        scrollHeightRestored,
        wideRow0H,
        row0MountedDown,
        narrowRow0H,
        narrowOverlap: Math.abs(row1Top - row0Bottom),
      };
    });

    expect(res.row1HeightBefore).toBeGreaterThan(20);
    expect(Math.abs((res.scrollHeightBeforeCollapse - res.scrollHeightCollapsed) - res.row1HeightBefore)).toBeLessThanOrEqual(2);
    expect(res.collapsedGap).toBeLessThanOrEqual(1);
    expect(Math.abs((res.scrollHeightRestored - res.scrollHeightCollapsed) - 120)).toBeLessThanOrEqual(2);
    expect(res.row0MountedDown).toBe(false);
    expect(res.narrowRow0H).toBeGreaterThan(res.wideRow0H + 40);
    expect(res.narrowOverlap).toBeLessThanOrEqual(1);
  });

  test('virtual-scroll-root="#id" and "window" refresh origin when preceding flow content resizes or toggles without scroll-time layout reads', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() =>
      (document.querySelector('test-virtual-table') as any)?.$ready === true
      && (document.querySelector('test-virtual-measured') as any)?.$ready === true,
    );

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-table') as HTMLElement;
      const root = host.shadowRoot as ShadowRoot;
      const scroller = root.getElementById('table-scroll') as HTMLElement;
      const tableBanner = root.querySelector('.table-banner') as HTMLElement;
      const table = root.querySelector('table') as HTMLElement;
      const banner = root.querySelector('.win-banner') as HTMLElement;
      const winList = root.querySelector('.win-list') as HTMLElement;
      const waitFrames = async () => {
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      };

      // 1a. With `overflow-anchor: none` on the shared fixed-height `#table-scroll` pane
      // (so scrollTop stays pinned at 1440 with zero browser scroll events), growing,
      // hiding, and inserting preceding flow content must still refresh origin and reconcile.
      scroller.style.overflowAnchor = 'none';
      scroller.scrollTop = 1440;
      await waitFrames();
      const idxBeforeGrow = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');

      tableBanner.style.height = '1400px';
      await waitFrames();
      const idxAfterGrow = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');
      const spacerAfterGrow = parseFloat((root.querySelector('tbody tr[data-wv-spacer="start"] > td') as HTMLElement).style.blockSize || '0');

      // Collapsing preceding sibling via display: none (0x0) must also refresh origin immediately.
      tableBanner.style.display = 'none';
      await waitFrames();
      const idxAfterCollapse = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');
      tableBanner.style.display = '';
      tableBanner.style.height = '';
      await waitFrames();

      // Dynamically inserting a new preceding sibling directly into `#table-scroll` (e.g. <if> banner).
      const dyn = document.createElement('div');
      dyn.style.height = '1400px';
      scroller.insertBefore(dyn, table);
      await waitFrames();
      const idxAfterInsert = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');
      dyn.remove();
      await waitFrames();
      const idxAfterRemove = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');

      // 1b. With default `overflow-anchor: auto`, Blink shifts scrollTop on banner growth;
      // fresh s.oy keeps tbody anchored on the same rows instead of overshooting into blank space.
      scroller.style.overflowAnchor = '';
      scroller.scrollTop = 1440;
      await waitFrames();
      const idxAnchoredBefore = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');
      tableBanner.style.height = '1400px';
      await waitFrames();
      const idxAnchoredAfter = Number(root.querySelector('tbody .trow')?.getAttribute('data-idx') ?? '-1');
      tableBanner.style.height = '';
      await waitFrames();

      // 2. Passive scrolling on outer `#table-scroll`, `window`, and upward passive scrolling on a
      // measured 1D list (`test-virtual-measured`) must perform 0 layout/style/scrollHeight reads.
      const measuredHost = document.querySelector('test-virtual-measured') as HTMLElement;
      const measuredVp = measuredHost.shadowRoot!.querySelector('.vp') as HTMLElement;
      // Prime measured heights along the upward scroll path before arming readback spies.
      for (let y = 0; y <= 900; y += 150) {
        measuredVp.scrollTop = y;
        await new Promise(r => requestAnimationFrame(r));
      }
      await waitFrames();

      const measuredStartTop = measuredVp.scrollTop;
      let rectCalls = 0;
      let styleCalls = 0;
      let scrollHeightCalls = 0;
      const origRect = Element.prototype.getBoundingClientRect;
      const origStyle = window.getComputedStyle;
      const shDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollHeight')!;
      Element.prototype.getBoundingClientRect = function (...args) { rectCalls++; return origRect.apply(this, args); };
      window.getComputedStyle = function (...args: Parameters<typeof origStyle>) { styleCalls++; return origStyle.apply(this, args); };
      Object.defineProperty(Element.prototype, 'scrollHeight', {
        configurable: true,
        get() { scrollHeightCalls++; return shDesc.get!.call(this); },
      });
      try {
        for (let i = 1; i <= 6; i++) {
          scroller.scrollTop = i * 360;
          await new Promise(r => requestAnimationFrame(r));
        }
        for (let i = 5; i >= 0; i--) {
          measuredVp.scrollTop = i * 150;
          await new Promise(r => requestAnimationFrame(r));
        }
        await waitFrames();
      } finally {
        Element.prototype.getBoundingClientRect = origRect;
        window.getComputedStyle = origStyle;
        Object.defineProperty(Element.prototype, 'scrollHeight', shDesc);
      }
      const measuredEndTop = measuredVp.scrollTop;

      // 3. `virtual-scroll-root="window"` refreshes origin when above-the-list banner resizes dynamically.
      const originBefore = winList.getBoundingClientRect().top + window.scrollY;
      window.scrollTo(0, originBefore);
      await waitFrames();

      banner.style.height = '640px';
      await waitFrames();

      const originAfter = winList.getBoundingClientRect().top + window.scrollY;
      window.scrollTo(0, originAfter + 25 * 40);
      await waitFrames();

      const row25 = root.querySelector('.wrow[data-idx="25"]') as HTMLElement | null;
      const row25Top = row25 ? row25.getBoundingClientRect().top : Number.NaN;
      const mountedCount = root.querySelectorAll('.wrow').length;
      return {
        idxBeforeGrow,
        idxAfterGrow,
        spacerAfterGrow,
        idxAfterCollapse,
        idxAfterInsert,
        idxAfterRemove,
        idxAnchoredBefore,
        idxAnchoredAfter,
        rectCalls,
        styleCalls,
        scrollHeightCalls,
        measuredStartTop,
        measuredEndTop,
        originDelta: originAfter - originBefore,
        hasRow25: row25 !== null,
        row25Top,
        mountedCount,
      };
    });

    expect(res.idxBeforeGrow).toBeGreaterThanOrEqual(20);
    expect(res.idxAfterGrow).toBe(0);
    expect(res.spacerAfterGrow).toBe(0);
    expect(res.idxAfterCollapse).toBeGreaterThanOrEqual(20);
    expect(res.idxAfterInsert).toBe(0);
    expect(res.idxAfterRemove).toBeGreaterThanOrEqual(20);
    expect(Math.abs(res.idxAnchoredAfter - res.idxAnchoredBefore)).toBeLessThanOrEqual(4);
    expect(res.measuredStartTop).toBeGreaterThanOrEqual(800);
    expect(res.measuredEndTop).toBe(0);
    expect(res.rectCalls).toBe(0);
    expect(res.styleCalls).toBe(0);
    expect(res.scrollHeightCalls).toBe(0);

    expect(res.originDelta).toBeGreaterThanOrEqual(595);
    expect(res.hasRow25).toBe(true);
    expect(Math.abs(res.row25Top)).toBeLessThanOrEqual(4);
    expect(res.mountedCount).toBeLessThan(80);
  });

  test('keep-alive hide/show, synchronous reparenting, and full disconnect/reconnect preserve measured heights and re-observe rows', async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (err) => errors.push(err.message));

    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-measured') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-measured') as any;
      const root = host.shadowRoot as ShadowRoot;
      const vp = root.querySelector('.vp') as HTMLElement;
      const parent = host.parentElement!;
      const waitFrames = async () => {
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      };

      vp.scrollTop = 600;
      await waitFrames();
      const scrollHeightInitial = vp.scrollHeight;
      const scrollTopInitial = vp.scrollTop;

      // 1. keep-alive display:none hide/show must NOT corrupt measured heights to 0px and restores scrollTop.
      host.style.display = 'none';
      await waitFrames();
      host.style.display = '';
      await waitFrames();
      const scrollHeightAfterHideShow = vp.scrollHeight;
      const scrollTopAfterHideShow = vp.scrollTop;

      // 2. Synchronous reparent (detach -> unobserve -> connectedCallback -> restore scroll & re-observe).
      host.remove();
      parent.appendChild(host);
      await waitFrames();
      const restoredScrollTop = vp.scrollTop;

      const cardAfterReparent = root.querySelector('.card') as HTMLElement;
      const reparentIdx = Number(cardAfterReparent.getAttribute('data-idx') ?? '-1');
      const hBefore1 = cardAfterReparent.getBoundingClientRect().height;
      const sBefore1 = vp.scrollHeight;
      const nextSize1 = hBefore1 >= 150 ? 'sm' : 'xl';
      const expectedDelta1 = (nextSize1 === 'sm' ? 32 : 180) - hBefore1;
      host.growIndex(reparentIdx, nextSize1);
      await host.$whenRendered();
      await waitFrames();
      const actualDelta1 = vp.scrollHeight - sBefore1;

      // 3. Full disconnect across frames ($destroy) followed by reconnect remounts cleanly and re-observes.
      host.remove();
      await waitFrames();
      parent.appendChild(host);
      await waitFrames();
      const vpRemounted = root.querySelector('.vp') as HTMLElement;
      const cardRemounted = root.querySelector('.card') as HTMLElement;
      const remountIdx = Number(cardRemounted.getAttribute('data-idx') ?? '-1');
      const hBefore2 = cardRemounted.getBoundingClientRect().height;
      const sBefore2 = vpRemounted.scrollHeight;
      const nextSize2 = hBefore2 >= 150 ? 'sm' : 'xl';
      const expectedDelta2 = (nextSize2 === 'sm' ? 32 : 180) - hBefore2;
      host.growIndex(remountIdx, nextSize2);
      await host.$whenRendered();
      await waitFrames();
      const actualDelta2 = vpRemounted.scrollHeight - sBefore2;

      return {
        scrollHeightInitial,
        scrollTopInitial,
        scrollHeightAfterHideShow,
        scrollTopAfterHideShow,
        restoredScrollTop,
        expectedDelta1,
        actualDelta1,
        expectedDelta2,
        actualDelta2,
      };
    });

    expect(errors).toEqual([]);
    expect(res.scrollTopInitial).toBeGreaterThanOrEqual(550);
    expect(Math.abs(res.scrollHeightAfterHideShow - res.scrollHeightInitial)).toBeLessThanOrEqual(2);
    expect(Math.abs(res.scrollTopAfterHideShow - res.scrollTopInitial)).toBeLessThanOrEqual(4);
    expect(Math.abs(res.restoredScrollTop - res.scrollTopInitial)).toBeLessThanOrEqual(4);
    expect(Math.abs(res.actualDelta1 - res.expectedDelta1)).toBeLessThanOrEqual(2);
    expect(Math.abs(res.actualDelta2 - res.expectedDelta2)).toBeLessThanOrEqual(2);
  });

  test.skip('omitting grid.js falls back cleanly to 1D item extent and navigation, and omitting rail.js clamps extent without slamming scrollTop on unreachable targets', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-grid') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const w = window as unknown as { __clearGridStrategy: () => void; __clearRailEngine: () => void };
      const waitFrames = async () => {
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      };

      // 1. Mount a fresh 2D grid component without grid.js registered: must fall back to 1D extent (300 * 40 = 12,000px).
      w.__clearGridStrategy();
      const gridHost = document.createElement('test-virtual-grid') as any;
      gridHost.gridCells = Array.from({ length: 300 }, (_, i) => ({ id: `g-${i}`, idx: i, label: `Cell ${i}` }));
      document.body.appendChild(gridHost);
      await gridHost.$whenRendered();
      await waitFrames();

      const gridVp = gridHost.shadowRoot!.querySelector('.flat-vp') as HTMLElement;
      const gridFallbackHeight = gridVp.scrollHeight;
      const jump295Ok = await gridHost.$scrollToIndex(295, { align: 'end', focus: true, target: 1 });
      await waitFrames();
      const cell295 = gridVp.querySelector('.fcell[data-idx="295"]') as HTMLElement | null;
      const cell295Focused = gridHost.shadowRoot!.activeElement === cell295;
      gridHost.remove();

      // 2. Mount a fresh >8M px sparse list without rail.js registered: reachable targets succeed; targets >= 8M px return false without mutating scrollTop.
      w.__clearRailEngine();
      const sparseHost = document.createElement('test-virtual-sparse') as any;
      sparseHost.sparseTotal = 10_000_000;
      sparseHost.loadSlice(0, 30);
      document.body.appendChild(sparseHost);
      await sparseHost.$whenRendered();
      await waitFrames();

      const sparseVp = sparseHost.shadowRoot!.querySelector('.vp') as HTMLElement;
      const clampedHeight = sparseVp.scrollHeight;
      const reachableOk = await sparseHost.$scrollToIndex(500, { align: 'start', focus: true });
      await waitFrames();
      const scrollTopAt500 = sparseVp.scrollTop;
      const row500 = sparseVp.querySelector('.srow[data-idx="500"]') as HTMLElement | null;
      const row500Focused = sparseHost.shadowRoot!.activeElement === row500;

      const unreachableOk = await sparseHost.$scrollToIndex(5_000_000, { align: 'start', focus: true });
      await waitFrames();
      const scrollTopAfterUnreachable = sparseVp.scrollTop;
      sparseHost.remove();

      return {
        gridFallbackHeight,
        jump295Ok,
        hasCell295: cell295 !== null,
        cell295Focused,
        clampedHeight,
        reachableOk,
        scrollTopAt500,
        hasRow500: row500 !== null,
        row500Focused,
        unreachableOk,
        scrollTopAfterUnreachable,
      };
    });

    // 300 items * 40px = 12,000px (NOT 15 grid rows * 40px = 600px).
    expect(res.gridFallbackHeight).toBe(12_000);
    expect(res.jump295Ok).toBe(true);
    expect(res.hasCell295).toBe(true);
    expect(res.cell295Focused).toBe(true);

    expect(res.clampedHeight).toBe(8_000_000);
    expect(res.reachableOk).toBe(true);
    expect(res.scrollTopAt500).toBe(20_000);
    expect(res.hasRow500).toBe(true);
    expect(res.row500Focused).toBe(true);
    expect(res.unreachableOk).toBe(false);
    expect(res.scrollTopAfterUnreachable).toBe(20_000);
  });

  test('below-the-fold deferred end-anchored list snapshots its virtualSeed before router cleanup and adopts tail SSR rows in place on activation', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-deferred-chat') as any;
      const root = host.shadowRoot as ShadowRoot;
      const vp = root.querySelector('.vp') as HTMLElement;
      const waitFrames = async () => {
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      };

      const deferredBeforeScroll = host.$deferredSSR === true;
      const ssrNodes = Array.from(root.querySelectorAll('.dmsg')) as HTMLElement[];
      const ssrFirstIdx = Number(ssrNodes[0]?.getAttribute('data-idx') ?? '-1');
      const ssrLastIdx = Number(ssrNodes[ssrNodes.length - 1]?.getAttribute('data-idx') ?? '-1');

      // Mirror WebUIRouter.start() clearing global SSR handoff state & virtualSeeds BEFORE activation.
      const w = window as unknown as { __webui?: Record<string, unknown> };
      const hadGlobalSeedsBeforeRouterDelete = Array.isArray(w.__webui?.virtualSeeds);
      if (w.__webui) {
        delete w.__webui.state;
        delete w.__webui.virtualSeeds;
      }

      // Scroll the below-the-fold deferred host into view so lazy hydration activates it.
      host.scrollIntoView({ block: 'center' });
      await new Promise<void>((resolve) => {
        const check = () => {
          if (host.$deferredSSR === false && host.$hydrated === true) resolve();
          else requestAnimationFrame(check);
        };
        check();
      });
      await waitFrames();

      const liveNodes = Array.from(root.querySelectorAll('.dmsg')) as HTMLElement[];
      const ssrNodeSet = new Set(ssrNodes);
      const adoptedInPlace = liveNodes.length > 0 && liveNodes.every((el) => ssrNodeSet.has(el));
      const liveIndices = liveNodes.map((el) => Number(el.getAttribute('data-idx') ?? '-1'));
      const liveTexts = liveNodes.map((el) => el.textContent?.trim() ?? '');
      const pinnedToBottom = Math.abs((vp.scrollHeight - vp.clientHeight) - vp.scrollTop) <= 4;

      // Scrolling up to the top must materialize row 0 cleanly (proving tail adoption didn't corrupt indices).
      vp.scrollTop = 0;
      await waitFrames();
      const row0 = root.querySelector('.dmsg[data-idx="0"]')?.textContent?.trim() ?? null;

      return {
        deferredBeforeScroll,
        hadGlobalSeedsBeforeRouterDelete,
        ssrCount: ssrNodes.length,
        ssrFirstIdx,
        ssrLastIdx,
        adoptedInPlace,
        firstLiveIdx: liveIndices[0],
        lastLiveIdx: liveIndices[liveIndices.length - 1],
        lastLiveText: liveTexts[liveTexts.length - 1],
        pinnedToBottom,
        row0,
      };
    });

    expect(res.deferredBeforeScroll).toBe(true);
    expect(res.hadGlobalSeedsBeforeRouterDelete).toBe(false);
    expect(res.ssrCount).toBe(40);
    expect(res.ssrFirstIdx).toBe(80);
    expect(res.ssrLastIdx).toBe(119);
    expect(res.adoptedInPlace).toBe(true);
    expect(res.firstLiveIdx).toBeGreaterThanOrEqual(80);
    expect(res.lastLiveIdx).toBe(119);
    expect(res.lastLiveText).toBe('Message 119');
    expect(res.pinnedToBottom).toBe(true);
    expect(res.row0).toBe('Message 0');
  });

  test('disposing a conditional 2D virtual grid restores pre-existing container inline styles and generated ARIA counts', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => document.querySelector('test-virtual-grid')?.shadowRoot?.querySelectorAll('.fcell').length! > 0);

    const res = await page.evaluate(async () => {
      const waitFrames = () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      const host = document.querySelector('test-virtual-grid') as HTMLElement & {
        showCondGrid: boolean;
        showCond1D: boolean;
        showCondAriaGrid: boolean;
      };
      const root = host.shadowRoot!;
      const flatBox = root.querySelector('.cond-grid-host') as HTMLElement;
      const ariaBox = root.querySelector('.cond-aria-grid-host') as HTMLElement;

      // Author pre-existing inline styles before mounting the conditional virtual grid.
      flatBox.style.display = 'flex';
      flatBox.style.paddingInlineStart = '12px';
      flatBox.style.gridTemplateColumns = '1fr 1fr';
      flatBox.style.height = '200px';
      flatBox.style.width = '350px';
      flatBox.style.overflow = 'auto';

      host.showCondGrid = true;
      host.showCond1D = true;
      host.showCondAriaGrid = true;
      await waitFrames();
      await waitFrames();

      // Disposing a sibling 1D virtual repeat sharing flatBox must not consume or restore
      // the active grid repeat's saved container styles.
      host.showCond1D = false;
      await waitFrames();
      await waitFrames();

      const activeFlat = {
        cells: root.querySelectorAll('.cgcell').length,
        hasListAttr: flatBox.hasAttribute('data-wv-list'),
        display: flatBox.style.display,
        cols: flatBox.style.gridTemplateColumns,
        rows: flatBox.style.gridTemplateRows,
      };
      const activeAria = {
        cells: root.querySelectorAll('.cagcell').length,
        hasListAttr: ariaBox.hasAttribute('data-wv-list'),
        rowCount: ariaBox.getAttribute('aria-rowcount'),
        colCount: ariaBox.getAttribute('aria-colcount'),
      };

      // Remove conditional branches — container must restore exact pre-existing inline styles and ARIA state.
      host.showCondGrid = false;
      host.showCondAriaGrid = false;
      await waitFrames();
      await waitFrames();

      const restoredFlat = {
        cells: root.querySelectorAll('.cgcell').length,
        hasListAttr: flatBox.hasAttribute('data-wv-list'),
        siblingPresent: Boolean(flatBox.querySelector('.cond-sibling')),
        display: flatBox.style.display,
        computedDisplay: getComputedStyle(flatBox).display,
        paddingInlineStart: flatBox.style.paddingInlineStart,
        paddingInlineEnd: flatBox.style.paddingInlineEnd,
        cols: flatBox.style.gridTemplateColumns,
        rows: flatBox.style.gridTemplateRows,
      };
      const restoredAria = {
        cells: root.querySelectorAll('.cagcell').length,
        hasListAttr: ariaBox.hasAttribute('data-wv-list'),
        rowCount: ariaBox.getAttribute('aria-rowcount'),
        colCount: ariaBox.getAttribute('aria-colcount'),
      };

      // Remounting takes a fresh snapshot and works cleanly again.
      host.showCondGrid = true;
      await waitFrames();
      await waitFrames();
      const remountedCells = root.querySelectorAll('.cgcell').length;
      const remountedListAttr = flatBox.hasAttribute('data-wv-list');

      return { activeFlat, activeAria, restoredFlat, restoredAria, remountedCells, remountedListAttr };
    });

    expect(res.activeFlat.cells).toBeGreaterThan(0);
    expect(res.activeFlat.hasListAttr).toBe(true);
    expect(res.activeFlat.display).toBe('grid');
    expect(res.activeFlat.cols).toContain('repeat(');
    expect(res.activeFlat.rows).toContain('40px');
    expect(res.activeAria.cells).toBeGreaterThan(0);
    expect(res.activeAria.hasListAttr).toBe(true);
    expect(res.activeAria.rowCount).toBe('200');
    expect(res.activeAria.colCount).toBe('20');

    expect(res.restoredFlat.cells).toBe(0);
    expect(res.restoredFlat.hasListAttr).toBe(false);
    expect(res.restoredFlat.siblingPresent).toBe(true);
    expect(res.restoredFlat.display).toBe('flex');
    expect(res.restoredFlat.computedDisplay).toBe('flex');
    expect(res.restoredFlat.paddingInlineStart).toBe('12px');
    expect(res.restoredFlat.paddingInlineEnd).toBe('');
    expect(res.restoredFlat.cols).toBe('1fr 1fr');
    expect(res.restoredFlat.rows).toBe('');
    expect(res.restoredAria.cells).toBe(0);
    expect(res.restoredAria.hasListAttr).toBe(false);
    expect(res.restoredAria.rowCount).toBeNull();
    expect(res.restoredAria.colCount).toBeNull();
    expect(res.remountedCells).toBeGreaterThan(0);
    expect(res.remountedListAttr).toBe(true);
  });

  test('VIRTUAL_BASE_CSS applies explicit data-wv-list/data-wv-table styles with zero :has() invalidations on unrelated Light DOM mounts', async ({ page }) => {
    const resp = await page.request.get('/virtualization/fixture.html');
    expect(resp.ok()).toBe(true);
    const ssrHtml = await resp.text();
    expect(ssrHtml).toContain('data-wv-list');
    expect(ssrHtml).toContain('data-wv-table');
    expect(ssrHtml).not.toContain(':has(>[data-wv-spacer])');
    expect(ssrHtml).not.toContain('table:has(>tbody>tr[data-wv-spacer])');

    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-table') as any)?.$ready === true);

    const styles = await page.evaluate(() => {
      const vp = document.querySelector('test-virtual-fixed')!.shadowRoot!.querySelector('.vp') as HTMLElement;
      const tableRoot = document.querySelector('test-virtual-table')!.shadowRoot!;
      const table = tableRoot.querySelector('table') as HTMLElement;
      const tbody = tableRoot.querySelector('tbody') as HTMLElement;
      return {
        vpHasList: vp.hasAttribute('data-wv-list'),
        vpOverflowAnchor: getComputedStyle(vp).overflowAnchor,
        tbodyHasList: tbody.hasAttribute('data-wv-list'),
        tbodyOverflowAnchor: getComputedStyle(tbody).overflowAnchor,
        tableHasTable: table.hasAttribute('data-wv-table'),
        tableLayout: getComputedStyle(table).tableLayout,
      };
    });
    expect(styles).toEqual({
      vpHasList: true,
      vpOverflowAnchor: 'none',
      tbodyHasList: true,
      tbodyOverflowAnchor: 'none',
      tableHasTable: true,
      tableLayout: 'fixed',
    });

    // Inject the real VIRTUAL_BASE_CSS <style> into document.head (Light DOM), then mount
    // 500 unrelated items in a sibling Light DOM container under CDP invalidationTracking.
    const cdp = await page.context().newCDPSession(page);
    const events: Array<{ name?: string; args?: { data?: { reason?: string } } }> = [];
    cdp.on('Tracing.dataCollected', (p) => { if (p.value) events.push(...p.value); });
    const done = new Promise<void>((resolve) => cdp.once('Tracing.tracingComplete', () => resolve()));

    await page.evaluate(() => {
      const ssrStyle = document.querySelector('test-virtual-fixed')!.shadowRoot!.querySelector('style[data-webui-resource="webui-virtual-ssr"]');
      const lightStyle = document.createElement('style');
      lightStyle.textContent = ssrStyle?.textContent ?? '';
      document.head.appendChild(lightStyle);
      const grid = document.createElement('div');
      grid.id = 'unrelated-light-grid';
      for (let d = 0; d < 25; d++) {
        const cell = document.createElement('div');
        cell.className = 'u-cell';
        grid.appendChild(cell);
      }
      document.body.appendChild(grid);
      grid.getBoundingClientRect();
    });

    await cdp.send('Tracing.start', {
      traceConfig: {
        includedCategories: ['devtools.timeline', 'disabled-by-default-devtools.timeline.invalidationTracking'],
        recordMode: 'recordAsMuchAsPossible',
      },
    });
    await page.evaluate(async () => {
      const cells = document.querySelectorAll('#unrelated-light-grid .u-cell');
      for (let i = 0; i < 500; i++) {
        const card = document.createElement('div');
        card.className = 'u-item';
        const span = document.createElement('span');
        span.textContent = `Item ${i}`;
        card.appendChild(span);
        cells[i % 25].appendChild(card);
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    });
    await cdp.send('Tracing.end');
    await done;

    const hasInvalidations = events.filter(
      (ev) => ev.name === 'StyleRecalcInvalidationTracking' && (ev.args?.data?.reason ?? '').includes(':has()'),
    ).length;
    expect(hasInvalidations).toBe(0);
  });

  test('interactive data updates skip synchronous scrollPos() forced reflow while preserving programmatic scrollTop and shrink clamping', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-grid') as any)?.$ready === true);

    // Add a sibling pane whose class toggle dirties document style and layout.
    await page.evaluate(async () => {
      const pane = document.createElement('div');
      pane.id = 'sibling-detail-pane';
      for (let i = 0; i < 200; i++) {
        const p = document.createElement('p');
        p.className = 'detail-row';
        p.textContent = `Detail ${i}`;
        pane.appendChild(p);
      }
      document.body.appendChild(pane);
      const st = document.createElement('style');
      st.textContent = '#sibling-detail-pane.active .detail-row { padding: 4px 8px; margin: 2px 0; }';
      document.head.appendChild(st);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    });

    const cdp = await page.context().newCDPSession(page);
    const events: Array<{ name?: string; ph?: string; ts?: number; args?: { data?: { message?: string } } }> = [];
    cdp.on('Tracing.dataCollected', (p) => { if (p.value) events.push(...p.value); });
    const done = new Promise<void>((resolve) => cdp.once('Tracing.tracingComplete', () => resolve()));

    await cdp.send('Tracing.start', {
      traceConfig: { includedCategories: ['devtools.timeline'], recordMode: 'recordAsMuchAsPossible' },
    });
    await page.evaluate(async () => {
      const fixed = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const grid = document.querySelector('test-virtual-grid') as any;
      const pane = document.getElementById('sibling-detail-pane')!;
      console.timeStamp('wv-sync-start');
      // Dirty sibling style/layout AND patch 1 item in both a 1D list and a 2D grid in the same turn.
      pane.classList.toggle('active');
      const nextFixed = fixed.fixedItems.slice();
      nextFixed[1] = { ...nextFixed[1], label: 'Clicked 1' };
      fixed.fixedItems = nextFixed;
      const nextGrid = grid.gridCells.slice();
      nextGrid[0] = { ...nextGrid[0], label: 'Clicked Cell 0' };
      grid.gridCells = nextGrid;
      // Flush microtasks ONLY (strictly before the browser's normal animation frame).
      await Promise.all([fixed.$whenRendered(), grid.$whenRendered()]);
      console.timeStamp('wv-sync-end');
    });
    await cdp.send('Tracing.end');
    await done;

    const startEv = events.find((ev) => ev.name === 'TimeStamp' && ev.args?.data?.message === 'wv-sync-start');
    const endEv = events.find((ev) => ev.name === 'TimeStamp' && ev.args?.data?.message === 'wv-sync-end');
    expect(startEv?.ts).toBeDefined();
    expect(endEv?.ts).toBeDefined();
    const tStart = startEv!.ts!;
    const tEnd = endEv!.ts!;
    expect(tEnd).toBeGreaterThanOrEqual(tStart);
    const inTurn = (ev: { ts?: number }) => typeof ev.ts === 'number' && ev.ts >= tStart && ev.ts <= tEnd;
    const syncLayouts = events.filter((ev) => ev.name === 'Layout' && ev.ph === 'X' && inTurn(ev)).length;
    const syncStyleRecalcs = events.filter((ev) => ev.name === 'UpdateLayoutTree' && ev.ph === 'X' && inTurn(ev)).length;
    expect(syncLayouts).toBe(0);
    expect(syncStyleRecalcs).toBe(0);

    // Verify programmatic scrollTop + data update reconciles accurately, and shrinking
    // a deeply scrolled list clamps cleanly without rendering an empty viewport.
    const edge = await page.evaluate(async () => {
      const fixed = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const vp = fixed.shadowRoot!.querySelector('.vp') as HTMLElement;
      const label1 = vp.querySelector('.row[data-idx="1"] .label')?.textContent?.trim();

      vp.scrollTop = 10_000;
      const updated = fixed.fixedItems.slice();
      updated[250] = { ...updated[250], label: 'At 250' };
      fixed.fixedItems = updated;
      await fixed.$whenRendered();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const label250 = vp.querySelector('.row[data-idx="250"] .label')?.textContent?.trim();

      // Shrink from 500 items down to 5 while scrolled at 10,000px.
      fixed.fixedItems = updated.slice(0, 5);
      await fixed.$whenRendered();
      const immediateCount = vp.querySelectorAll('.row').length;
      const immediateFirst = Number(vp.querySelector('.row')?.getAttribute('data-idx') ?? -1);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const settledCount = vp.querySelectorAll('.row').length;

      // Prepend 50 items while scrolled to the bottom of a 20-item list: spacers must
      // grow before writeTop so scrollTop does not clamp prematurely and blank the viewport.
      fixed.fixedItems = Array.from({ length: 20 }, (_, i) => ({ id: `b-${i}`, idx: i, label: `Base ${i}` }));
      await fixed.$whenRendered();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      vp.scrollTop = vp.scrollHeight;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const beforeTop = vp.scrollTop;
      const beforeFirstVis = Array.from(vp.querySelectorAll('.row')).find(
        (el) => el.getBoundingClientRect().top >= vp.getBoundingClientRect().top - 1,
      )?.getAttribute('data-idx');
      const prepended = Array.from({ length: 50 }, (_, i) => ({ id: `p-${i}`, idx: 1000 + i, label: `Pre ${i}` }));
      fixed.fixedItems = [...prepended, ...fixed.fixedItems];
      await fixed.$whenRendered();
      const prependTop = vp.scrollTop;
      const prependVisCount = Array.from(vp.querySelectorAll('.row')).filter((el) => {
        const r = el.getBoundingClientRect();
        const vr = vp.getBoundingClientRect();
        return r.bottom > vr.top && r.top < vr.bottom;
      }).length;
      const prependAnchorVis = Array.from(vp.querySelectorAll('.row')).find(
        (el) => el.getBoundingClientRect().top >= vp.getBoundingClientRect().top - 1,
      )?.getAttribute('data-idx');

      // Re-sort 100 rows while scrolled mid-list so the kept reading anchor moves into
      // the last viewport (t > maxPhys): writeTop must commit the clamped s.lt instead
      // of leaving scrollTop behind on a blank start spacer.
      const hundred = Array.from({ length: 100 }, (_, i) => ({ id: `r-${i}`, idx: i, label: `Row ${i}` }));
      fixed.fixedItems = hundred;
      await fixed.$whenRendered();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      vp.scrollTop = 2800; // index 70 (40px rows, 240px viewport -> maxPhys = 3760)
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      // Move indices 70..73 to the very end (indices 97..99 -> anchor shifts to 3880 > maxPhys 3760).
      const resorted = [
        ...hundred.slice(0, 70),
        ...hundred.slice(73),
        ...hundred.slice(70, 73),
      ];
      fixed.fixedItems = resorted;
      await fixed.$whenRendered();
      const resortScrollTop = vp.scrollTop;
      const resortMaxScroll = vp.scrollHeight - vp.clientHeight;
      const resortVisCount = Array.from(vp.querySelectorAll('.row')).filter((el) => {
        const r = el.getBoundingClientRect();
        const vr = vp.getBoundingClientRect();
        return r.bottom > vr.top && r.top < vr.bottom;
      }).length;
      // A follow-up in-place syncData must keep rendering visible rows (cached s.lt stays aligned).
      const followUp = resorted.slice();
      followUp[95] = { ...followUp[95], label: 'Updated 95' };
      fixed.fixedItems = followUp;
      await fixed.$whenRendered();
      const followUpVisCount = Array.from(vp.querySelectorAll('.row')).filter((el) => {
        const r = el.getBoundingClientRect();
        const vr = vp.getBoundingClientRect();
        return r.bottom > vr.top && r.top < vr.bottom;
      }).length;

      return {
        label1,
        label250,
        immediateCount,
        immediateFirst,
        settledCount,
        prependShifted: prependTop - beforeTop,
        prependVisCount,
        prependAnchorMatched: prependAnchorVis === beforeFirstVis,
        resortAtBottom: Math.abs(resortScrollTop - resortMaxScroll) <= 2,
        resortVisCount,
        followUpVisCount,
      };
    });
    expect(edge).toEqual({
      label1: 'Clicked 1',
      label250: 'At 250',
      immediateCount: 5,
      immediateFirst: 0,
      settledCount: 5,
      prependShifted: 2000,
      prependVisCount: expect.any(Number),
      prependAnchorMatched: true,
      resortAtBottom: true,
      resortVisCount: expect.any(Number),
      followUpVisCount: expect.any(Number),
    });
    expect(edge.prependVisCount).toBeGreaterThanOrEqual(5);
    expect(edge.resortVisCount).toBeGreaterThanOrEqual(5);
    expect(edge.followUpVisCount).toBeGreaterThanOrEqual(5);
  });

  test('virtual-ssr-count caps SSR DOM rows, preserves exact Frame-0 scrollHeight, and hydrates/scrolls cleanly', async ({ page }) => {
    const resp = await page.request.get('/virtualization/fixture.html');
    expect(resp.ok()).toBe(true);
    const ssrHtml = await resp.text();

    // 500 items @ 32px: default emits 40 rows, virtual-ssr-count="12" emits 12, virtual-ssr-count="0" emits 0.
    expect((ssrHtml.match(/class="pure-row"/g) ?? []).length).toBe(40);
    expect((ssrHtml.match(/class="capped-row"/g) ?? []).length).toBe(12);
    expect((ssrHtml.match(/class="zero-ssr-row"/g) ?? []).length).toBe(0);

    // Unrendered rows fold cleanly into bottomPx: (500 - 12) * 32 = 15616px and 500 * 32 = 16000px.
    expect(ssrHtml).toContain('block-size:15616px');
    expect(ssrHtml).toContain('block-size:16000px');
    expect(ssrHtml).toContain('"start":0,"count":12,"total":500,"topPx":0.0,"bottomPx":15616.0');
    expect(ssrHtml).toContain('"start":0,"count":0,"total":500,"topPx":0.0,"bottomPx":16000.0');

    // Capture pre-hydration DOM row reference and Frame-0 scrollHeight before client hydration runs.
    await page.addInitScript(() => {
      const capture = () => {
        if (document.readyState !== 'interactive') return;
        const host = document.querySelector('test-virtual-fixed') as (Element & { $ready?: boolean }) | null;
        const root = host?.shadowRoot;
        const cappedVp = root?.querySelector('.capped-vp') as HTMLElement | null;
        const zeroVp = root?.querySelector('.zero-ssr-vp') as HTMLElement | null;
        (window as unknown as Record<string, unknown>).__ssrCappedCapture = {
          beforeHydration: host?.$ready !== true,
          cappedRow0: cappedVp?.querySelector('.capped-row[data-idx="0"]') ?? null,
          cappedSsrCount: cappedVp?.querySelectorAll('.capped-row').length ?? -1,
          cappedSsrScrollHeight: cappedVp?.scrollHeight ?? -1,
          zeroSsrCount: zeroVp?.querySelectorAll('.zero-ssr-row').length ?? -1,
          zeroSsrScrollHeight: zeroVp?.scrollHeight ?? -1,
        };
      };
      document.addEventListener('readystatechange', capture);
    });

    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as any)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitFrames = () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      const host = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const root = host.shadowRoot!;
      const cappedVp = root.querySelector('.capped-vp') as HTMLElement;
      const zeroVp = root.querySelector('.zero-ssr-vp') as HTMLElement;
      const cap = (window as unknown as {
        __ssrCappedCapture?: {
          beforeHydration: boolean;
          cappedRow0: Element | null;
          cappedSsrCount: number;
          cappedSsrScrollHeight: number;
          zeroSsrCount: number;
          zeroSsrScrollHeight: number;
        };
      }).__ssrCappedCapture;

      await waitFrames();
      const hydratedCappedRow0 = cappedVp.querySelector('.capped-row[data-idx="0"]');
      const cappedPostScrollHeight = cappedVp.scrollHeight;
      const zeroPostScrollHeight = zeroVp.scrollHeight;
      const zeroHydratedCount = zeroVp.querySelectorAll('.zero-ssr-row').length;

      // Scroll both containers to mid-list and verify bounded ascending rows without jump.
      cappedVp.scrollTop = 8000;
      zeroVp.scrollTop = 9600;
      await waitFrames();

      const cappedIdxs = Array.from(cappedVp.querySelectorAll('.capped-row')).map((el) =>
        Number(el.getAttribute('data-idx')),
      );
      const zeroIdxs = Array.from(zeroVp.querySelectorAll('.zero-ssr-row')).map((el) =>
        Number(el.getAttribute('data-idx')),
      );

      // Programmatic jump via target element works on both capped lists.
      const jumpedCapped = await host.$scrollToKey('pure-400', { align: 'start', target: cappedVp });
      const jumpedZero = await host.$scrollToKey('pure-350', { align: 'start', target: zeroVp });
      await waitFrames();

      return {
        beforeHydration: cap?.beforeHydration === true,
        sameNode: cap?.cappedRow0 !== null && hydratedCappedRow0 === cap?.cappedRow0,
        cappedSsrCount: cap?.cappedSsrCount ?? -1,
        cappedSsrScrollHeight: cap?.cappedSsrScrollHeight ?? -1,
        cappedPostScrollHeight,
        zeroSsrCount: cap?.zeroSsrCount ?? -1,
        zeroSsrScrollHeight: cap?.zeroSsrScrollHeight ?? -1,
        zeroPostScrollHeight,
        zeroHydratedCount,
        cappedScrolledMin: cappedIdxs[0] ?? -1,
        cappedAscending: cappedIdxs.every((v, i) => i === 0 || v > cappedIdxs[i - 1]),
        zeroScrolledMin: zeroIdxs[0] ?? -1,
        zeroAscending: zeroIdxs.every((v, i) => i === 0 || v > zeroIdxs[i - 1]),
        jumpedCapped,
        hasCapped400: cappedVp.querySelector('.capped-row[data-idx="400"]') !== null,
        jumpedZero,
        hasZero350: zeroVp.querySelector('.zero-ssr-row[data-idx="350"]') !== null,
      };
    });

    expect(res.beforeHydration).toBe(true);
    expect(res.sameNode).toBe(true);
    expect(res.cappedSsrCount).toBe(12);
    expect(res.cappedSsrScrollHeight).toBe(16_000);
    expect(res.cappedPostScrollHeight).toBe(16_000);
    expect(res.zeroSsrCount).toBe(0);
    expect(res.zeroSsrScrollHeight).toBe(16_000);
    expect(res.zeroPostScrollHeight).toBe(16_000);
    expect(res.zeroHydratedCount).toBeGreaterThan(0);
    expect(res.zeroHydratedCount).toBeLessThan(35);
    expect(res.cappedScrolledMin).toBeGreaterThanOrEqual(240);
    expect(res.cappedAscending).toBe(true);
    expect(res.zeroScrolledMin).toBeGreaterThanOrEqual(290);
    expect(res.zeroAscending).toBe(true);
    expect(res.jumpedCapped).toBe(true);
    expect(res.hasCapped400).toBe(true);
    expect(res.jumpedZero).toBe(true);
    expect(res.hasZero350).toBe(true);
  });

  test('display:none hide -> re-show with preserved scrollTop clears stale s.sv so later scrollTop=0 + resize does not snap back', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-fixed') as { $hydrated?: boolean } | null)?.$hydrated === true);

    const out = await page.evaluate(async () => {
      const waitFrames = () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      const host = document.querySelector('test-virtual-fixed') as HTMLElement;
      const vp = host.shadowRoot!.querySelector('.vp') as HTMLElement;

      // 1. Scroll down to 240px.
      vp.scrollTop = 240;
      await waitFrames();
      const scrolledTop = vp.scrollTop;

      // 2. Hide container via display:none (simulates keep-alive <webui-route> switch).
      host.style.display = 'none';
      await waitFrames();

      // 3. Restore visibility; Chromium preserves scrollTop === 240 natively.
      host.style.display = '';
      await waitFrames();
      const afterRestoreTop = vp.scrollTop;

      // 4. Reset scrollTop to 0 and trigger a ResizeObserver callback on the scroll container.
      vp.scrollTop = 0;
      await waitFrames();
      vp.style.height = '260px';
      await waitFrames();
      const afterResizeTop = vp.scrollTop;

      // 5. Verify hide -> scrollTop reset to 0 while hidden -> re-show STILL restores saved offset.
      vp.scrollTop = 320;
      await waitFrames();
      host.style.display = 'none';
      await waitFrames();
      vp.scrollTop = 0;
      await waitFrames();
      host.style.display = '';
      await waitFrames();
      const restoredAfterReset = vp.scrollTop;

      return { scrolledTop, afterRestoreTop, afterResizeTop, restoredAfterReset };
    });

    expect(out.scrolledTop).toBe(240);
    expect(out.afterRestoreTop).toBe(240);
    expect(out.afterResizeTop).toBe(0);
    expect(out.restoredAfterReset).toBe(320);
  });

  test('sparse measured list settles at bottom and mid-list without transient spacer clamp when rows differ from estimate', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sparse') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const inspect = (vp: HTMLElement, lastIdx: number) => {
        const vr = vp.getBoundingClientRect();
        const rows = Array.from(vp.querySelectorAll('.msrow'));
        const vis = rows
          .filter((el) => {
            const r = el.getBoundingClientRect();
            return r.bottom > vr.top + 0.5 && r.top < vr.bottom - 0.5;
          })
          .map((el) => Number(el.getAttribute('data-idx')));
        return {
          scrollTop: vp.scrollTop,
          scrollHeight: vp.scrollHeight,
          gap: Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100,
          firstVis: vis[0] ?? -1,
          lastVis: vis[vis.length - 1] ?? -1,
          lastVisible: vis.includes(lastIdx),
        };
      };

      const host = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const vp = host.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      await waitSettled();

      // Instrument scrollTo to verify no scroll correction runs while DOM rows are collapsed to 0
      // or before spacers reflect the full sparse extent.
      const collapsedScrollWrites: number[] = [];
      let checkAsyncExtent = false;
      const origScrollTo = vp.scrollTo.bind(vp);
      vp.scrollTo = ((arg: ScrollToOptions | number) => {
        if (vp.querySelectorAll('.msrow').length === 0) {
          if (!checkAsyncExtent || vp.scrollHeight < 500 * 32) {
            collapsedScrollWrites.push(vp.scrollHeight);
          }
        }
        return origScrollTo(arg as ScrollToOptions);
      }) as typeof vp.scrollTo;

      // 1. Shorter rows (26px vs 32px estimate): jump directly to bottom.
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      const shortBottom = inspect(vp, 50);

      // 2. Mid-list jump (scrollTop = 900) from top must land near row 31, not clamp back to 638.
      vp.scrollTop = 0;
      await waitSettled();
      vp.scrollTop = 900;
      await waitSettled();
      const shortMid = inspect(vp, 50);

      // 3. Matching 32px control: jump directly to bottom.
      vp.scrollTop = 0;
      host.measuredMode = 'match';
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      const matchBottom = inspect(vp, 50);

      // 4. Taller rows (48px vs 32px estimate): direct jump in virtual-anchor="start" preserves
      // top-visible reading anchor (~row 41) without the 736px sparse clamp regression.
      vp.scrollTop = 0;
      host.measuredMode = 'tall';
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      const tallJump = inspect(vp, 50);

      // 5. Real async server-windowed sparse list (500 rows, 40-row async slice, 26px rows).
      vp.scrollTop = 0;
      checkAsyncExtent = true;
      host.measuredMode = 'short';
      host.asyncMeasuredSlice = true;
      host.measuredSparseTotal = 500;
      host.loadMeasuredSlice(0, 40);
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await new Promise((r) => setTimeout(r, 120));
      await waitSettled();
      const asyncBottom = inspect(vp, 499);

      return { collapsedScrollWrites, shortBottom, shortMid, matchBottom, tallJump, asyncBottom };
    });

    expect(res.collapsedScrollWrites).toEqual([]);
    expect(res.shortBottom.gap).toBeLessThanOrEqual(1);
    expect(res.shortBottom.lastVisible).toBe(true);
    expect(res.shortMid.firstVis).toBeGreaterThanOrEqual(30);
    expect(res.shortMid.firstVis).toBeLessThanOrEqual(32);
    expect(res.matchBottom.gap).toBeLessThanOrEqual(1);
    expect(res.matchBottom.lastVisible).toBe(true);
    expect(res.tallJump.firstVis).toBeGreaterThanOrEqual(40);
    expect(res.asyncBottom.gap).toBeLessThanOrEqual(1);
    expect(res.asyncBottom.lastVisible).toBe(true);

    // 6. Native keyboard End jump on sparse 26px list also settles at the bottom.
    await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const vp = host.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      host.asyncMeasuredSlice = false;
      host.measuredMode = 'short';
      host.measuredSparseTotal = 51;
      host.loadMeasuredSlice(0, 51);
      await host.$whenRendered();
      vp.scrollTop = 0;
      for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      vp.focus();
    });
    await page.keyboard.press('End');
    const endKey = await page.evaluate(async () => {
      const host = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const vp = host.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      for (let i = 0; i < 8; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      const vr = vp.getBoundingClientRect();
      const row50 = vp.querySelector('.msrow[data-idx="50"]');
      const r50 = row50?.getBoundingClientRect();
      return {
        gap: Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100,
        lastVisible: !!r50 && r50.bottom > vr.top + 0.5 && r50.top < vr.bottom - 0.5,
      };
    });
    expect(endKey.gap).toBeLessThanOrEqual(1);
    expect(endKey.lastVisible).toBe(true);
  });

  test('resident measured list stays at bottom on shorter rows, extreme ratios, and dynamic above-anchor shrink without double-subtracting browser clamp', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-measured') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 8; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const mkRows = (n: number, size: string) =>
        Array.from({ length: n }, (_, i) => ({ id: `c-${size}-${i}`, idx: i, size, label: `Compact ${i}` }));
      const inspect = (vp: HTMLElement, lastIdx: number) => {
        const vr = vp.getBoundingClientRect();
        const row = vp.querySelector(`.crow[data-idx="${lastIdx}"]`);
        const r = row?.getBoundingClientRect();
        return {
          scrollTop: vp.scrollTop,
          scrollHeight: vp.scrollHeight,
          gap: Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100,
          lastVisible: !!r && r.bottom > vr.top + 0.5 && r.top < vr.bottom - 0.5,
        };
      };

      const host = document.querySelector('test-virtual-measured') as TestVirtualMeasured;
      const vp = host.shadowRoot!.querySelector('.vp-compact') as HTMLElement;

      // 1. 51 resident rows at 26px vs 32px estimate: jump to bottom must settle at 0px gap.
      host.compactRows = mkRows(51, 'short');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      const shortBottom = inspect(vp, 50);

      // 2. Extreme estimate-to-actual ratio (32px estimate vs 10px actual): converges monotonically to bottom.
      vp.scrollTop = 0;
      host.compactRows = mkRows(100, 'tiny');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      const tinyBottom = inspect(vp, 99);

      // 3. Dynamic shrink of an already-measured row strictly above anchor while at bottom (180px -> 32px).
      vp.scrollTop = 0;
      host.compactRows = mkRows(51, 'match');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      host.setCompactSize(36, 'xl');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      host.setCompactSize(36, 'match');
      await host.$whenRendered();
      await waitSettled();
      const afterShrink = inspect(vp, 50);

      // 4. Existing measured row 35 shrinks (180px -> 32px) with forced synchronous layout before
      // ResizeObserver delivery: must preserve pre-clamp s.lt and stay at 0px gap.
      host.setCompactSize(35, 'xl');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      host.setCompactSize(35, 'match');
      await host.$whenRendered();
      void vp.offsetHeight;
      void vp.scrollTop;
      await waitSettled();
      const afterForcedLayoutShrink = inspect(vp, 50);

      // 5. Deliberate upward scroll (1460 -> 1360) followed in a later callback of the same frame
      // by shrinking row 35 (180px -> 32px) must preserve the 1360 reading position (settling at 1212),
      // not mistake the deliberate scroll for a bottom clamp at 1312.
      host.setCompactSize(35, 'xl');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      await new Promise<void>((resolve) => {
        vp.addEventListener('scroll', () => {
          requestAnimationFrame(() => {
            host.setCompactSize(35, 'match');
            resolve();
          });
        }, { once: true });
        vp.scrollTop = 1360;
      });
      await host.$whenRendered();
      await waitSettled();
      const deliberateUpThenShrinkTop = Math.round(vp.scrollTop);

      // 5b. Deliberate upward scroll (1460 -> 1360) followed by a direct CSS/inline-style shrink
      // of row 35 (180px -> 32px, without syncData) must also preserve reading position at 1212.
      host.setCompactSize(35, 'xl');
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = vp.scrollHeight;
      await waitSettled();
      await new Promise<void>((resolve) => {
        vp.addEventListener('scroll', () => {
          requestAnimationFrame(() => {
            const row35 = vp.querySelector('.crow[data-idx="35"]') as HTMLElement | null;
            if (row35) row35.style.height = '32px';
            resolve();
          });
        }, { once: true });
        vp.scrollTop = 1360;
      });
      await waitSettled();
      const deliberateUpThenCssShrinkTop = Math.round(vp.scrollTop);
      const row35Reset = vp.querySelector('.crow[data-idx="35"]') as HTMLElement | null;
      if (row35Reset) row35Reset.style.height = '';

      return {
        shortBottom,
        tinyBottom,
        afterShrink,
        afterForcedLayoutShrink,
        deliberateUpThenShrinkTop,
        deliberateUpThenCssShrinkTop,
      };
    });

    expect(res.shortBottom.gap).toBeLessThanOrEqual(1);
    expect(res.shortBottom.lastVisible).toBe(true);
    expect(res.tinyBottom.gap).toBeLessThanOrEqual(1);
    expect(res.tinyBottom.lastVisible).toBe(true);
    expect(res.afterShrink.gap).toBeLessThanOrEqual(1);
    expect(res.afterShrink.lastVisible).toBe(true);
    expect(res.afterForcedLayoutShrink.gap).toBeLessThanOrEqual(1);
    expect(res.afterForcedLayoutShrink.lastVisible).toBe(true);
    expect(Math.abs(res.deliberateUpThenShrinkTop - 1212)).toBeLessThanOrEqual(2);
    expect(Math.abs(res.deliberateUpThenCssShrinkTop - 1212)).toBeLessThanOrEqual(2);
  });

  test('$scrollToIndex aligns to end after measurement settles for both shorter and taller rows in sparse and resident modes', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sparse') as { $ready?: boolean } | null)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-measured') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const checkRow = (vp: HTMLElement, sel: string) => {
        const vr = vp.getBoundingClientRect();
        const r = vp.querySelector(sel)?.getBoundingClientRect();
        return {
          gap: Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100,
          visible: !!r && r.top >= vr.top - 1 && r.bottom <= vr.bottom + 1,
        };
      };

      const sparse = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const svp = sparse.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      await waitSettled();

      // Sparse 26px -> $scrollToIndex(50, { align: 'end', target: 1 })
      const okSparseShort = await sparse.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const sparseShort = checkRow(svp, '.msrow[data-idx="50"]');

      // Sparse 48px -> $scrollToIndex(50, { align: 'end', target: 1 })
      svp.scrollTop = 0;
      sparse.measuredMode = 'tall';
      await sparse.$whenRendered();
      await waitSettled();
      const okSparseTall = await sparse.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const sparseTall = checkRow(svp, '.msrow[data-idx="50"]');

      const measured = document.querySelector('test-virtual-measured') as TestVirtualMeasured;
      const mvp = measured.shadowRoot!.querySelector('.vp-compact') as HTMLElement;

      // Resident 26px -> $scrollToIndex(50, { align: 'end', target: 1 })
      measured.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `rs-${i}`, idx: i, size: 'short', label: `R ${i}` }));
      await measured.$whenRendered();
      await waitSettled();
      const okResShort = await measured.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const resShort = checkRow(mvp, '.crow[data-idx="50"]');

      // Resident 48px -> $scrollToIndex(50, { align: 'end', target: 1 })
      mvp.scrollTop = 0;
      measured.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `rt-${i}`, idx: i, size: 'tall', label: `T ${i}` }));
      await measured.$whenRendered();
      await waitSettled();
      const okResTall = await measured.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const resTall = checkRow(mvp, '.crow[data-idx="50"]');

      return { okSparseShort, sparseShort, okSparseTall, sparseTall, okResShort, resShort, okResTall, resTall };
    });

    expect(res.okSparseShort).toBe(true);
    expect(res.sparseShort.gap).toBeLessThanOrEqual(1);
    expect(res.sparseShort.visible).toBe(true);
    expect(res.okSparseTall).toBe(true);
    expect(res.sparseTall.gap).toBeLessThanOrEqual(1);
    expect(res.sparseTall.visible).toBe(true);
    expect(res.okResShort).toBe(true);
    expect(res.resShort.gap).toBeLessThanOrEqual(1);
    expect(res.resShort.visible).toBe(true);
    expect(res.okResTall).toBe(true);
    expect(res.resTall.gap).toBeLessThanOrEqual(1);
    expect(res.resTall.visible).toBe(true);
  });

  test('bottom-anchored measured list stays pinned on initial mount when rows are shorter than estimated and honors same-turn scroll override', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-chat') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const host = document.querySelector('test-virtual-chat') as TestVirtualChat;
      const vp = host.shadowRoot!.querySelector('.vp-short') as HTMLElement;
      await waitSettled();

      const gapOf = () => Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100;
      const vis = (idx: number) => {
        const vr = vp.getBoundingClientRect();
        const r = vp.querySelector(`.smsg[data-idx="${idx}"]`)?.getBoundingClientRect();
        return !!r && r.bottom > vr.top + 0.5 && r.top < vr.bottom - 0.5;
      };

      const initialGap = gapOf();
      const initialLastVisible = vis(50);

      // Appending while pinned must auto-follow to the new last message (proves s.pi was not falsely cleared).
      host.appendShortMessage('New bottom message');
      await host.$whenRendered();
      await waitSettled();
      const afterAppendGap = gapOf();
      const afterAppendLastVisible = vis(51);

      // Non-scrolling keydowns (Shift, typing 'a', plain Space, Shift+Space on a button,
      // ArrowUp/Home inside an input) and downward wheel (deltaY > 0) at the bottom must not
      // mark upward scroll input, so an immediate (0ms) forced-layout row shrink preserves
      // the end pin and auto-follows the next append.
      const rowToShrink = vp.querySelector('.smsg[data-idx="46"]') as HTMLElement | null;
      if (rowToShrink) {
        rowToShrink.style.height = '180px';
        await waitSettled();
        const btn = document.createElement('button');
        const inp = document.createElement('input');
        rowToShrink.append(btn, inp);
        vp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Shift', bubbles: true }));
        vp.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
        vp.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
        btn.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', shiftKey: true, bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true }));
        vp.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, bubbles: true }));
        btn.remove();
        inp.remove();
        rowToShrink.style.height = '26px';
        void vp.offsetHeight;
        void vp.scrollTop;
        await waitSettled();
      }
      host.appendShortMessage('After shrink while pinned');
      await host.$whenRendered();
      await waitSettled();
      const afterShrinkAppendGap = gapOf();
      const afterShrinkAppendLastVisible = vis(52);
      if (rowToShrink) rowToShrink.style.height = '';

      // Same-turn script scrollTop override immediately after append must detach auto-follow
      // instead of being swallowed or snapped back to the bottom.
      host.appendShortMessage('Another message');
      await host.$whenRendered();
      vp.scrollTop = 200;
      await waitSettled();
      const afterOverrideTop = vp.scrollTop;
      const row6Visible = vis(6);

      // Subsequent append while detached must keep the viewport stationary (not snap to bottom).
      host.appendShortMessage('Detached append');
      await host.$whenRendered();
      await waitSettled();
      const afterDetachedAppendTop = vp.scrollTop;

      // Vertical scroll override while an end-anchored $scrollToIndex(last) is awaiting
      // $whenRendered() must clear the end pin so a same-turn append does not snap back to bottom.
      const jumpP = host.$scrollToIndex(host.shortChatMessages.length - 1, { target: vp, behavior: 'instant' });
      vp.scrollTop = 0;
      host.appendShortMessage('Same-turn append after cancelled jump');
      const cancelledJumpOk = await jumpP;
      await host.$whenRendered();
      await waitSettled();
      const afterCancelledJumpTop = vp.scrollTop;

      return {
        initialGap,
        initialLastVisible,
        afterAppendGap,
        afterAppendLastVisible,
        afterShrinkAppendGap,
        afterShrinkAppendLastVisible,
        afterOverrideTop,
        row6Visible,
        afterDetachedAppendTop,
        cancelledJumpOk,
        afterCancelledJumpTop,
      };
    });

    expect(res.initialGap).toBeLessThanOrEqual(1);
    expect(res.initialLastVisible).toBe(true);
    expect(res.afterAppendGap).toBeLessThanOrEqual(1);
    expect(res.afterAppendLastVisible).toBe(true);
    expect(res.afterShrinkAppendGap).toBeLessThanOrEqual(1);
    expect(res.afterShrinkAppendLastVisible).toBe(true);
    expect(res.afterOverrideTop).toBeLessThan(300);
    expect(res.row6Visible).toBe(true);
    expect(Math.abs(res.afterDetachedAppendTop - res.afterOverrideTop)).toBeLessThanOrEqual(1);
    expect(res.cancelledJumpOk).toBe(false);
    expect(res.afterCancelledJumpTop).toBeLessThanOrEqual(1);
  });

  test('bulk-appending more rows than overscan to pinned fixed end-anchored list renders newly appended bottom rows', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-chat') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const host = document.querySelector('test-virtual-chat') as TestVirtualChat;
      const vp = host.shadowRoot!.querySelector('.vp-fixed') as HTMLElement;

      host.appendFixedBatch(40);
      await host.$whenRendered();
      await waitSettled();

      // Append 10 rows at once (> default overscan of 2): all trailing rows must mount visibly.
      host.appendFixedBatch(10);
      await host.$whenRendered();
      await waitSettled();

      const vr = vp.getBoundingClientRect();
      const vis = Array.from(vp.querySelectorAll('.fmsg'))
        .filter((el) => {
          const r = el.getBoundingClientRect();
          return r.bottom > vr.top + 0.5 && r.top < vr.bottom - 0.5;
        })
        .map((el) => Number(el.getAttribute('data-idx')));

      return {
        gap: Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100,
        visCount: vis.length,
        lastVisible: vis.includes(49),
      };
    });

    expect(res.gap).toBeLessThanOrEqual(1);
    expect(res.visCount).toBeGreaterThanOrEqual(7);
    expect(res.lastVisible).toBe(true);
  });

  test('railed sparse measured list preserves bounded rail origin on ordinary prune corrections', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-sparse') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const host = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const vp = host.shadowRoot!.querySelector('.vp-measured') as HTMLElement;

      // 500,000 rows * 32px estimate = 16,000,000px (> 8M px rail), with 26px measured rows.
      host.measuredMode = 'short';
      host.asyncMeasuredSlice = false;
      host.measuredSparseTotal = 500_000;
      host.loadMeasuredSlice(199_980, 80);
      await host.$whenRendered();
      await waitSettled();

      // Establish mid-rail origin (2.4M) via jump to index 200,000 (6.4M logical -> 4.0M physical),
      // then move physical position to 5.2M (logical 7.6M, index 237,500) under wheel scrolling
      // so origin stays 2.4M inside the [1M, 7M] guard band.
      await host.$scrollToIndex(200_000, { align: 'start', behavior: 'instant', target: 1 });
      await waitSettled();
      host.loadMeasuredSlice(237_480, 120);
      await host.$whenRendered();
      vp.dispatchEvent(new WheelEvent('wheel', { deltaY: 100, bubbles: true, cancelable: true }));
      vp.scrollTop = 5_200_000;
      await waitSettled();
      const beforeTop = vp.scrollTop;

      // Scroll forward by 500px (< 2 * vh = 640px) so measured rows exit and prune (pd > 0).
      // An ordinary prune inside the guard band must keep physical scroll near ~5.2M, not 4M.
      vp.scrollTop = beforeTop + 500;
      await waitSettled();
      const afterTop = vp.scrollTop;

      return { beforeTop, afterTop, delta: Math.abs(afterTop - (beforeTop + 500)) };
    });

    // Must stay near ~5.2M (not recentered back toward 4,000,000px!).
    expect(res.beforeTop).toBeGreaterThan(5_000_000);
    expect(res.afterTop).toBeGreaterThan(5_000_000);
    expect(res.delta).toBeLessThan(200);
  });

  test('$scrollToIndex handles same-key row height growth, extreme short rows, and disconnect/input cancellation', async ({ page }) => {
    await page.goto('/virtualization/fixture.html');
    await page.waitForFunction(() => (document.querySelector('test-virtual-measured') as { $ready?: boolean } | null)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-sparse') as { $ready?: boolean } | null)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-table') as { $ready?: boolean } | null)?.$ready === true);
    await page.waitForFunction(() => (document.querySelector('test-virtual-grid') as { $ready?: boolean } | null)?.$ready === true);

    const res = await page.evaluate(async () => {
      const waitSettled = async () => {
        for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      };
      const host = document.querySelector('test-virtual-measured') as TestVirtualMeasured;
      const vp = host.shadowRoot!.querySelector('.vp-compact') as HTMLElement;

      // 1. Same-key height update on already-mounted last row (26px -> 48px) immediately before $scrollToIndex.
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `sk-${i}`, idx: i, size: 'short', label: `SK ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      await host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();

      host.setCompactSize(50, 'tall');
      await host.$whenRendered();
      const okSameKey = await host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const vr1 = vp.getBoundingClientRect();
      const r50 = vp.querySelector('.crow[data-idx="50"]')?.getBoundingClientRect();
      const sameKeyGap = Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100;
      const sameKeyVisible = !!r50 && r50.top >= vr1.top - 1 && r50.bottom <= vr1.bottom + 1;

      // 2. Extreme short rows (10px vs 32px estimate) converge to aligned bottom in $scrollToIndex.
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 100 }, (_, i) => ({ id: `ex-${i}`, idx: i, size: 'tiny', label: `EX ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      const okExtreme = await host.$scrollToIndex(99, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const vr2 = vp.getBoundingClientRect();
      const r99 = vp.querySelector('.crow[data-idx="99"]')?.getBoundingClientRect();
      const extremeGap = Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100;
      const extremeVisible = !!r99 && r99.top >= vr2.top - 1 && r99.bottom <= vr2.bottom + 1;

      // 3. Disconnect + reconnect while a sparse measured jump is awaiting data invalidates the old continuation.
      const sparse = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const parent = sparse.parentElement!;
      const nextSib = sparse.nextSibling;
      sparse.asyncMeasuredSlice = false;
      sparse.measuredSparseTotal = 500;
      sparse.loadMeasuredSlice(0, 30);
      await sparse.$whenRendered();
      await waitSettled();

      const pendingJump = sparse.$scrollToIndex(450, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      await Promise.resolve();
      sparse.remove();
      parent.insertBefore(sparse, nextSib);
      sparse.loadMeasuredSlice(430, 50);
      await sparse.$whenRendered();
      const disconnectOk = await pendingJump;

      // 4. User wheel interruption while awaiting sparse jump data cancels without scrolling back or focusing.
      sparse.loadMeasuredSlice(0, 30);
      await sparse.$whenRendered();
      await waitSettled();
      const svp = sparse.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      const wheelJump = sparse.$scrollToIndex(460, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      await Promise.resolve();
      svp.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true, cancelable: true }));
      sparse.loadMeasuredSlice(440, 40);
      await sparse.$whenRendered();
      const wheelCancelOk = await wheelJump;

      // 5. Viewport height increase immediately after a programmatic write still reconciles newly exposed rows.
      const fixed = document.querySelector('test-virtual-fixed') as TestVirtualFixed;
      const fvp = fixed.shadowRoot!.querySelector('.vp') as HTMLElement;
      fvp.scrollTop = 0;
      await waitSettled();
      await fixed.$scrollToIndex(0, { align: 'start', behavior: 'instant' });
      const beforeResizeCount = fvp.querySelectorAll('.row').length;
      fvp.style.height = '600px';
      await waitSettled();
      const afterResizeCount = fvp.querySelectorAll('.row').length;
      fvp.style.height = '';

      // 6. Concurrent horizontal scroll on a 2D grid during a bottom-clamped vertical write mounts new columns.
      const grid = document.querySelector('test-virtual-grid') as HTMLElement & { $scrollToIndex: TestVirtualMeasured['$scrollToIndex'] };
      const gvp = grid.shadowRoot!.querySelector('.vp') as HTMLElement;
      await grid.$scrollToIndex(3999, { align: 'end', behavior: 'instant' });
      gvp.scrollLeft = 1000;
      await waitSettled();
      const gridFirstCol = Number(gvp.querySelector('[role="row"] .gcell')?.getAttribute('aria-colindex') ?? 0);

      // 7. Scroll-plus-slice ordering: setting scrollTop and delivering the slice before the native scroll
      // event must cancel the pending sparse jump instead of overwriting s.lt and jumping back.
      sparse.asyncMeasuredSlice = false;
      sparse.measuredSparseTotal = 500;
      sparse.loadMeasuredSlice(0, 30);
      await sparse.$whenRendered();
      await waitSettled();
      const overrideJump = sparse.$scrollToIndex(460, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      svp.scrollTop = 0;
      sparse.loadMeasuredSlice(440, 40);
      await sparse.$whenRendered();
      const scrollPlusSliceOk = await overrideJump;
      await waitSettled();
      const scrollPlusSliceTop = svp.scrollTop;

      // 8. Fractional same-key growth (26px -> 26.25px across 16 trailing rows) before $scrollToIndex.
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `fr-${i}`, idx: i, size: 'short', label: `FR ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      await host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      host.compactRows = host.compactRows.map((r, i) => (i >= 35 ? { ...r, size: 'frac' } : r));
      await host.$whenRendered();
      const okFrac = await host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const fracGap = Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100;

      // 9. Same-turn growth of overscanned row above anchor followed immediately by align: 'nearest'.
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `nr-${i}`, idx: i, size: 'match', label: `NR ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      vp.scrollTop = 10 * 32;
      await waitSettled();
      const vrBeforeNearest = vp.getBoundingClientRect();
      const row10BeforeTop = vp.querySelector('.crow[data-idx="10"]')!.getBoundingClientRect().top - vrBeforeNearest.top;
      host.setCompactSize(8, 'xl');
      await host.$whenRendered();
      const okNearest = await host.$scrollToIndex(10, { align: 'nearest', behavior: 'instant', target: 1 });
      await waitSettled();
      const row10AfterTop = vp.querySelector('.crow[data-idx="10"]')!.getBoundingClientRect().top - vrBeforeNearest.top;
      const nearestDrift = Math.abs(row10AfterTop - row10BeforeTop);

      // 10. Transformed rows (40px height with transform: scaleY(0.99)) keep exact untransformed border-box
      // alignment (40px, not 39.6px) across $scrollToIndex(50, { align: 'end' }).
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `sc-${i}`, idx: i, size: 'scaled', label: `SC ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      const okScaled = await host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const scaledGap = Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100;

      // 11. Oversized row (600px in a 320px viewport) settles stably with align: 'nearest' and transfers focus.
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 40 }, (_, i) => ({
        id: `ov-${i}`,
        idx: i,
        size: i === 20 ? 'huge' : 'match',
        label: `OV ${i}`,
      }));
      await host.$whenRendered();
      await waitSettled();
      const okOversized = await host.$scrollToIndex(20, { align: 'nearest', behavior: 'instant', focus: true, target: 1 });
      await waitSettled();
      const oversizedFocused = host.shadowRoot!.activeElement === vp.querySelector('.crow[data-idx="20"]');

      // 11b. 1,000 resident 1px rows with 32px estimate (320px viewport, overscan 6) require >8 passes
      // to discover all rows; refinement continues while making progress and focuses row 999.
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 1000 }, (_, i) => ({ id: `p1-${i}`, idx: i, size: 'px1', label: '' }));
      await host.$whenRendered();
      await waitSettled();
      const okPx1 = await host.$scrollToIndex(999, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      await waitSettled();
      const px1Gap = Math.round((vp.scrollHeight - vp.clientHeight - vp.scrollTop) * 100) / 100;
      const px1Focused = host.shadowRoot!.activeElement === vp.querySelector('.crow[data-idx="999"]');

      // 11c. Script changes scrollTop while a non-smooth jump awaits $whenRendered() and a row
      // ResizeObserver fires before the native scroll event: RO must cancel the jump without overwriting s.lt.
      vp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `ro-${i}`, idx: i, size: 'match', label: `RO ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      let releaseRender!: () => void;
      const origWhenRendered = host.$whenRendered.bind(host);
      let intercepted = false;
      host.$whenRendered = ((cb?: () => void) => {
        if (!intercepted) {
          intercepted = true;
          return new Promise<void>((res) => {
            releaseRender = () => { cb?.(); res(); };
          });
        }
        return origWhenRendered(cb as () => void);
      }) as typeof host.$whenRendered;
      const roRaceJump = host.$scrollToIndex(50, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      await Promise.resolve();
      const mountedRow = vp.querySelector('.crow') as HTMLElement | null;
      if (mountedRow) mountedRow.style.height = '60px';
      vp.scrollTop = 0;
      await new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      releaseRender();
      host.$whenRendered = origWhenRendered;
      const roRaceOk = await roRaceJump;
      await waitSettled();
      const roRaceTop = vp.scrollTop;

      // 12. Disconnect during pending $whenRendered inside $scrollToIndex settles to false instead of hanging.
      const hostParent = host.parentElement!;
      const hostNext = host.nextSibling;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `dc-${i}`, idx: i, size: 'short', label: `DC ${i}` }));
      const discRenderJump = host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      host.remove();
      const discRenderOk = await Promise.race([
        discRenderJump,
        new Promise<string>((resolve) => setTimeout(() => resolve('timeout'), 1000)),
      ]);
      hostParent.insertBefore(host, hostNext);
      await waitSettled();

      // 13. Replacing all keys immediately after an instant fixed-size jump preserves the jumped bottom window.
      const fixedItemsOrig = fixed.fixedItems;
      const fixedKeyJump = fixed.$scrollToIndex(499, { align: 'end', behavior: 'instant' });
      fixed.fixedItems = Array.from({ length: 500 }, (_, i) => ({ id: `rk-${i}`, idx: i, label: `RK ${i}` }));
      await fixed.$whenRendered();
      const fixedKeyJumpOk = await fixedKeyJump;
      await waitSettled();
      const fixedHasLastAfterReplace = fvp.querySelector('.row[data-idx="499"]') !== null;
      fixed.fixedItems = fixedItemsOrig;

      // 14. Event/frame/slice ordering: queued scroll rAF sees an earlier app rAF override scrollTop=0
      // before the sparse slice arrives, cancelling the jump without scrolling back or stealing focus.
      sparse.asyncMeasuredSlice = false;
      sparse.measuredSparseTotal = 500;
      sparse.loadMeasuredSlice(0, 30);
      await sparse.$whenRendered();
      await waitSettled();
      let appRafRan = false;
      requestAnimationFrame(() => {
        svp.scrollTop = 0;
        appRafRan = true;
      });
      const rafOverrideJump = sparse.$scrollToIndex(460, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      await new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())));
      sparse.loadMeasuredSlice(440, 40);
      await sparse.$whenRendered();
      const rafOverrideOk = await rafOverrideJump;
      await waitSettled();
      const rafOverrideTop = svp.scrollTop;

      // 15. Nearby unloaded sparse target whose arriving slice excludes previously measured overscan
      // rows (triggering a prune shift inside syncData) must keep the prune-adjusted s.lt and focus.
      sparse.asyncMeasuredSlice = false;
      sparse.measuredMode = 'short';
      sparse.measuredSparseTotal = 100;
      sparse.loadMeasuredSlice(0, 22);
      await sparse.$whenRendered();
      svp.scrollTop = 0;
      await waitSettled();
      const pruneSliceJump = sparse.$scrollToIndex(25, { align: 'start', behavior: 'instant', focus: true, target: 1 });
      await Promise.resolve();
      sparse.loadMeasuredSlice(20, 40);
      await sparse.$whenRendered();
      const pruneSliceOk = await pruneSliceJump;
      await waitSettled();
      const pruneSliceFocused = sparse.shadowRoot!.activeElement === svp.querySelector('.msrow[data-idx="25"]');

      // 16. Synchronous @virtual-range handler starting a replacement jump must cancel the first jump
      // before it installs s.sw and allow the replacement jump to resolve and focus cleanly.
      sparse.loadMeasuredSlice(0, 20);
      await sparse.$whenRendered();
      svp.scrollTop = 0;
      await waitSettled();
      let replacementPromise: Promise<boolean> | undefined;
      const origOnRange = sparse.onMeasuredRange.bind(sparse);
      let triggeredReplace = false;
      sparse.onMeasuredRange = (e) => {
        if (!triggeredReplace && e.detail.start >= 40) {
          triggeredReplace = true;
          replacementPromise = sparse.$scrollToIndex(80, { align: 'start', behavior: 'instant', focus: true, target: 1 });
        }
        origOnRange(e);
      };
      const firstReplacedJump = sparse.$scrollToIndex(50, { align: 'start', behavior: 'instant', focus: true, target: 1 });
      sparse.onMeasuredRange = origOnRange;
      sparse.loadMeasuredSlice(70, 30);
      await sparse.$whenRendered();
      const [firstReplacedOk, secondReplacementOk] = await Promise.all([
        firstReplacedJump,
        replacementPromise ?? Promise.resolve(false),
      ]);
      await waitSettled();
      const replacementFocused = sparse.shadowRoot!.activeElement === svp.querySelector('.msrow[data-idx="80"]');

      // 17. Same-turn scrollTop = 0 + sparse slice replacement without changing virtual-count
      // must keep scrollTop at 0 and mount top rows rather than writing back a stale prune offset.
      sparse.asyncMeasuredSlice = false;
      sparse.measuredMode = 'short';
      sparse.measuredSparseTotal = 100;
      sparse.loadMeasuredSlice(60, 40);
      await sparse.$whenRendered();
      svp.scrollTop = svp.scrollHeight;
      await waitSettled();
      svp.scrollTop = 0;
      sparse.loadMeasuredSlice(0, 25);
      await sparse.$whenRendered();
      await waitSettled();
      const sameTurnTopScrollTop = svp.scrollTop;
      const sameTurnTopRow0Mounted = svp.querySelector('.msrow[data-idx="0"]') !== null;

      // 18. Ancestor-scaled container with fractional 26.25px transformed rows must converge
      // cleanly using untransformed border-box heights matching ResizeObserver.
      const liveVp = host.shadowRoot!.querySelector('.vp-compact') as HTMLElement;
      liveVp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `as-${i}`, idx: i, size: 'frac', label: `AS ${i}` }));
      liveVp.style.transform = 'scaleY(0.5)';
      await host.$whenRendered();
      await waitSettled();
      const okAncestorScaled = await host.$scrollToIndex(50, { align: 'end', behavior: 'instant', target: 1 });
      await waitSettled();
      const ancestorScaledGap = Math.round((liveVp.scrollHeight - liveVp.clientHeight - liveVp.scrollTop) * 100) / 100;
      liveVp.style.transform = '';

      // 19. Fixed-size sparse replacement jump started synchronously from @virtual-range must not be
      // overwritten by the superseded reconcileVp call.
      const fsvp = sparse.shadowRoot!.querySelector('.vp') as HTMLElement;
      fsvp.scrollTop = 0;
      await waitSettled();
      let fixedReplacement: Promise<boolean> | undefined;
      const origFixedRange = sparse.onRange.bind(sparse);
      let fixedReplaceFired = false;
      sparse.onRange = (e) => {
        origFixedRange(e);
        if (!fixedReplaceFired && e.detail.start >= 400) {
          fixedReplaceFired = true;
          fixedReplacement = sparse.$scrollToIndex(1200, { align: 'start', behavior: 'instant', focus: true, target: 0 });
        }
      };
      const fixedFirstJump = sparse.$scrollToIndex(500, { align: 'start', behavior: 'instant', focus: true, target: 0 });
      sparse.onRange = origFixedRange;
      await sparse.$whenRendered();
      const [fixedFirstOk, fixedReplacementOk] = await Promise.all([
        fixedFirstJump,
        fixedReplacement ?? Promise.resolve(false),
      ]);
      await waitSettled();
      const fixedReplacementFocused = sparse.shadowRoot!.activeElement === fsvp.querySelector('.srow[data-idx="1200"]');

      // 20. Viewport growing (320px -> 640px) while a measured jump awaits $whenRendered() must
      // read live s.vh during refinement, settle to true, and focus the target row.
      liveVp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `vg-${i}`, idx: i, size: 'match', label: `VG ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      let releaseGrow!: () => void;
      const origWr2 = host.$whenRendered.bind(host);
      let growIntercepted = false;
      host.$whenRendered = ((cb?: () => void) => {
        if (!growIntercepted) {
          growIntercepted = true;
          return new Promise<void>((resolve) => { releaseGrow = () => { cb?.(); resolve(); }; });
        }
        return cb ? origWr2(cb) : origWr2();
      }) as typeof host.$whenRendered;
      const growJump = host.$scrollToIndex(50, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      liveVp.style.height = '640px';
      await waitSettled();
      releaseGrow();
      const growJumpOk = await growJump;
      host.$whenRendered = origWr2;
      await waitSettled();
      const growJumpGap = Math.round((liveVp.scrollHeight - liveVp.clientHeight - liveVp.scrollTop) * 100) / 100;
      const growJumpFocused = host.shadowRoot!.activeElement === liveVp.querySelector('.crow[data-idx="50"]');
      liveVp.style.height = '';
      await waitSettled();

      // 21. Repeated superseded jumps while $whenRendered() is pending reuse the single in-flight
      // render wait (no accumulation), and once that reused wait settles the winning jump opens a
      // fresh observation for its own pending descendant work before resolving and focusing.
      let releaseReuse1!: () => void;
      let releaseReuse2!: () => void;
      let reuseRenderCalls = 0;
      host.$whenRendered = ((cb?: () => void) => {
        reuseRenderCalls++;
        if (reuseRenderCalls === 1) {
          return new Promise<void>((resolve) => { releaseReuse1 = () => { cb?.(); resolve(); }; });
        }
        if (reuseRenderCalls === 2) {
          return new Promise<void>((resolve) => { releaseReuse2 = () => { cb?.(); resolve(); }; });
        }
        return cb ? origWr2(cb) : origWr2();
      }) as typeof host.$whenRendered;
      const rj1 = host.$scrollToIndex(10, { align: 'start', behavior: 'instant', target: 1 });
      const rj2 = host.$scrollToIndex(20, { align: 'start', behavior: 'instant', target: 1 });
      let rj3Settled = false;
      const rj3 = host.$scrollToIndex(30, { align: 'start', behavior: 'instant', focus: true, target: 1 })
        .then((v) => { rj3Settled = true; return v; });
      const reuseCallsWhilePending = reuseRenderCalls;
      releaseReuse1();
      await Promise.resolve();
      await Promise.resolve();
      const reuseFreshOpened = reuseRenderCalls >= 2;
      const rj3WaitedForFresh = !rj3Settled;
      releaseReuse2();
      const [rj1Ok, rj2Ok, rj3Ok] = await Promise.all([rj1, rj2, rj3]);
      const rj3Focused = host.shadowRoot!.activeElement === liveVp.querySelector('.crow[data-idx="30"]');
      host.$whenRendered = origWr2;

      // 22. Outer scroll root with overflow-anchor: none: resizing a preceding banner while a jump
      // awaits $whenRendered() must preserve the jump and focus the target row instead of cancelling.
      const tblHost = document.querySelector('test-virtual-table') as TestVirtualFixed & {
        $whenRendered(cb?: () => void): Promise<void>;
      };
      const tblRoot = tblHost.shadowRoot!;
      const tblScroller = tblRoot.getElementById('table-scroll') as HTMLElement;
      const tblBanner = tblRoot.querySelector('.table-banner') as HTMLElement;
      tblScroller.style.overflowAnchor = 'none';
      tblScroller.scrollTop = 0;
      await waitSettled();
      let releaseBanner!: () => void;
      const origTblWr = tblHost.$whenRendered.bind(tblHost);
      let bannerIntercepted = false;
      tblHost.$whenRendered = ((cb?: () => void) => {
        if (!bannerIntercepted) {
          bannerIntercepted = true;
          return new Promise<void>((resolve) => { releaseBanner = () => { cb?.(); resolve(); }; });
        }
        return origTblWr(cb);
      }) as typeof tblHost.$whenRendered;
      const bannerJump = tblHost.$scrollToIndex(60, { align: 'start', behavior: 'instant', focus: true, target: tblScroller });
      tblBanner.style.height = '400px';
      await waitSettled();
      releaseBanner();
      const bannerJumpOk = await bannerJump;
      tblHost.$whenRendered = origTblWr;
      await waitSettled();
      const bannerJumpFocused = tblRoot.activeElement === tblRoot.querySelector('tbody .trow[data-idx="60"]');
      tblBanner.style.height = '';
      tblScroller.style.overflowAnchor = '';

      // 23. Sparse grid whose data update changes virtual-count and updates a retained cell's payload
      // while @virtual-range synchronously starts a jump within the loaded window must preserve the
      // pending keyed rebind and render the updated cell content in the nested jump's window.
      const gridHost = document.querySelector('test-virtual-grid') as TestVirtualFixed & {
        flatSparseTotal: number;
        flatSparseStart: number;
        flatSparseCells: Array<{ id: string; idx: number; label: string }>;
        onFlatSparseRange(e: CustomEvent<{ start: number; end: number; overscanStart: number; overscanEnd: number; total: number }>): void;
      };
      const flatSparseVp = gridHost.shadowRoot!.querySelector('.flat-sparse-vp') as HTMLElement;
      const mkGridSlice = (len: number, updated21?: string) => Array.from({ length: len }, (_, i) => ({
        id: `fs-${i}`,
        idx: i,
        label: i === 21 && updated21 ? updated21 : `FS ${i}`,
      }));
      const origFlatSparseRange = gridHost.onFlatSparseRange.bind(gridHost);
      gridHost.onFlatSparseRange = () => {};
      gridHost.flatSparseStart = 0;
      gridHost.flatSparseTotal = 4000;
      gridHost.flatSparseCells = mkGridSlice(200);
      await gridHost.$whenRendered();
      flatSparseVp.scrollTop = 0;
      flatSparseVp.scrollLeft = 0;
      await waitSettled();
      let gridNestedPromise: Promise<boolean> | undefined;
      let gridNestedTriggered = false;
      gridHost.onFlatSparseRange = (e) => {
        if (!gridNestedTriggered && e.detail.total === 4001) {
          gridNestedTriggered = true;
          gridNestedPromise = gridHost.$scrollToIndex(21, { align: 'start', behavior: 'instant', focus: true, target: flatSparseVp });
        }
      };
      gridHost.flatSparseTotal = 4001;
      gridHost.flatSparseCells = mkGridSlice(200, 'FS 21 UPDATED');
      await gridHost.$whenRendered();
      const gridNestedJumpOk = await (gridNestedPromise ?? Promise.resolve(false));
      gridHost.onFlatSparseRange = origFlatSparseRange;
      await waitSettled();
      const gridCell21 = flatSparseVp.querySelector('.fscell[data-idx="21"]');
      const gridNestedCellText = gridCell21?.textContent?.trim();
      const gridNestedFocused = gridHost.shadowRoot!.activeElement === gridCell21;

      // 24. Instant grid jump awaiting $whenRendered() must be cancelled by an external scrollLeft
      // override and must not focus the offscreen target.
      const gridVp = gridHost.shadowRoot!.querySelector('.vp') as HTMLElement;
      gridVp.scrollTop = 0;
      gridVp.scrollLeft = 0;
      await waitSettled();
      let releaseGridWr!: () => void;
      const origGridWr = gridHost.$whenRendered.bind(gridHost);
      let gridWrIntercepted = false;
      gridHost.$whenRendered = ((cb?: () => void) => {
        if (!gridWrIntercepted) {
          gridWrIntercepted = true;
          return new Promise<void>((resolve) => { releaseGridWr = () => { cb?.(); resolve(); }; });
        }
        return cb ? origGridWr(cb) : origGridWr();
      }) as typeof gridHost.$whenRendered;
      const gridHorizJump = gridHost.$scrollToIndex(15, { align: 'start', behavior: 'instant', focus: true, target: gridVp });
      gridVp.scrollLeft = 0;
      await waitSettled();
      releaseGridWr();
      const gridHorizOverrideOk = await gridHorizJump;
      gridHost.$whenRendered = origGridWr;
      const gridHorizFocused = gridHost.shadowRoot!.activeElement === gridVp.querySelector('.gcell[data-idx="15"]');

      // 25. External scrollTop override + measured viewport width resize while a jump awaits
      // $whenRendered() must cancel the jump inside ResizeObserver and keep the override position.
      liveVp.scrollTop = 0;
      host.compactRows = Array.from({ length: 51 }, (_, i) => ({ id: `wr-${i}`, idx: i, size: 'short', label: `WR ${i}` }));
      await host.$whenRendered();
      await waitSettled();
      let releaseWidthWr!: () => void;
      let widthIntercepted = false;
      host.$whenRendered = ((cb?: () => void) => {
        if (!widthIntercepted) {
          widthIntercepted = true;
          return new Promise<void>((resolve) => { releaseWidthWr = () => { cb?.(); resolve(); }; });
        }
        return cb ? origWr2(cb) : origWr2();
      }) as typeof host.$whenRendered;
      const widthOverrideJump = host.$scrollToIndex(50, { align: 'end', behavior: 'instant', focus: true, target: 1 });
      liveVp.scrollTop = 0;
      liveVp.style.width = '240px';
      await waitSettled();
      releaseWidthWr();
      const widthOverrideOk = await widthOverrideJump;
      host.$whenRendered = origWr2;
      await waitSettled();
      const widthOverrideTop = liveVp.scrollTop;
      liveVp.style.width = '';
      await waitSettled();

      // 26. Calling $scrollToIndex while a host is disconnected/suspended must return false
      // without attempting focus on retained rows.
      const fParent = fixed.parentElement!;
      const fNext = fixed.nextSibling;
      fixed.remove();
      const suspendedJumpOk = await fixed.$scrollToIndex(1, { align: 'start', behavior: 'instant', focus: true });
      fParent.insertBefore(fixed, fNext);
      await waitSettled();

      // 27. Leased sparse grid cell at column 0 inside visible columns must remain BEFORE column 1
      // in DOM order when the slice is replaced with one starting at column 1.
      gridHost.onFlatSparseRange = () => {};
      gridHost.flatSparseStart = 0;
      gridHost.flatSparseTotal = 4000;
      gridHost.flatSparseCells = mkGridSlice(200);
      await gridHost.$whenRendered();
      flatSparseVp.scrollTop = 0;
      flatSparseVp.scrollLeft = 0;
      await waitSettled();
      const cell0 = flatSparseVp.querySelector('.fscell[data-idx="0"]') as HTMLElement;
      cell0.setAttribute('tabindex', '-1');
      cell0.focus({ preventScroll: true });
      await waitSettled();
      gridHost.flatSparseStart = 1;
      gridHost.flatSparseCells = Array.from({ length: 199 }, (_, i) => ({
        id: `fs-${i + 1}`,
        idx: i + 1,
        label: `FS ${i + 1}`,
      }));
      await gridHost.$whenRendered();
      await waitSettled();
      const leasedOrder = Array.from(flatSparseVp.querySelectorAll('.fscell'))
        .slice(0, 4)
        .map((el) => Number(el.getAttribute('data-idx')));
      gridHost.onFlatSparseRange = origFlatSparseRange;

      // 28. Reconnecting a host after its external outer scroll root (window) moved to a different
      // nonzero offset must restore the saved scroll position (s.sv) instead of discarding it.
      const winBanner = tblRoot.querySelector('.win-banner') as HTMLElement;
      tblScroller.style.height = '240px';
      tblScroller.style.border = '1px solid #ccc';
      tblScroller.style.overflow = 'auto';
      winBanner.style.height = '40px';
      const winList = tblRoot.querySelector('.win-list') as HTMLElement;
      const winOrigin = winList.getBoundingClientRect().top + window.scrollY;
      window.scrollTo({ top: winOrigin + 960, behavior: 'instant' });
      await waitSettled();
      const tblParent = tblHost.parentElement!;
      const tblNext = tblHost.nextSibling;
      const savedOuterBefore = window.scrollY;
      tblHost.remove();
      window.scrollTo({ top: winOrigin + 120, behavior: 'instant' });
      tblParent.insertBefore(tblHost, tblNext);
      await waitSettled();
      const restoredOuterAfter = window.scrollY;
      tblScroller.style.height = '';
      tblScroller.style.border = '';
      tblScroller.style.overflow = '';
      winBanner.style.height = '';
      window.scrollTo({ top: 0, behavior: 'instant' });

      // 29. Outer scroll root with content above the list: jumping to index 0 sets s.lt = 0 at
      // physical position s.oy. Scrolling back above the list (scrollTop = 0) while $whenRendered()
      // is pending must cancel the jump via unclipped root coordinates rather than focusing row 0.
      tblBanner.style.height = '400px';
      tblScroller.scrollTop = 0;
      await waitSettled();
      let releaseAbove!: () => void;
      let aboveIntercepted = false;
      tblHost.$whenRendered = ((cb?: () => void) => {
        if (!aboveIntercepted) {
          aboveIntercepted = true;
          return new Promise<void>((resolve) => { releaseAbove = () => { cb?.(); resolve(); }; });
        }
        return origTblWr(cb);
      }) as typeof tblHost.$whenRendered;
      const aboveJump = tblHost.$scrollToIndex(0, { align: 'start', behavior: 'instant', focus: true, target: tblScroller });
      tblScroller.scrollTop = 0;
      await waitSettled();
      releaseAbove();
      const aboveOverrideOk = await aboveJump;
      tblHost.$whenRendered = origTblWr;
      const aboveOverrideTop = tblScroller.scrollTop;
      const aboveOverrideFocused = tblRoot.activeElement === tblRoot.querySelector('tbody .trow[data-idx="0"]');

      // 30. Outer scroll root whose max scroll cannot reach the list origin (s.oy > maxScroll):
      // browser-clamped landing on a short filtered list must keep jump ownership, resolve true,
      // and focus the target row (both when maxScroll > 0 and when non-scrollable maxScroll === 0).
      const origTblRows = (tblHost as unknown as { tableRows: unknown[] }).tableRows;
      (tblHost as unknown as { tableRows: unknown[] }).tableRows = origTblRows.slice(0, 4);
      tblScroller.scrollTop = 0;
      await tblHost.$whenRendered();
      await waitSettled();
      const tbodyEl = tblRoot.querySelector('tbody') as HTMLElement;
      const tblOrigin = tbodyEl.getBoundingClientRect().top - tblScroller.getBoundingClientRect().top + tblScroller.scrollTop;
      const tblMaxScroll = tblScroller.scrollHeight - tblScroller.clientHeight;
      const unreachableOriginOk = await tblHost.$scrollToIndex(0, { align: 'start', behavior: 'instant', focus: true, target: tblScroller });
      const unreachableOriginFocused = tblRoot.activeElement === tblRoot.querySelector('tbody .trow[data-idx="0"]');

      tblBanner.style.height = '80px';
      (tblHost as unknown as { tableRows: unknown[] }).tableRows = origTblRows.slice(0, 2);
      tblScroller.scrollTop = 0;
      await tblHost.$whenRendered();
      await waitSettled();
      const unscrollableMaxScroll = tblScroller.scrollHeight - tblScroller.clientHeight;
      const unscrollableOriginOk = await tblHost.$scrollToIndex(1, { align: 'start', behavior: 'instant', focus: true, target: tblScroller });
      const unscrollableOriginFocused = tblRoot.activeElement === tblRoot.querySelector('tbody .trow[data-idx="1"]');

      (tblHost as unknown as { tableRows: unknown[] }).tableRows = origTblRows;
      tblBanner.style.height = '';
      await tblHost.$whenRendered();

      return {
        okSameKey,
        sameKeyGap,
        sameKeyVisible,
        okExtreme,
        extremeGap,
        extremeVisible,
        disconnectOk,
        wheelCancelOk,
        beforeResizeCount,
        afterResizeCount,
        gridFirstCol,
        scrollPlusSliceOk,
        scrollPlusSliceTop,
        okFrac,
        fracGap,
        okNearest,
        nearestDrift,
        discRenderOk,
        okScaled,
        scaledGap,
        okOversized,
        oversizedFocused,
        okPx1,
        px1Gap,
        px1Focused,
        roRaceOk,
        roRaceTop,
        fixedKeyJumpOk,
        fixedHasLastAfterReplace,
        appRafRan,
        rafOverrideOk,
        rafOverrideTop,
        pruneSliceOk,
        pruneSliceFocused,
        firstReplacedOk,
        secondReplacementOk,
        replacementFocused,
        sameTurnTopScrollTop,
        sameTurnTopRow0Mounted,
        okAncestorScaled,
        ancestorScaledGap,
        fixedFirstOk,
        fixedReplacementOk,
        fixedReplacementFocused,
        growJumpOk,
        growJumpGap,
        growJumpFocused,
        reuseCallsWhilePending,
        reuseFreshOpened,
        rj3WaitedForFresh,
        rj1Ok,
        rj2Ok,
        rj3Ok,
        rj3Focused,
        bannerJumpOk,
        bannerJumpFocused,
        gridNestedJumpOk,
        gridNestedCellText,
        gridNestedFocused,
        gridHorizOverrideOk,
        gridHorizFocused,
        widthOverrideOk,
        widthOverrideTop,
        suspendedJumpOk,
        leasedOrder,
        savedOuterBefore,
        restoredOuterAfter,
        aboveOverrideOk,
        aboveOverrideTop,
        aboveOverrideFocused,
        tblOrigin,
        tblMaxScroll,
        unreachableOriginOk,
        unreachableOriginFocused,
        unscrollableMaxScroll,
        unscrollableOriginOk,
        unscrollableOriginFocused,
      };
    });

    expect(res.okSameKey).toBe(true);
    expect(res.sameKeyGap).toBeLessThanOrEqual(1);
    expect(res.sameKeyVisible).toBe(true);
    expect(res.okExtreme).toBe(true);
    expect(res.extremeGap).toBeLessThanOrEqual(1);
    expect(res.extremeVisible).toBe(true);
    expect(res.disconnectOk).toBe(false);
    expect(res.wheelCancelOk).toBe(false);
    expect(res.afterResizeCount).toBeGreaterThan(res.beforeResizeCount);
    expect(res.gridFirstCol).toBeGreaterThanOrEqual(7);
    expect(res.scrollPlusSliceOk).toBe(false);
    expect(res.scrollPlusSliceTop).toBe(0);
    expect(res.okFrac).toBe(true);
    expect(res.fracGap).toBeLessThanOrEqual(1);
    expect(res.okNearest).toBe(true);
    expect(res.nearestDrift).toBeLessThanOrEqual(1.5);
    expect(res.discRenderOk).toBe(false);
    expect(res.okScaled).toBe(true);
    expect(res.scaledGap).toBeLessThanOrEqual(1);
    expect(res.okOversized).toBe(true);
    expect(res.oversizedFocused).toBe(true);
    expect(res.okPx1).toBe(true);
    expect(res.px1Gap).toBeLessThanOrEqual(1);
    expect(res.px1Focused).toBe(true);
    expect(res.roRaceOk).toBe(false);
    expect(res.roRaceTop).toBe(0);
    expect(res.fixedKeyJumpOk).toBe(true);
    expect(res.fixedHasLastAfterReplace).toBe(true);
    expect(res.appRafRan).toBe(true);
    expect(res.rafOverrideOk).toBe(false);
    expect(res.rafOverrideTop).toBe(0);
    expect(res.pruneSliceOk).toBe(true);
    expect(res.pruneSliceFocused).toBe(true);
    expect(res.firstReplacedOk).toBe(false);
    expect(res.secondReplacementOk).toBe(true);
    expect(res.replacementFocused).toBe(true);
    expect(res.sameTurnTopScrollTop).toBe(0);
    expect(res.sameTurnTopRow0Mounted).toBe(true);
    expect(res.okAncestorScaled).toBe(true);
    expect(res.ancestorScaledGap).toBeLessThanOrEqual(1);
    expect(res.fixedFirstOk).toBe(false);
    expect(res.fixedReplacementOk).toBe(true);
    expect(res.fixedReplacementFocused).toBe(true);
    expect(res.growJumpOk).toBe(true);
    expect(res.growJumpGap).toBeLessThanOrEqual(1);
    expect(res.growJumpFocused).toBe(true);
    expect(res.reuseCallsWhilePending).toBe(1);
    expect(res.reuseFreshOpened).toBe(true);
    expect(res.rj3WaitedForFresh).toBe(true);
    expect(res.rj1Ok).toBe(false);
    expect(res.rj2Ok).toBe(false);
    expect(res.rj3Ok).toBe(true);
    expect(res.rj3Focused).toBe(true);
    expect(res.bannerJumpOk).toBe(true);
    expect(res.bannerJumpFocused).toBe(true);
    expect(res.gridNestedJumpOk).toBe(true);
    expect(res.gridNestedCellText).toBe('FS 21 UPDATED');
    expect(res.gridNestedFocused).toBe(true);
    expect(res.gridHorizOverrideOk).toBe(false);
    expect(res.gridHorizFocused).toBe(false);
    expect(res.widthOverrideOk).toBe(false);
    expect(res.widthOverrideTop).toBe(0);
    expect(res.suspendedJumpOk).toBe(false);
    expect(res.leasedOrder).toEqual([0, 1, 2, 3]);
    expect(Math.abs(res.restoredOuterAfter - res.savedOuterBefore)).toBeLessThanOrEqual(2);
    expect(res.aboveOverrideOk).toBe(false);
    expect(res.aboveOverrideTop).toBe(0);
    expect(res.aboveOverrideFocused).toBe(false);
    expect(res.tblMaxScroll).toBeGreaterThan(0);
    expect(res.tblMaxScroll).toBeLessThan(res.tblOrigin - 2);
    expect(res.unreachableOriginOk).toBe(true);
    expect(res.unreachableOriginFocused).toBe(true);
    expect(res.unscrollableMaxScroll).toBe(0);
    expect(res.unscrollableOriginOk).toBe(true);
    expect(res.unscrollableOriginFocused).toBe(true);

    // 11. Real keyboard Enter on a row-level @keydown handler starting an async sparse jump
    // must not be self-cancelled by its own bubbling keydown event.
    await page.evaluate(async () => {
      const sparse = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const svp = sparse.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      sparse.asyncMeasuredSlice = true;
      sparse.measuredMode = 'short';
      sparse.measuredSparseTotal = 500;
      sparse.keyJumpTarget = 460;
      sparse.loadMeasuredSlice(0, 30);
      await sparse.$whenRendered();
      svp.scrollTop = 0;
      for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      (svp.querySelector('.msrow[data-idx="0"]') as HTMLElement).focus();
    });
    await page.keyboard.press('Enter');
    const keyRes = await page.evaluate(async () => {
      const sparse = document.querySelector('test-virtual-sparse') as TestVirtualSparse;
      const svp = sparse.shadowRoot!.querySelector('.vp-measured') as HTMLElement;
      const ok = await sparse.lastKeyJumpPromise;
      for (let i = 0; i < 6; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
      const row460 = svp.querySelector('.msrow[data-idx="460"]');
      return {
        ok,
        has460: row460 !== null,
        focused460: sparse.shadowRoot!.activeElement === row460,
      };
    });
    expect(keyRes.ok).toBe(true);
    expect(keyRes.has460).toBe(true);
    expect(keyRes.focused460).toBe(true);
  });
});
