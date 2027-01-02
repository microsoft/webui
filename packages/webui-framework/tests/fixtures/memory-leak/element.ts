// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '@microsoft/webui-framework/virtual.js';
import { releaseSSRBootstrapState, startRuntime } from '@microsoft/webui-framework/runtime.js';
import { _clf, _glz, _ii, _il, _is, _ix, _rlz, _stb, type AotHtmlBox } from '@microsoft/webui-framework/aot-runtime.js';
import { collectI18n, configureI18n, prepareI18n } from '@microsoft/webui-framework/i18n.js';
import { hydrationCompletion, whenHydrated } from '@microsoft/webui-framework/hydration.js';
import { FLUSH_UPDATES } from '../../../src/render-scheduler.js';
import {
  WebUIElement,
  attr,
  getSSRState,
  observable,
  retainSSRState,
} from '@microsoft/webui-framework';

const initialVirtualGeneralRefs: WeakRef<Element>[] = [];
const initialVirtualLeafRefs: WeakRef<Element>[] = [];
{
  const sr = document.querySelector('leak-virtual-if')?.shadowRoot;
  if (sr) {
    for (const el of sr.querySelectorAll('.vrow-general')) initialVirtualGeneralRefs.push(new WeakRef(el));
    for (const el of sr.querySelectorAll('.vrow-leaf')) initialVirtualLeafRefs.push(new WeakRef(el));
  }
}

startRuntime({ renderCompletion: hydrationCompletion });

export interface LeakPayload {
  readonly id: number;
  readonly bytes: Uint8Array;
}

export interface LeakRow {
  readonly id: number;
  readonly label: string;
  readonly flag: boolean;
  readonly tag: string;
  readonly payload: LeakPayload;
}

let itemClicks = 0;
let rowClicks = 0;
let branchClicks = 0;
let lazyClicks = 0;
let globalEventsFired = 0;
let i18nConfigured = false;

export class LeakItem extends WebUIElement {
  @attr title = '';
  @observable active = false;
  @observable showNote = false;
  @observable note = '';
  btnEl?: HTMLButtonElement;
  noteEl?: HTMLParagraphElement;
  payload?: LeakPayload;
  onSignalConnect?: (signal: AbortSignal) => (() => void) | void;

  protected override mountedCallback(): (() => void) | void {
    if (this.onSignalConnect) return this.onSignalConnect(this.$signal);
  }

  onItemClick(): void {
    itemClicks += 1;
  }
}

export class LeakHost extends WebUIElement {
  @observable rows: LeakRow[] = [];
  @observable branchA = false;
  @observable branchB = false;
  @observable branchLabel = 'init';
  @observable showRefPanel = false;
  panelEl?: HTMLDivElement;
  panelInputEl?: HTMLInputElement;
  branchPayload?: LeakPayload;

  onRowClick(row: LeakRow): void {
    if (row) rowClicks += 1;
  }

  onBranchClick(): void {
    branchClicks += 1;
  }
}

export class LeakLazy extends WebUIElement {
  @observable open = false;
  @observable message = 'ready';
  lazyInputEl?: HTMLInputElement;
  payload?: LeakPayload;

  onLazyClick(): void {
    lazyClicks += 1;
  }
}

export class LeakVirtualIf extends WebUIElement {
  @observable showVirtual = true;
  @observable virtualRows: Array<{ id: number; label: string; flag: boolean }> = [];

  onVirtualClick(row: { id: number }): void {
    if (row) rowClicks += 1;
  }
}

export class LeakGlobal extends WebUIElement {
  @observable label = '';
  @observable open = false;
  payload?: LeakPayload;

  onWinResize(): void { globalEventsFired += 1; }
  onDocVis(): void { globalEventsFired += 1; }
  onDocKey(_e: Event): void { globalEventsFired += 1; }
  onWinBlur(): void { globalEventsFired += 1; }
}

LeakItem.define('leak-item');
LeakHost.define('leak-host');
LeakLazy.define('leak-lazy');
LeakVirtualIf.define('leak-virtual-if');
LeakGlobal.define('leak-global');

const LAZY_REGION_ID = 'leak-lazy::lazy:@0';
const buckets = new Map<string, WeakRef<object>[]>();
const heldDetachedElements: Element[] = [];

function track(bucket: string, target: object): void {
  let list = buckets.get(bucket);
  if (!list) {
    list = [];
    buckets.set(bucket, list);
  }
  list.push(new WeakRef(target));
}

function makePayload(id: number): LeakPayload {
  return { id, bytes: new Uint8Array(64) };
}

function flush(el: WebUIElement): void {
  el[FLUSH_UPDATES]();
}

function getMount(): HTMLDivElement {
  const mount = document.getElementById('dynamic-mount');
  if (!(mount instanceof HTMLDivElement)) {
    throw new Error('Missing #dynamic-mount container');
  }
  return mount;
}

function getHost(): LeakHost {
  const host = document.querySelector('leak-host');
  if (!(host instanceof LeakHost)) {
    throw new Error('Missing <leak-host>');
  }
  return host;
}

function getLazy(): LeakLazy {
  const lazy = document.querySelector('leak-lazy');
  if (!(lazy instanceof LeakLazy)) {
    throw new Error('Missing <leak-lazy>');
  }
  return lazy;
}

export interface LeakHarness {
  reset(): void;
  countTotal(bucket: string): number;
  countAlive(bucket: string): number;
  clearBucket(bucket: string): void;
  heldCount(): number;
  releaseHeld(): void;
  clickFirstHeld(): { itemClicks: number; rowClicks: number };
  clickHeldAt(index: number): { itemClicks: number; rowClicks: number };
  isLazyRegistered(): boolean;
  runComponentDestroyScenario(count: number, mode: 'destroy' | 'disconnect'): {
    mounted: number;
    tracked: number;
  };
  runForReplaceAndClearScenario(count: number): {
    firstBatchMounted: number;
    secondBatchMounted: number;
    trackedFirstBatch: number;
  };
  clearForList(): { remainingRows: number; trackedSecondBatch: number };
  runIfToggleScenario(cycles: number): {
    toggles: number;
    tracked: number;
    branchNodesRemaining: number;
  };
  runDetachedRowEventsScenario(count: number): {
    heldButtons: number;
    trackedPayloads: number;
    clicksBeforeClear: number;
    clicksAfterClear: number;
  };
  runDetachedComponentEventsScenario(count: number): {
    heldButtons: number;
    trackedHostsAndPayloads: number;
    clicksBeforeDestroy: number;
    clicksAfterDestroy: number;
  };
  runWRefToggleScenario(cycles: number): {
    cycles: number;
    trackedRefs: number;
    refsClearedEveryCycle: boolean;
  };
  runWRefComponentTeardownScenario(count: number): {
    mounted: number;
    trackedRefsAndHosts: number;
  };
  collectTrimmedVirtualSsrRows(): {
    generalTrimmed: number;
    leafTrimmed: number;
  };
  openSingleLazyAndTrack(): Promise<{
    registered: boolean;
    inputWired: boolean;
    tracked: number;
  }>;
  closeSingleLazy(): { inputCleared: boolean };
  reopenAndCloseSingleLazy(): Promise<{ reopened: boolean; closedAgain: boolean }>;
  runBulkLazyUnmountScenario(count: number): Promise<{
    mounted: number;
    tracked: number;
  }>;
  runSSRStateLeaseScenario(): Promise<{
    visibleWhileLeased: boolean;
    clearedAfterRelease: boolean;
    tracked: number;
  }>;
  runRenderAndHydrationWaitsScenario(count: number): Promise<{
    resolvedWaits: number;
    preMountHydrated: boolean;
    tracked: number;
  }>;
  runI18nCollectScenario(count: number): Promise<{
    evicted: number;
    keepOk: boolean;
    tracked: number;
  }>;
  runSignalAndCleanupScenario(count: number): {
    mounted: number;
    pingsWhileMounted: number;
    pingsAfterDisconnect: number;
    cleanupsRan: number;
    tracked: number;
  };
  runGlobalListenersLeakScenario(count: number): {
    mounted: number;
    tracked: number;
    firedWhileMounted: number;
    firedAfterSyncDisconnect: number;
  };
  runGlobalIfToggleLeakScenario(cycles: number): {
    cycles: number;
    tracked: number;
    firedForClosedIf: number;
    firedForRoot: number;
  };
  runVirtualSupersededJumpLeakScenario(hosts: number, jumpsPerHost: number): Promise<{
    mounted: number;
    settledFalse: number;
    tracked: number;
  }>;
}

declare global {
  interface Window {
    __leakHarness: LeakHarness;
  }
}

window.__leakHarness = {
  reset(): void {
    buckets.clear();
    heldDetachedElements.length = 0;
    itemClicks = 0;
    rowClicks = 0;
    branchClicks = 0;
    lazyClicks = 0;
    getMount().replaceChildren();
    const host = getHost();
    host.rows = [];
    host.branchA = false;
    host.branchB = false;
    host.showRefPanel = false;
    host.branchPayload = undefined;
    flush(host);
    const lazy = getLazy();
    lazy.open = false;
    flush(lazy);
  },

  countTotal(bucket: string): number {
    return buckets.get(bucket)?.length ?? 0;
  },

  countAlive(bucket: string): number {
    const list = buckets.get(bucket);
    if (!list) return 0;
    let alive = 0;
    for (let i = 0; i < list.length; i++) {
      if (list[i].deref() !== undefined) alive += 1;
    }
    return alive;
  },

  clearBucket(bucket: string): void {
    buckets.delete(bucket);
  },

  heldCount(): number {
    return heldDetachedElements.length;
  },

  releaseHeld(): void {
    heldDetachedElements.length = 0;
  },

  clickFirstHeld(): { itemClicks: number; rowClicks: number } {
    const first = heldDetachedElements[0];
    if (first instanceof HTMLElement) first.click();
    return { itemClicks, rowClicks };
  },

  clickHeldAt(index: number): { itemClicks: number; rowClicks: number } {
    const target = heldDetachedElements[index];
    if (target instanceof HTMLElement) target.click();
    return { itemClicks, rowClicks };
  },

  isLazyRegistered(): boolean {
    return _glz(LAZY_REGION_ID) !== undefined;
  },

  runComponentDestroyScenario(count: number, mode: 'destroy' | 'disconnect') {
    const bucket = `component-${mode}`;
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    const frag = document.createDocumentFragment();
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-item') as LeakItem;
      el.title = `item-${i}`;
      el.active = (i & 1) === 0;
      el.showNote = true;
      el.note = `note-${i}`;
      const payload = makePayload(i);
      el.payload = payload;
      frag.appendChild(el);
    }
    mount.appendChild(frag);

    const children = mount.children;
    const mounted = children.length;
    for (let i = 0; i < mounted; i++) {
      const el = children[i] as LeakItem;
      flush(el);
      track(bucket, el);
      if (el.payload) track(bucket, el.payload);
      if (el.btnEl) track(bucket, el.btnEl);
      if (el.noteEl) track(bucket, el.noteEl);
    }

    if (mode === 'destroy') {
      for (let i = 0; i < mounted; i++) {
        (children[i] as LeakItem).$destroy();
      }
      mount.replaceChildren();
    } else {
      // Rely purely on disconnectedCallback -> microtask $destroy().
      mount.replaceChildren();
    }

    return { mounted, tracked: buckets.get(bucket)?.length ?? 0 };
  },

  runForReplaceAndClearScenario(count: number) {
    buckets.delete('for-batch-1');
    buckets.delete('for-batch-2');
    const host = getHost();

    const batch1: LeakRow[] = new Array(count);
    for (let i = 0; i < count; i++) {
      const payload = makePayload(i);
      const row: LeakRow = {
        id: i + 1,
        label: `Row ${i}`,
        flag: (i & 1) === 0,
        tag: `T${i % 8}`,
        payload,
      };
      batch1[i] = row;
      track('for-batch-1', row);
      track('for-batch-1', payload);
    }
    host.rows = batch1;
    flush(host);

    const rows1 = host.shadowRoot!.querySelectorAll('.row');
    const firstBatchMounted = rows1.length;
    for (let i = 0; i < rows1.length; i++) {
      track('for-batch-1', rows1[i]);
      const btn = rows1[i].querySelector('.row-btn');
      if (btn) track('for-batch-1', btn);
    }

    // Full replacement with brand-new keyed rows.
    const batch2: LeakRow[] = new Array(count);
    for (let i = 0; i < count; i++) {
      const payload = makePayload(count + i);
      const row: LeakRow = {
        id: count + i + 1,
        label: `Replaced ${i}`,
        flag: (i & 1) === 1,
        tag: `R${i % 8}`,
        payload,
      };
      batch2[i] = row;
      track('for-batch-2', row);
      track('for-batch-2', payload);
    }
    host.rows = batch2;
    flush(host);

    const rows2 = host.shadowRoot!.querySelectorAll('.row');
    const secondBatchMounted = rows2.length;
    for (let i = 0; i < rows2.length; i++) {
      track('for-batch-2', rows2[i]);
      const btn = rows2[i].querySelector('.row-btn');
      if (btn) track('for-batch-2', btn);
    }

    return {
      firstBatchMounted,
      secondBatchMounted,
      trackedFirstBatch: buckets.get('for-batch-1')?.length ?? 0,
    };
  },

  clearForList() {
    const host = getHost();
    host.rows = [];
    flush(host);
    return {
      remainingRows: host.shadowRoot!.querySelectorAll('.row').length,
      trackedSecondBatch: buckets.get('for-batch-2')?.length ?? 0,
    };
  },

  runIfToggleScenario(cycles: number) {
    const bucket = 'if-toggle';
    buckets.delete(bucket);
    const host = getHost();
    const root = host.shadowRoot!;

    for (let i = 0; i < cycles; i++) {
      const payloadA = makePayload(i * 2);
      host.branchPayload = payloadA;
      host.branchLabel = `cycle-a-${i}`;
      host.branchA = true;
      host.branchB = false;
      flush(host);

      const nodeA = root.querySelector('.branch-a');
      if (nodeA) {
        track(bucket, nodeA);
        const child = nodeA.querySelector('leak-item');
        if (child) track(bucket, child);
        const btn = nodeA.querySelector('.branch-btn');
        if (btn) track(bucket, btn);
      }
      track(bucket, payloadA);

      const payloadB = makePayload(i * 2 + 1);
      host.branchPayload = payloadB;
      host.branchLabel = `cycle-b-${i}`;
      host.branchA = false;
      host.branchB = true;
      flush(host);

      const nodeB = root.querySelector('.branch-b');
      if (nodeB) {
        track(bucket, nodeB);
        const child = nodeB.querySelector('leak-item');
        if (child) track(bucket, child);
        const btn = nodeB.querySelector('.branch-btn');
        if (btn) track(bucket, btn);
      }
      track(bucket, payloadB);
    }

    host.branchA = false;
    host.branchB = false;
    host.branchPayload = undefined;
    flush(host);

    return {
      toggles: cycles * 2,
      tracked: buckets.get(bucket)?.length ?? 0,
      branchNodesRemaining: root.querySelectorAll('.branch-a, .branch-b').length,
    };
  },

  runDetachedRowEventsScenario(count: number) {
    const bucket = 'detached-row-events';
    buckets.delete(bucket);
    heldDetachedElements.length = 0;
    rowClicks = 0;
    const host = getHost();

    const rows: LeakRow[] = new Array(count);
    for (let i = 0; i < count; i++) {
      const payload = makePayload(i);
      const row: LeakRow = {
        id: 100_000 + i,
        label: `EvtRow ${i}`,
        flag: false,
        tag: '',
        payload,
      };
      rows[i] = row;
      track(bucket, row);
      track(bucket, payload);
    }
    host.rows = rows;
    flush(host);

    const buttons = host.shadowRoot!.querySelectorAll('.row-btn');
    for (let i = 0; i < buttons.length; i++) {
      heldDetachedElements.push(buttons[i]);
    }
    (heldDetachedElements[0] as HTMLButtonElement).click();
    const clicksBeforeClear = rowClicks;

    // Clear the list; buttons remain strongly held externally but detached from DOM.
    host.rows = [];
    flush(host);

    (heldDetachedElements[0] as HTMLButtonElement).click();
    const clicksAfterClear = rowClicks;

    return {
      heldButtons: heldDetachedElements.length,
      trackedPayloads: buckets.get(bucket)?.length ?? 0,
      clicksBeforeClear,
      clicksAfterClear,
    };
  },

  runDetachedComponentEventsScenario(count: number) {
    const bucket = 'detached-component-events';
    buckets.delete(bucket);
    heldDetachedElements.length = 0;
    itemClicks = 0;
    const mount = getMount();
    mount.replaceChildren();

    const frag = document.createDocumentFragment();
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-item') as LeakItem;
      el.title = `evt-item-${i}`;
      el.payload = makePayload(i);
      frag.appendChild(el);
    }
    mount.appendChild(frag);

    const children = mount.children;
    for (let i = 0; i < children.length; i++) {
      const el = children[i] as LeakItem;
      flush(el);
      const btn = el.shadowRoot!.querySelector('.item-btn') as HTMLButtonElement;
      if (i === 0) btn.click();
      // Break DOM parent link so only an unremoved listener could retain host/payload.
      btn.remove();
      heldDetachedElements.push(btn);
      track(bucket, el);
      if (el.payload) track(bucket, el.payload);
      // Mix explicit $destroy and disconnectedCallback teardown.
      if ((i & 1) === 0) el.$destroy();
    }
    const clicksBeforeDestroy = itemClicks;
    mount.replaceChildren();

    // Note: odd-indexed elements tear down on the disconnectedCallback microtask;
    // clicking index 0 (already $destroy'd) verifies immediate listener removal.
    (heldDetachedElements[0] as HTMLButtonElement).click();
    const clicksAfterDestroy = itemClicks;

    return {
      heldButtons: heldDetachedElements.length,
      trackedHostsAndPayloads: buckets.get(bucket)?.length ?? 0,
      clicksBeforeDestroy,
      clicksAfterDestroy,
    };
  },

  runWRefToggleScenario(cycles: number) {
    const bucket = 'wref-toggle';
    buckets.delete(bucket);
    const host = getHost();
    let refsClearedEveryCycle = true;

    for (let i = 0; i < cycles; i++) {
      host.branchLabel = `ref-${i}`;
      host.showRefPanel = true;
      flush(host);
      if (host.panelEl) track(bucket, host.panelEl);
      else refsClearedEveryCycle = false;
      if (host.panelInputEl) track(bucket, host.panelInputEl);
      else refsClearedEveryCycle = false;

      host.showRefPanel = false;
      flush(host);
      if (host.panelEl !== undefined || host.panelInputEl !== undefined) {
        refsClearedEveryCycle = false;
      }
    }

    return {
      cycles,
      trackedRefs: buckets.get(bucket)?.length ?? 0,
      refsClearedEveryCycle,
    };
  },

  runWRefComponentTeardownScenario(count: number) {
    const bucket = 'wref-teardown';
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    const frag = document.createDocumentFragment();
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-item') as LeakItem;
      el.title = `wref-${i}`;
      el.showNote = true;
      el.note = `note-${i}`;
      frag.appendChild(el);
    }
    mount.appendChild(frag);

    const children = mount.children;
    const mounted = children.length;
    for (let i = 0; i < mounted; i++) {
      const el = children[i] as LeakItem;
      flush(el);
      track(bucket, el);
      if (el.btnEl) track(bucket, el.btnEl);
      if (el.noteEl) track(bucket, el.noteEl);
    }
    mount.replaceChildren();

    return {
      mounted,
      trackedRefsAndHosts: buckets.get(bucket)?.length ?? 0,
    };
  },

  collectTrimmedVirtualSsrRows() {
    buckets.delete('virtual-ssr-general');
    buckets.delete('virtual-ssr-leaf');
    let generalTrimmed = 0;
    let leafTrimmed = 0;
    for (const ref of initialVirtualGeneralRefs) {
      const el = ref.deref();
      if (!el || !el.isConnected) {
        generalTrimmed += 1;
        if (el) track('virtual-ssr-general', el);
      }
    }
    for (const ref of initialVirtualLeafRefs) {
      const el = ref.deref();
      if (!el || !el.isConnected) {
        leafTrimmed += 1;
        if (el) track('virtual-ssr-leaf', el);
      }
    }
    initialVirtualGeneralRefs.length = 0;
    initialVirtualLeafRefs.length = 0;
    return { generalTrimmed, leafTrimmed };
  },

  async openSingleLazyAndTrack() {
    const bucket = 'lazy-single';
    buckets.delete(bucket);
    const lazy = getLazy();
    lazy.message = 'lazy-open-1';
    lazy.open = true;
    await lazy.$whenRendered();

    const meta = _glz(LAZY_REGION_ID);
    const panel = lazy.shadowRoot!.querySelector('.lazy-panel');
    const input = lazy.lazyInputEl;
    if (panel) track(bucket, panel);
    if (input) track(bucket, input);

    return {
      registered: meta !== undefined,
      inputWired: input instanceof HTMLInputElement,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },

  closeSingleLazy() {
    const lazy = getLazy();
    lazy.open = false;
    flush(lazy);
    return { inputCleared: lazy.lazyInputEl === undefined };
  },

  async reopenAndCloseSingleLazy() {
    const lazy = getLazy();
    lazy.message = 'lazy-reopened';
    lazy.open = true;
    await lazy.$whenRendered();
    const reopened = lazy.shadowRoot!.querySelector('.lazy-msg')?.textContent === 'lazy-reopened'
      && lazy.lazyInputEl instanceof HTMLInputElement;
    lazy.open = false;
    flush(lazy);
    return {
      reopened,
      closedAgain: lazy.shadowRoot!.querySelector('.lazy-panel') === null
        && lazy.lazyInputEl === undefined,
    };
  },

  async runBulkLazyUnmountScenario(count: number) {
    const bucket = 'lazy-bulk-unmount';
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    // Ensure the static page-level <leak-lazy> is closed so it does not pin the pack.
    const staticLazy = getLazy();
    staticLazy.open = false;
    flush(staticLazy);

    const frag = document.createDocumentFragment();
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-lazy') as LeakLazy;
      el.message = `bulk-lazy-${i}`;
      el.payload = makePayload(i);
      el.open = true;
      frag.appendChild(el);
    }
    mount.appendChild(frag);

    const waits: Promise<void>[] = [];
    const children = mount.children;
    const mounted = children.length;
    for (let i = 0; i < mounted; i++) {
      waits.push((children[i] as LeakLazy).$whenRendered());
    }
    await Promise.all(waits);

    for (let i = 0; i < mounted; i++) {
      const el = children[i] as LeakLazy;
      track(bucket, el);
      if (el.payload) track(bucket, el.payload);
      const panel = el.shadowRoot!.querySelector('.lazy-panel');
      if (panel) track(bucket, panel);
      if (el.lazyInputEl) track(bucket, el.lazyInputEl);
    }

    // Disconnect all lazy hosts while their lazy regions are open.
    mount.replaceChildren();

    return {
      mounted,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },

  async runSSRStateLeaseScenario() {
    const bucket = 'ssr-state-lease';
    buckets.delete(bucket);
    const bag = window.__webui ??= {};
    let stateObj: Record<string, unknown> | undefined = {
      blob: new Uint8Array(64 * 1024),
      marker: 'leased-ssr-state',
    };
    bag.state = stateObj;
    track(bucket, stateObj);
    track(bucket, stateObj.blob as object);

    let finishChunk!: () => void;
    const chunkPromise = new Promise<void>((resolve) => { finishChunk = resolve; });
    retainSSRState(chunkPromise, 5_000);
    // Simulate startup hydration completion firing while async chunk is still in flight.
    releaseSSRBootstrapState();
    const visibleWhileLeased = getSSRState<string>('marker') === 'leased-ssr-state';

    stateObj = undefined;
    finishChunk();
    await chunkPromise;
    await new Promise<void>((resolve) => queueMicrotask(resolve));
    const clearedAfterRelease = getSSRState() === undefined && bag.state === undefined;

    return {
      visibleWhileLeased,
      clearedAfterRelease,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },

  async runRenderAndHydrationWaitsScenario(count: number) {
    const bucket = 'when-rendered-hydrated';
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    // 1. Pre-mount $whenHydrated() resolves once connected.
    const preEl = document.createElement('leak-item') as LeakItem;
    const prePayload = makePayload(999_001);
    preEl.payload = prePayload;
    const preWait = preEl.$whenHydrated(() => preEl.isConnected && Boolean(prePayload));
    mount.appendChild(preEl);
    const preMountHydrated = (await preWait) === true;
    track(bucket, preEl);
    track(bucket, prePayload);

    // 2. 400 concurrent $whenRendered() waits that resolve, then 400 abandoned waits + pre-mount unmounted waits.
    const settledWaits: Promise<number | undefined>[] = [];
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-item') as LeakItem;
      const payload = makePayload(i);
      el.payload = payload;
      mount.appendChild(el);
      el.title = `wait-${i}`;
      settledWaits.push(el.$whenRendered(() => payload.id));
      track(bucket, el);
      track(bucket, payload);
    }
    const resolved = await Promise.all(settledWaits);

    // Open fresh waits and immediately disconnect so completionsByRoot / callbacks / waiters release cleanly.
    const children = Array.from(mount.children) as LeakItem[];
    for (let i = 0; i < children.length; i++) {
      const el = children[i];
      el.title = `abandoned-${i}`;
      const cap = makePayload(500_000 + i);
      track(bucket, cap);
      void el.$whenRendered();
      void el.$whenRendered(() => cap.id);
    }
    // Also create detached unmounted whenHydrated() waits that never connect.
    for (let i = 0; i < 50; i++) {
      const orphan = document.createElement('leak-item') as LeakItem;
      const cap = makePayload(600_000 + i);
      track(bucket, orphan);
      track(bucket, cap);
      void whenHydrated(orphan, () => cap.id);
    }
    mount.replaceChildren();

    return {
      resolvedWaits: resolved.length,
      preMountHydrated,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },

  async runI18nCollectScenario(count: number) {
    const bucket = 'i18n-collect';
    buckets.delete(bucket);

    if (!i18nConfigured) {
      i18nConfigured = true;
      configureI18n({
        locale: 'en',
        load: (id) => ({
          id,
          locale: 'en',
          messages: [`Static-${id}`, ['Row ', 0, '']],
        }),
      });
    }

    const keepId = 'i18n-keep';
    const transientIds: string[] = new Array(count);
    for (let i = 0; i < count; i++) transientIds[i] = `i18n-transient-${i}`;

    await prepareI18n([keepId, ...transientIds]);

    const keepScope = _is(keepId);
    const noopBlock = _stb(0);

    for (let i = 0; i < count; i++) {
      const s = _is(transientIds[i]);
      if (s.m) track(bucket, s.m);

      const htmlBox: AotHtmlBox = {
        h: '<div>\u200b</div>',
        i(frag) {
          track(bucket, frag);
          _ii(frag, [[1, 0, _ix(s, 0)]]);
        },
      };
      const leafBox: AotHtmlBox = {
        h: '<li><span></span><small>\u200b</small></li>',
        i(frag) {
          track(bucket, frag);
          _ii(frag, [[3, 0, _ix(s, 0)]]);
        },
      };

      _rlz(`i18n-leak-reg-${i}`, noopBlock, [htmlBox, leafBox]);
      _clf(htmlBox, document, null, 0);
      const leafProto = _il(s, leafBox, [0, ~1], [1]);
      track(bucket, leafProto);
    }

    const evicted = collectI18n(new Set([keepId]));
    return {
      evicted,
      keepOk: _ix(keepScope, 0) === `Static-${keepId}`,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },

  runSignalAndCleanupScenario(count: number) {
    const bucket = 'signal-cleanup';
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    let pings = 0;
    let cleanupsRan = 0;
    const frag = document.createDocumentFragment();
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-item') as LeakItem;
      const payload = makePayload(700_000 + i);
      el.title = `sig-${i}`;
      el.onSignalConnect = (sig) => {
        track(bucket, sig);
        const listener = () => {
          void payload.bytes.byteLength;
          pings += 1;
        };
        window.addEventListener('webui-leak-signal-ping', listener, { signal: sig });
        return () => {
          void payload.id;
          cleanupsRan += 1;
        };
      };
      track(bucket, el);
      track(bucket, payload);
      frag.appendChild(el);
    }
    mount.appendChild(frag);
    const mounted = mount.children.length;

    window.dispatchEvent(new Event('webui-leak-signal-ping'));
    const pingsWhileMounted = pings;

    mount.replaceChildren();
    window.dispatchEvent(new Event('webui-leak-signal-ping'));
    const pingsAfterDisconnect = pings;

    return {
      mounted,
      pingsWhileMounted,
      pingsAfterDisconnect,
      cleanupsRan,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },

  runGlobalListenersLeakScenario(count: number) {
    const bucket = 'global-listeners-disconnect';
    buckets.delete(bucket);
    globalEventsFired = 0;
    const mount = getMount();
    mount.replaceChildren();

    const frag = document.createDocumentFragment();
    for (let i = 0; i < count; i++) {
      const el = document.createElement('leak-global') as LeakGlobal;
      el.label = `g-${i}`;
      el.open = true;
      el.payload = makePayload(i);
      frag.appendChild(el);
    }
    mount.appendChild(frag);

    for (let i = 0; i < mount.children.length; i++) {
      const el = mount.children[i] as LeakGlobal;
      flush(el);
      track(bucket, el);
      if (el.payload) track(bucket, el.payload);
      const panel = el.shadowRoot?.querySelector('.global-panel');
      if (panel) track(bucket, panel);
    }

    // Dispatch once while mounted -> every host receives resize + keydown.
    window.dispatchEvent(new Event('resize'));
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    const firedWhileMounted = globalEventsFired;

    // Disconnect all hosts and IMMEDIATELY dispatch global events BEFORE drainDestroy runs.
    mount.replaceChildren();
    window.dispatchEvent(new Event('resize'));
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    const firedAfterSyncDisconnect = globalEventsFired;

    return {
      mounted: count,
      tracked: buckets.get(bucket)?.length ?? 0,
      firedWhileMounted,
      firedAfterSyncDisconnect,
    };
  },

  runGlobalIfToggleLeakScenario(cycles: number) {
    const bucket = 'global-if-toggle';
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    const el = document.createElement('leak-global') as LeakGlobal;
    mount.appendChild(el);
    flush(el);

    for (let i = 0; i < cycles; i++) {
      el.label = `cycle-${i}`;
      el.open = true;
      flush(el);
      const panel = el.shadowRoot?.querySelector('.global-panel');
      if (panel) track(bucket, panel);
      el.open = false;
      flush(el);
    }

    // Verify closed `<if>` listeners no longer fire, while root `@window:resize` still fires once.
    globalEventsFired = 0;
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    window.dispatchEvent(new Event('blur'));
    const firedForClosedIf = globalEventsFired;
    window.dispatchEvent(new Event('resize'));
    const firedForRoot = globalEventsFired;

    mount.replaceChildren();
    return {
      cycles,
      tracked: buckets.get(bucket)?.length ?? 0,
      firedForClosedIf,
      firedForRoot,
    };
  },

  async runVirtualSupersededJumpLeakScenario(hosts: number, jumpsPerHost: number) {
    const bucket = 'virtual-jump-waits';
    buckets.delete(bucket);
    const mount = getMount();
    mount.replaceChildren();

    let settledFalse = 0;
    const allJumps: Promise<void>[] = [];
    for (let h = 0; h < hosts; h++) {
      const el = document.createElement('leak-virtual-if') as LeakVirtualIf;
      el.showVirtual = true;
      el.virtualRows = Array.from({ length: 80 }, (_, i) => ({
        id: h * 1000 + i,
        label: `Row ${i}`,
        flag: (i & 1) === 0,
      }));
      mount.appendChild(el);
      flush(el);
      track(bucket, el);
      for (const row of el.shadowRoot!.querySelectorAll('.vrow-general, .vrow-leaf')) {
        track(bucket, row);
      }

      // Queue a real pending observable render on the host so $whenRendered() stays open
      // inside render-completion while $scrollToIndex is repeatedly superseded.
      el.virtualRows = Array.from({ length: 80 }, (_, i) => ({
        id: h * 1000 + i,
        label: `Row ${i} updated`,
        flag: (i & 1) === 1,
      }));
      for (let j = 0; j < jumpsPerHost; j++) {
        const cap = makePayload(800_000 + h * 100 + j);
        track(bucket, cap);
        const jp = el.$scrollToIndex(10 + (j % 60), { align: 'start', behavior: 'instant' });
        track(bucket, jp);
        allJumps.push(jp.then((ok) => {
          void cap.bytes.byteLength;
          if (!ok) settledFalse += 1;
        }));
      }

      el.remove();
      el.$destroy();
    }

    await Promise.all(allJumps);
    mount.replaceChildren();
    return {
      mounted: hosts,
      settledFalse,
      tracked: buckets.get(bucket)?.length ?? 0,
    };
  },
};
