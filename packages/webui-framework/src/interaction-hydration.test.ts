// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  installInteractionHydration,
  isInteractionReplay,
  wakeInteractionHydration,
} from './interaction-hydration.js';

type FakeMouseEventInit = EventInit & Partial<Pick<
  MouseEvent,
  'altKey' | 'button' | 'ctrlKey' | 'metaKey' | 'shiftKey'
>>;

class FakeMouseEvent extends Event {
  readonly altKey: boolean;
  readonly button: number;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly shiftKey: boolean;

  constructor(type: string, init: FakeMouseEventInit = {}) {
    super(type, init);
    this.altKey = init.altKey ?? false;
    this.button = init.button ?? 0;
    this.ctrlKey = init.ctrlKey ?? false;
    this.metaKey = init.metaKey ?? false;
    this.shiftKey = init.shiftKey ?? false;
  }
}

class FakeElement extends EventTarget {
  appClicks = 0;
  isConnected = true;
  markerRemoved = false;
  shadowRoot?: {
    querySelectorAll(selector: string): FakeElement[];
  };
  readonly ownerDocument = {
    defaultView: { MouseEvent: FakeMouseEvent },
  };

  click(init: FakeMouseEventInit = {}): FakeMouseEvent {
    const event = new FakeMouseEvent('click', {
      bubbles: true,
      cancelable: true,
      ...init,
    });
    this.dispatchEvent(event);
    return event;
  }

  removeAttribute(name: string): void {
    if (name === 'data-webui-interaction') this.markerRemoved = true;
  }
}

function install(
  root: FakeElement,
  load: () => Promise<unknown>,
  onError?: (error: unknown) => void,
): () => void {
  return installInteractionHydration({
    load,
    onError,
    root: root as unknown as Element,
  });
}

async function settle(): Promise<void> {
  await new Promise<void>((resolve) => setImmediate(resolve));
}

test('loads once and replays on the composed-path target', async () => {
  const root = new FakeElement();
  const target = new FakeElement();
  let loads = 0;
  let replayed = false;
  target.addEventListener('click', (event) => {
    target.appClicks++;
    replayed = isInteractionReplay(event);
  });

  install(root, async () => {
    loads++;
  });

  const click = new FakeMouseEvent('click', {
    bubbles: true,
    cancelable: true,
  });
  Object.defineProperty(click, 'composedPath', {
    value: () => [target, root],
  });
  root.dispatchEvent(click);
  await settle();

  assert.equal(click.defaultPrevented, true);
  assert.equal(loads, 1);
  assert.equal(target.appClicks, 1);
  assert.equal(replayed, true);
});

test('discovers and consumes one compiler-marked root', async () => {
  const root = new FakeElement();
  const previousDocument = globalThis.document;
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: { querySelectorAll: () => [root] },
  });
  try {
    let loads = 0;
    const first = installInteractionHydration({
      load: async () => {
        loads++;
      },
    });
    assert.equal(
      installInteractionHydration({ load: async () => undefined }),
      first,
    );
    first();
    installInteractionHydration({
      load: async () => {
        loads++;
      },
    });
    await wakeInteractionHydration();
    await settle();
    assert.equal(loads, 1);
    assert.equal(root.markerRemoved, true);
  } finally {
    root.isConnected = false;
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: previousDocument,
    });
  }
});

test('discovers a compiler-marked root inside open Shadow DOM', async () => {
  const host = new FakeElement();
  const root = new FakeElement();
  host.shadowRoot = {
    querySelectorAll: (selector) =>
      selector === '[data-webui-interaction]' || selector === '*'
        ? [root]
        : [],
  };
  const previousDocument = globalThis.document;
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: {
      querySelectorAll: (selector: string) => selector === '*' ? [host] : [],
    },
  });
  try {
    let loads = 0;
    installInteractionHydration({
      load: async () => {
        loads++;
      },
    });
    await wakeInteractionHydration();
    assert.equal(loads, 1);
    assert.equal(root.markerRemoved, true);
  } finally {
    root.isConnected = false;
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: previousDocument,
    });
  }
});

test('wake signals share one load without hover or cancellation', async () => {
  const root = new FakeElement();
  let release!: () => void;
  let loads = 0;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  install(root, () => {
    loads++;
    return pending;
  });

  root.dispatchEvent(new Event('pointerover'));
  await settle();
  assert.equal(loads, 0);

  for (const type of ['pointerdown', 'focusin', 'keydown']) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    root.dispatchEvent(event);
    assert.equal(event.defaultPrevented, false);
  }
  const click = root.click();
  assert.equal(click.defaultPrevented, true);
  release();
  await pending;
  await settle();
  assert.equal(loads, 1);
});

test('ineligible clicks pass through while loading', async () => {
  const root = new FakeElement();
  let release!: () => void;
  let loads = 0;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  install(root, () => {
    loads++;
    return pending;
  });
  root.addEventListener('click', () => {
    root.appClicks++;
  });

  const modified = root.click({ ctrlKey: true });
  const cancelled = new FakeMouseEvent('click', { cancelable: true });
  cancelled.preventDefault();
  root.dispatchEvent(cancelled);
  const generic = new Event('click', { cancelable: true });
  root.dispatchEvent(generic);
  release();
  await settle();

  assert.equal(modified.defaultPrevented, false);
  assert.equal(cancelled.defaultPrevented, true);
  assert.equal(generic.defaultPrevented, false);
  assert.equal(loads, 1);
  assert.equal(root.appClicks, 3);
});

test('failure replay bypasses a same-root replacement boundary', async () => {
  const root = new FakeElement();
  const failure = new Error('chunk unavailable');
  let replacementLoads = 0;
  let reported: unknown;
  install(root, async () => {
    throw failure;
  }, (error) => {
    reported = error;
    install(root, async () => {
      replacementLoads++;
    });
  });
  root.addEventListener('click', () => {
    root.appClicks++;
  });

  root.click();
  await settle();

  assert.equal(reported, failure);
  assert.equal(replacementLoads, 0);
  assert.equal(root.appClicks, 1);
});

test('replay still waits for an unvisited nested boundary', async () => {
  const outer = new FakeElement();
  const inner = new FakeElement();
  let innerLoads = 0;
  install(outer, async () => undefined);
  install(inner, async () => {
    innerLoads++;
  });
  inner.addEventListener('click', () => {
    inner.appClicks++;
  });

  const click = new FakeMouseEvent('click', { cancelable: true });
  Object.defineProperty(click, 'composedPath', {
    value: () => [inner, outer],
  });
  outer.dispatchEvent(click);
  await settle();

  assert.equal(innerLoads, 1);
  assert.equal(inner.appClicks, 1);
});

test('disposal, deduplication, and reinstallation share one lifecycle', async () => {
  const root = new FakeElement();
  let loads = 0;
  const first = install(root, async () => {
    loads++;
  });
  assert.equal(install(root, async () => undefined), first);
  first();
  root.click();
  await settle();
  assert.equal(loads, 0);

  install(root, async () => {
    loads++;
  });
  root.click();
  await settle();
  install(root, async () => {
    loads++;
  });
  root.click();
  await settle();
  assert.equal(loads, 2);
});

test('a throwing error callback cannot block fallback replay', async () => {
  const root = new FakeElement();
  const previousConsoleError = console.error;
  let loggedErrors = 0;
  console.error = () => {
    loggedErrors++;
  };
  try {
    install(root, async () => {
      throw new Error('chunk unavailable');
    }, () => {
      throw new Error('reporter unavailable');
    });
    root.addEventListener('click', () => {
      root.appClicks++;
    });
    root.click();
    await settle();

    assert.equal(root.appClicks, 1);
    assert.equal(loggedErrors, 1);
  } finally {
    console.error = previousConsoleError;
  }
});

test('coalesces pre-hydration input and change edits without cancelling native behavior', async () => {
  const root = new FakeElement();
  const input = new FakeElement();
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  const received: Array<{ type: string; replayed: boolean }> = [];

  install(root, async () => {
    await gate;
    input.addEventListener('input', (e) => {
      received.push({ type: e.type, replayed: isInteractionReplay(e) });
    });
    input.addEventListener('change', (e) => {
      received.push({ type: e.type, replayed: isInteractionReplay(e) });
    });
  });

  for (let i = 0; i < 3; i++) {
    const ev = new Event('input', { bubbles: true, cancelable: true, composed: true });
    Object.defineProperty(ev, 'composedPath', { value: () => [input, root] });
    root.dispatchEvent(ev);
    assert.equal(ev.defaultPrevented, false);
  }
  const ch = new Event('change', { bubbles: true, cancelable: true });
  Object.defineProperty(ch, 'composedPath', { value: () => [input, root] });
  root.dispatchEvent(ch);
  assert.equal(ch.defaultPrevented, false);

  release();
  await settle();
  await settle();

  assert.deepEqual(received, [
    { type: 'input', replayed: true },
    { type: 'change', replayed: true },
  ]);
});

test('captures and replays non-composed change from open shadowRoot and cleans up listener on completion', async () => {
  const root = new FakeElement();
  const input = new FakeElement();
  let shadowListeners = 0;
  const shadowRoot = Object.assign(new EventTarget(), {
    nodeType: 11,
    host: root,
    querySelectorAll: () => [],
  });
  const origAdd = shadowRoot.addEventListener.bind(shadowRoot);
  const origRemove = shadowRoot.removeEventListener.bind(shadowRoot);
  shadowRoot.addEventListener = (...args: Parameters<EventTarget['addEventListener']>) => {
    if (args[0] === 'change') shadowListeners++;
    origAdd(...args);
  };
  shadowRoot.removeEventListener = (...args: Parameters<EventTarget['removeEventListener']>) => {
    if (args[0] === 'change') shadowListeners--;
    origRemove(...args);
  };
  root.shadowRoot = shadowRoot;

  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  const changes: boolean[] = [];

  install(root, async () => {
    await gate;
    input.addEventListener('change', (e) => {
      changes.push(isInteractionReplay(e));
    });
  });
  assert.equal(shadowListeners, 1, 'root.shadowRoot change listener attached while boundary is active');

  // Non-composed change stops at shadowRoot (never reaches host root).
  const ch = new Event('change', { bubbles: true, composed: false });
  Object.defineProperty(ch, 'composedPath', { value: () => [input, shadowRoot] });
  shadowRoot.dispatchEvent(ch);

  release();
  await settle();
  await settle();

  assert.deepEqual(changes, [true]);
  assert.equal(shadowListeners, 0, 'shadowRoot change listener removed after load completes');
});

test('late first interaction after early getSSRState() and 15s lease timeout retains SSR state until hydration completes', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const prevHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
  const prevWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const prevDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
  try {
    if (!prevHtml) Object.defineProperty(globalThis, 'HTMLElement', { value: FakeElement, configurable: true, writable: true });
    let dataElRemoved = false;
    const dataEl = {
      textContent: JSON.stringify({ state: { greeting: 'from-ssr' } }),
      remove() { dataElRemoved = true; },
    };
    const bag: Record<string, unknown> = {};
    Object.defineProperty(globalThis, 'window', {
      value: { __webui: bag },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'document', {
      value: {
        readyState: 'complete',
        getElementById: (id: string) => (id === 'webui-data' && !dataElRemoved ? dataEl : null),
      },
      configurable: true,
      writable: true,
    });

    const { getSSRState, retainSSRState, releaseSSRBootstrapState } = await import('./element.js');
    const root = new FakeElement();
    let hydratedValue: unknown;
    install(root, async () => {
      hydratedValue = (window.__webui?.state as { greeting?: string } | undefined)?.greeting;
      releaseSSRBootstrapState();
    });

    // Early read + concurrent retainSSRState() lease before any interaction.
    assert.equal(getSSRState('greeting'), 'from-ssr');
    assert.equal(dataElRemoved, true);
    retainSSRState(undefined, 20_000);

    // Interaction lease expires at 15s, then retainSSRState() expires at 20s as the last `_sl` holder:
    // the armed interaction boundary must still prevent timed-out deletion of unconsumed SSR state.
    t.mock.timers.tick(15_000);
    assert.equal(bag._sl, 1);
    assert.deepEqual(bag.state, { greeting: 'from-ssr' });
    t.mock.timers.tick(5_000);
    assert.equal(bag._sl, undefined, 'lease count cleared after both leases expire');
    assert.deepEqual(bag.state, { greeting: 'from-ssr' }, 'unconsumed SSR state must survive until armed interaction boundary hydrates');

    root.click();
    await settle();
    assert.equal(hydratedValue, 'from-ssr', 'late interaction mount must still see SSR state');
    assert.equal(bag.state, undefined, 'SSR state is released once hydration completes');
    assert.equal(bag._ic, undefined, 'interaction boundary count cleared after load');
  } finally {
    t.mock.timers.reset();
    if (prevHtml) Object.defineProperty(globalThis, 'HTMLElement', prevHtml);
    else Reflect.deleteProperty(globalThis, 'HTMLElement');
    if (prevWindow) Object.defineProperty(globalThis, 'window', prevWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (prevDocument) Object.defineProperty(globalThis, 'document', prevDocument);
    else Reflect.deleteProperty(globalThis, 'document');
  }
});

test('replays edits in last-edit order, preserves InputEvent payload, and deduplicates nested boundaries', async () => {
  class FakeInputEvent extends Event {
    readonly data: string | null;
    readonly inputType: string;
    readonly isComposing: boolean;

    constructor(
      type: string,
      init: EventInit & { data?: string | null; inputType?: string; isComposing?: boolean } = {},
    ) {
      super(type, init);
      this.data = init.data ?? null;
      this.inputType = init.inputType ?? '';
      this.isComposing = init.isComposing ?? false;
    }
  }

  const outer = new FakeElement();
  const inner = new FakeElement();
  const inputA = Object.assign(new FakeElement(), {
    ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
  });
  const inputB = Object.assign(new FakeElement(), {
    ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
  });

  let releaseOuter!: () => void;
  let releaseInner!: () => void;
  const gateOuter = new Promise<void>((r) => { releaseOuter = r; });
  const gateInner = new Promise<void>((r) => { releaseInner = r; });
  let outerLoads = 0;
  let innerLoads = 0;
  const log: Array<{ target: string; data: string | null; inputType: string; isComposing: boolean; replayed: boolean }> = [];

  install(outer, async () => {
    outerLoads++;
    await gateOuter;
  });
  install(inner, async () => {
    innerLoads++;
    await gateInner;
    inputA.addEventListener('input', (e) => {
      const ie = e as FakeInputEvent;
      log.push({ target: 'A', data: ie.data, inputType: ie.inputType, isComposing: ie.isComposing, replayed: isInteractionReplay(e) });
    });
    inputB.addEventListener('input', (e) => {
      const ie = e as FakeInputEvent;
      log.push({ target: 'B', data: ie.data, inputType: ie.inputType, isComposing: ie.isComposing, replayed: isInteractionReplay(e) });
    });
  });

  // Simulate nested capture: same native event passes through outer then inner without being cancelled.
  const dispatchNested = (target: FakeElement, data: string, inputType: string, isComposing = false): void => {
    const ev = new FakeInputEvent('input', { bubbles: true, cancelable: true, composed: true, data, inputType, isComposing });
    Object.defineProperty(ev, 'composedPath', { value: () => [target, inner, outer] });
    outer.dispatchEvent(ev);
    inner.dispatchEvent(ev);
    assert.equal(ev.defaultPrevented, false);
  };

  dispatchNested(inputA, 'x', 'insertText');
  dispatchNested(inputB, 'y', 'insertText');
  dispatchNested(inputA, 'z', 'insertCompositionText', true);

  releaseOuter();
  await settle();
  assert.equal(log.length, 0, 'must wait until both outer and inner boundaries finish loading');

  releaseInner();
  await settle();
  await settle();

  assert.equal(outerLoads, 1);
  assert.equal(innerLoads, 1);
  assert.deepEqual(log, [
    { target: 'B', data: 'y', inputType: 'insertText', isComposing: false, replayed: true },
    { target: 'A', data: 'z', inputType: 'insertCompositionText', isComposing: true, replayed: true },
  ]);
});

test('interaction hydration releases its SSR state lease on safety timeout without disabling later clicks', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const prevWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  let released = 0;
  const bag: { state?: Record<string, unknown>; _sl?: number; _rb?: () => void } = {
    state: { k: 'v' },
    _rb() {
      released++;
      delete bag.state;
    },
  };
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    writable: true,
    value: { __webui: bag },
  });
  try {
    const root = new FakeElement();
    let loads = 0;
    install(root, async () => { loads++; });
    assert.equal(bag._sl, 1, 'boundary acquires an SSR state lease while state is live');

    t.mock.timers.tick(15_000);
    assert.equal(bag._sl, undefined, 'safety timeout releases _sl without waiting for interaction');
    assert.equal(bag.state, undefined, 'bootstrap state releases when the last lease times out');
    assert.equal(released, 1);

    // Boundary listeners must remain active after the state lease expires.
    root.click();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(loads, 1, 'interaction boundary still hydrates when clicked after lease timeout');
  } finally {
    t.mock.timers.reset();
    if (prevWindow) Object.defineProperty(globalThis, 'window', prevWindow);
    else Reflect.deleteProperty(globalThis, 'window');
  }
});

test('disposing a loading boundary releases its pending edit ownership immediately and ignores late settlement', async () => {
  // 1. Nested boundaries: surviving inner settles first, then outer is disposed while its loader stays pending.
  const outer = new FakeElement();
  const inner = new FakeElement();
  const inputA = new FakeElement();
  const inputB = new FakeElement();

  let releaseOuter!: () => void;
  let releaseInner!: () => void;
  const gateOuter = new Promise<void>((r) => { releaseOuter = r; });
  const gateInner = new Promise<void>((r) => { releaseInner = r; });
  const replayedOrder: string[] = [];

  const disposeOuter = install(outer, () => gateOuter);
  install(inner, async () => {
    await gateInner;
    inputA.addEventListener('input', (e) => { if (isInteractionReplay(e)) replayedOrder.push('A'); });
    inputB.addEventListener('input', (e) => { if (isInteractionReplay(e)) replayedOrder.push('B'); });
  });

  const dispatchNested = (target: FakeElement): void => {
    const ev = new Event('input', { bubbles: true, cancelable: true, composed: true });
    Object.defineProperty(ev, 'composedPath', { value: () => [target, inner, outer] });
    outer.dispatchEvent(ev);
    inner.dispatchEvent(ev);
  };

  dispatchNested(inputA);
  dispatchNested(inputB);
  dispatchNested(inputA);

  // Inner resolves first; replay waits while outer is still live.
  releaseInner();
  await settle();
  assert.deepEqual(replayedOrder, []);

  // Disposing outer releases only outer's pending counts so inner receives B -> A immediately.
  disposeOuter();
  await settle();
  assert.deepEqual(replayedOrder, ['B', 'A']);

  // Late settlement of the disposed outer loader must be a no-op (no duplicate replay).
  releaseOuter();
  await settle();
  assert.deepEqual(replayedOrder, ['B', 'A']);

  // 1b. Nested boundaries: outer is disposed BEFORE inner settles -> inner still replays once on settle.
  const outer2 = new FakeElement();
  const inner2 = new FakeElement();
  const inputD = new FakeElement();
  let releaseOuter2!: () => void;
  let releaseInner2!: () => void;
  const gateOuter2 = new Promise<void>((r) => { releaseOuter2 = r; });
  const gateInner2 = new Promise<void>((r) => { releaseInner2 = r; });
  let inner2Replays = 0;

  const disposeOuter2 = install(outer2, () => gateOuter2);
  install(inner2, async () => {
    await gateInner2;
    inputD.addEventListener('input', (e) => { if (isInteractionReplay(e)) inner2Replays++; });
  });
  const evD = new Event('input', { bubbles: true, cancelable: true, composed: true });
  Object.defineProperty(evD, 'composedPath', { value: () => [inputD, inner2, outer2] });
  outer2.dispatchEvent(evD);
  inner2.dispatchEvent(evD);

  disposeOuter2();
  await settle();
  assert.equal(inner2Replays, 0, 'must still wait for surviving inner boundary');

  releaseInner2();
  await settle();
  assert.equal(inner2Replays, 1, 'surviving inner boundary replays immediately on settle');

  releaseOuter2();
  await settle();
  assert.equal(inner2Replays, 1, 'late settlement of disposed outer2 loader is a no-op');

  // 2. Single boundary disposed mid-load, then a fresh boundary installed on the same root
  //    must not inherit the obsolete loader's pending wait.
  const reusedRoot = new FakeElement();
  const inputC = new FakeElement();
  let releaseStale!: () => void;
  let releaseFresh!: () => void;
  const staleGate = new Promise<void>((r) => { releaseStale = r; });
  const freshGate = new Promise<void>((r) => { releaseFresh = r; });
  let freshReplays = 0;

  const disposeStale = install(reusedRoot, () => staleGate);
  const ev1 = new Event('input', { bubbles: true, cancelable: true, composed: true });
  Object.defineProperty(ev1, 'composedPath', { value: () => [inputC, reusedRoot] });
  reusedRoot.dispatchEvent(ev1);
  disposeStale();

  install(reusedRoot, async () => {
    await freshGate;
    inputC.addEventListener('input', (e) => { if (isInteractionReplay(e)) freshReplays++; });
  });
  const ev2 = new Event('input', { bubbles: true, cancelable: true, composed: true });
  Object.defineProperty(ev2, 'composedPath', { value: () => [inputC, reusedRoot] });
  reusedRoot.dispatchEvent(ev2);

  releaseFresh();
  await settle();
  assert.equal(freshReplays, 1, 'fresh installation replays without waiting for disposed loader');

  releaseStale();
  await settle();
  assert.equal(freshReplays, 1, 'late settlement of disposed loader is a no-op');
});

test('retains SSR bootstrap state while an interaction boundary is active and releases on wake or dispose', async () => {
  const prevWin = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const bag: Record<string, unknown> = { state: { greeting: 'hi' } };
  let released = 0;
  bag._rb = () => {
    if (!bag._sl) {
      delete bag.state;
      released++;
    }
  };
  Object.defineProperty(globalThis, 'window', {
    value: { __webui: bag },
    configurable: true,
    writable: true,
  });
  try {
    const rootA = new FakeElement();
    const rootB = new FakeElement();
    const disposeA = install(rootA, async () => undefined);
    const disposeB = install(rootB, async () => undefined);
    assert.equal(bag._sl, 2);

    disposeA();
    assert.equal(bag._sl, 1);
    assert.equal(released, 0);
    assert.deepEqual(bag.state, { greeting: 'hi' });

    rootB.click();
    await settle();
    assert.equal(bag._sl, undefined);
    assert.equal(released, 1);
    assert.equal(bag.state, undefined);
    disposeB();
  } finally {
    if (prevWin) Object.defineProperty(globalThis, 'window', prevWin);
    else Reflect.deleteProperty(globalThis, 'window');
  }
});

test('bounds pending subscriptions to one per control per installation across repeated edits', async () => {
  class FakeInputEvent extends Event {
    readonly data: string | null;
    constructor(type: string, init: EventInit & { data?: string | null } = {}) {
      super(type, init);
      this.data = init.data ?? null;
    }
  }

  const outer = new FakeElement();
  const inner = new FakeElement();
  const sliderA = Object.assign(new FakeElement(), {
    ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
  });
  const sliderB = Object.assign(new FakeElement(), {
    ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
  });

  let releaseOuter!: () => void;
  let releaseInner!: () => void;
  const gateOuter = new Promise<void>((r) => { releaseOuter = r; });
  const gateInner = new Promise<void>((r) => { releaseInner = r; });
  const log: Array<{ target: string; data: string | null }> = [];

  const disposeOuter = install(outer, () => gateOuter);
  install(inner, async () => {
    await gateInner;
    sliderA.addEventListener('input', (e) => {
      if (isInteractionReplay(e)) log.push({ target: 'A', data: (e as FakeInputEvent).data });
    });
    sliderB.addEventListener('input', (e) => {
      if (isInteractionReplay(e)) log.push({ target: 'B', data: (e as FakeInputEvent).data });
    });
  });

  const fire = (target: FakeElement, data: string): void => {
    const ev = new FakeInputEvent('input', { bubbles: true, cancelable: true, composed: true, data });
    Object.defineProperty(ev, 'composedPath', { value: () => [target, inner, outer] });
    outer.dispatchEvent(ev);
    inner.dispatchEvent(ev);
  };

  // First edit per control subscribes once per nested installation.
  fire(sliderA, 'a0');
  fire(sliderB, 'b0');

  // Subsequent repeated edits (simulating range-thumb drag) must attach zero additional Promise reactions.
  let extraThenCalls = 0;
  const origThen = Promise.prototype.then;
  Promise.prototype.then = (function (this: Promise<unknown>, ...args: unknown[]) {
    extraThenCalls++;
    return origThen.apply(this, args as Parameters<typeof origThen>);
  }) as typeof origThen;
  try {
    for (let i = 1; i <= 25; i++) fire(sliderA, `a${i}`);
    for (let i = 1; i <= 5; i++) fire(sliderB, `b${i}`);
    for (let i = 26; i <= 40; i++) fire(sliderA, `a${i}`);
  } finally {
    Promise.prototype.then = origThen;
  }

  assert.equal(extraThenCalls, 0, 'repeated edits on pending controls must not attach extra Promise reactions');

  // Disposing outer releases only outer's contribution; surviving inner replays B -> A with latest payloads.
  releaseInner();
  await settle();
  assert.deepEqual(log, []);

  disposeOuter();
  await settle();
  assert.deepEqual(log, [
    { target: 'B', data: 'b5' },
    { target: 'A', data: 'a40' },
  ]);

  releaseOuter();
  await settle();
  assert.equal(log.length, 2, 'late settlement of disposed outer loader is a no-op');
});
