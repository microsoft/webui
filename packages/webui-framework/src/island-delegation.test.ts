// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  installIslandDelegation,
  isIslandReplay,
} from './island-delegation.js';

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

class FakeNode extends EventTarget {
  readonly localName: string;
  readonly ownerDocument = {
    defaultView: { MouseEvent: FakeMouseEvent },
  };

  constructor(tag: string) {
    super();
    this.localName = tag;
  }
}

async function settle(): Promise<void> {
  await new Promise<void>((resolve) => setImmediate(resolve));
}

test('installIslandDelegation loads only the interacted island, replays primary click, and auto-tears down', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  const mockWindow: Record<string, unknown> = {};
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: mockWindow },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    const islandA = new FakeNode('like-button');
    const buttonA = new FakeNode('button');
    const islandB = new FakeNode('comment-box');
    const buttonB = new FakeNode('button');

    let loadsA = 0;
    let loadsB = 0;
    let clicksA = 0;
    let clicksB = 0;
    let replayedA = false;
    let replayedB = false;

    buttonA.addEventListener('click', (e) => {
      clicksA++;
      replayedA = isIslandReplay(e);
    });
    buttonB.addEventListener('click', (e) => {
      clicksB++;
      replayedB = isIslandReplay(e);
    });

    const handle = installIslandDelegation(
      {
        'like-button': async () => {
          loadsA++;
          defined.set('like-button', class {} as unknown as CustomElementConstructor);
        },
        'comment-box': async () => {
          loadsB++;
          defined.set('comment-box', class {} as unknown as CustomElementConstructor);
        },
      },
      { root: doc as unknown as Document },
    );

    const exclusions = (mockWindow.__webui as { templateHostExclusions?: Set<string> })
      ?.templateHostExclusions;
    assert.ok(exclusions?.has('like-button'));
    assert.ok(exclusions?.has('comment-box'));

    // Click inside island A only: island B must NOT load.
    const clickA = new FakeMouseEvent('click', { bubbles: true, cancelable: true });
    Object.defineProperty(clickA, 'composedPath', {
      value: () => [buttonA, islandA, doc],
    });
    doc.dispatchEvent(clickA);
    await settle();

    assert.equal(clickA.defaultPrevented, true);
    assert.equal(loadsA, 1);
    assert.equal(loadsB, 0, 'unrelated island must remain unloaded');
    assert.equal(clicksA, 1);
    assert.equal(replayedA, true);
    assert.equal(exclusions?.has('like-button'), false);
    assert.equal(exclusions?.has('comment-box'), true);

    // Click inside island B later: loads B, replays click, and cleans up exclusions.
    const clickB = new FakeMouseEvent('click', { bubbles: true, cancelable: true });
    Object.defineProperty(clickB, 'composedPath', {
      value: () => [buttonB, islandB, doc],
    });
    doc.dispatchEvent(clickB);
    await settle();

    assert.equal(loadsB, 1);
    assert.equal(clicksB, 1);
    assert.equal(replayedB, true);
    assert.equal(
      (mockWindow.__webui as { templateHostExclusions?: Set<string> }).templateHostExclusions,
      undefined,
      'owned exclusions set is deleted once all delegated islands settle',
    );
    handle.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation deduplicates concurrent wakes and supports programmatic wake()', async () => {
  const doc = new FakeNode('#document');
  let loads = 0;
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });

  const handle = installIslandDelegation(
    {
      'search-box': async () => {
        loads++;
        await gate;
      },
    },
    { root: doc as unknown as Document },
  );

  const p1 = handle.wake('search-box');
  const p2 = handle.wake('search-box');
  assert.equal(loads, 0);
  release();
  await Promise.all([p1, p2]);
  assert.equal(loads, 1);
  handle.dispose();
});

test('installIslandDelegation preserves external exclusions, ref-counts overlapping delegators, and triggers bootstrap cleanup', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  let releasedBootstrap = 0;
  const externalExclusions = new Set<string>(['router-owned']);
  const mockWindow: Record<string, unknown> = {
    __webui: {
      templateHostExclusions: externalExclusions,
      _rb: () => { releasedBootstrap++; },
    },
  };
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: mockWindow },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    // Pre-existing external exclusion must survive dispose().
    const hExt = installIslandDelegation(
      { 'router-owned': async () => {}, 'shared-island': async () => {} },
      { root: doc as unknown as Document },
    );
    const hOverlap = installIslandDelegation(
      { 'shared-island': async () => {} },
      { root: doc as unknown as Document },
    );
    assert.ok(externalExclusions.has('router-owned'));
    assert.ok(externalExclusions.has('shared-island'));

    hExt.dispose();
    assert.ok(externalExclusions.has('router-owned'), 'external exclusion must not be removed');
    assert.ok(externalExclusions.has('shared-island'), 'second delegator keeps ref-counted exclusion');

    hOverlap.dispose();
    assert.ok(externalExclusions.has('router-owned'), 'external exclusion still preserved');
    assert.equal(externalExclusions.has('shared-island'), false, 'shared exclusion released when ref-count hits 0');
    assert.equal(releasedBootstrap, 0, 'externally owned set does not delete templateHostExclusions');

    // When delegator creates the exclusions Set itself, releasing the last tag runs _rb cleanup.
    delete (mockWindow.__webui as Record<string, unknown>).templateHostExclusions;
    const hOwned = installIslandDelegation(
      {
        'last-island': async () => {
          defined.set('last-island', class {} as unknown as CustomElementConstructor);
        },
      },
      { root: doc as unknown as Document },
    );
    await hOwned.wake('last-island');
    assert.equal(
      (mockWindow.__webui as { templateHostExclusions?: Set<string> }).templateHostExclusions,
      undefined,
    );
    assert.equal(releasedBootstrap, 1, 'clearing last owned exclusion triggers deferred bootstrap cleanup');
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation wakes nested islands ancestor-first before replaying click and observes visible islands inside open ShadowRoots', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const savedIO = Object.getOwnPropertyDescriptor(globalThis, 'IntersectionObserver');
  const defined = new Map<string, CustomElementConstructor>();
  const observed: Element[] = [];
  let ioCallback: ((entries: Array<{ isIntersecting: boolean; target: Element }>) => void) | undefined;

  class FakeIO {
    constructor(cb: (entries: Array<{ isIntersecting: boolean; target: Element }>) => void) {
      ioCallback = cb;
    }
    observe(el: Element): void { observed.push(el); }
    unobserve(): void {}
    disconnect(): void {}
  }

  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
    IntersectionObserver: { configurable: true, value: FakeIO },
  });

  try {
    const order: string[] = [];
    const doc = new FakeNode('#document');
    const outer = new FakeNode('outer-island');
    const inner = new FakeNode('inner-island');
    const btn = new FakeNode('button');
    let replayedClicks = 0;

    btn.addEventListener('click', (e) => {
      if (isIslandReplay(e)) {
        order.push('replay');
        replayedClicks++;
      }
    });

    const shadowVisible = new FakeNode('shadow-widget');
    Object.assign(shadowVisible, { parentNode: null });
    const shadowRoot = {
      nodeType: 11,
      host: outer,
      querySelectorAll: () => [shadowVisible],
    };
    const hostWithShadow = Object.assign(new FakeNode('shell-host'), { shadowRoot });
    Object.assign(doc, { querySelectorAll: () => [hostWithShadow] });

    const handle = installIslandDelegation(
      {
        'outer-island': async () => {
          order.push('outer');
          defined.set('outer-island', class {} as unknown as CustomElementConstructor);
        },
        'inner-island': async () => {
          order.push('inner');
          defined.set('inner-island', class {} as unknown as CustomElementConstructor);
        },
        'shadow-widget': {
          on: 'visible',
          load: async () => {
            order.push('shadow-widget');
            defined.set('shadow-widget', class {} as unknown as CustomElementConstructor);
          },
        },
      },
      { root: doc as unknown as Document },
    );

    assert.equal(observed.length, 1, 'visible island inside open ShadowRoot must be observed');
    assert.equal(observed[0], shadowVisible as unknown as Element);

    // Click inside nested inner-island must hydrate outer-island -> inner-island -> replay.
    const click = new FakeMouseEvent('click', { bubbles: true, cancelable: true });
    Object.defineProperty(click, 'composedPath', {
      value: () => [btn, inner, outer, doc],
    });
    doc.dispatchEvent(click);
    await settle();
    await settle();

    assert.deepEqual(order, ['outer', 'inner', 'replay']);
    assert.equal(replayedClicks, 1);

    // Intersection of shadow-widget loads it.
    ioCallback?.([{ isIntersecting: true, target: shadowVisible as unknown as Element }]);
    await settle();
    assert.ok(order.includes('shadow-widget'));

    handle.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
    if (savedIO) Object.defineProperty(globalThis, 'IntersectionObserver', savedIO);
    else Reflect.deleteProperty(globalThis, 'IntersectionObserver');
  }
});

test('installIslandDelegation wakes on input/change without cancelling native edits and replays once after hydration', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    const island = new FakeNode('search-form');
    const input = new FakeNode('input');
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const received: Array<{ type: string; replayed: boolean; composed: boolean }> = [];

    const handle = installIslandDelegation(
      {
        'search-form': async () => {
          await gate;
          defined.set('search-form', class {} as unknown as CustomElementConstructor);
          input.addEventListener('input', (e) => {
            received.push({ type: e.type, replayed: isIslandReplay(e), composed: e.composed });
          });
          input.addEventListener('change', (e) => {
            received.push({ type: e.type, replayed: isIslandReplay(e), composed: e.composed });
          });
        },
      },
      { root: doc as unknown as Document },
    );

    // Multiple early keystrokes fire input events while the island is still loading.
    for (let i = 0; i < 3; i++) {
      const ev = new Event('input', { bubbles: true, cancelable: true, composed: true });
      Object.defineProperty(ev, 'composedPath', { value: () => [input, island, doc] });
      doc.dispatchEvent(ev);
      assert.equal(ev.defaultPrevented, false, 'input must never be cancelled');
    }
    const ch = new Event('change', { bubbles: true, cancelable: true });
    Object.defineProperty(ch, 'composedPath', { value: () => [input, island, doc] });
    doc.dispatchEvent(ch);
    assert.equal(ch.defaultPrevented, false, 'change must never be cancelled');

    assert.equal(received.length, 0, 'listeners attach only after island loads');
    release();
    await settle();
    await settle();

    assert.deepEqual(received, [
      { type: 'input', replayed: true, composed: true },
      { type: 'change', replayed: true, composed: false },
    ]);
    handle.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation captures and replays non-composed change from open ShadowRoot and removes shadow listener on settlement', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    const island = Object.assign(new FakeNode('shadow-form'), { parentNode: doc });
    let shadowListeners = 0;
    const shadowRoot = Object.assign(new EventTarget(), {
      nodeType: 11,
      host: island,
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
    const input = new FakeNode('input');
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const changes: boolean[] = [];

    const handle = installIslandDelegation(
      {
        'shadow-form': async () => {
          await gate;
          defined.set('shadow-form', class {} as unknown as CustomElementConstructor);
          input.addEventListener('change', (e) => {
            changes.push(isIslandReplay(e));
          });
        },
        // Keep a second pending island so teardown() does NOT fire on shadow-form completion.
        'other-island': async () => {},
      },
      { root: doc as unknown as Document },
    );

    // 1. Composed input wakes shadow-form and attaches a shadow-root change listener.
    const inpEv = new Event('input', { bubbles: true, composed: true });
    Object.defineProperty(inpEv, 'composedPath', { value: () => [input, shadowRoot, island, doc] });
    doc.dispatchEvent(inpEv);
    assert.equal(shadowListeners, 1, 'shadowRoot change capture listener must attach while loading');

    // 2. Blur emits non-composed change that stops at shadowRoot (never reaches doc).
    const chEv = new Event('change', { bubbles: true, composed: false });
    Object.defineProperty(chEv, 'composedPath', { value: () => [input, shadowRoot] });
    shadowRoot.dispatchEvent(chEv);

    release();
    await settle();
    await settle();

    assert.deepEqual(changes, [true], 'non-composed shadow change must replay once after hydration');
    assert.equal(shadowListeners, 0, 'shadowRoot change listener must be removed once island settles');
    handle.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation keeps a single shadowRoot change listener until overlapping islands in that root all settle', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    const shell = Object.assign(new FakeNode('shadow-shell'), { parentNode: doc });
    let shadowListeners = 0;
    const shadowRoot = Object.assign(new EventTarget(), {
      nodeType: 11,
      host: shell,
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

    const islandA = Object.assign(new FakeNode('overlap-a'), { parentNode: shadowRoot });
    const btnA = Object.assign(new FakeNode('button'), { parentNode: islandA });
    const islandB = Object.assign(new FakeNode('overlap-b'), { parentNode: shadowRoot });
    const inputB = Object.assign(new FakeNode('input'), { parentNode: islandB });

    let releaseA!: () => void;
    let releaseB!: () => void;
    const gateA = new Promise<void>((r) => { releaseA = r; });
    const gateB = new Promise<void>((r) => { releaseB = r; });
    const bChanges: boolean[] = [];

    const handle = installIslandDelegation(
      {
        'overlap-a': async () => {
          await gateA;
          defined.set('overlap-a', class {} as unknown as CustomElementConstructor);
        },
        'overlap-b': async () => {
          await gateB;
          defined.set('overlap-b', class {} as unknown as CustomElementConstructor);
          inputB.addEventListener('change', (e) => {
            bChanges.push(isIslandReplay(e));
          });
        },
        'still-pending': async () => {},
      },
      { root: doc as unknown as Document },
    );

    // 1. A starts loading inside shadowRoot.
    const wakeA = new Event('pointerdown', { bubbles: true, composed: true });
    Object.defineProperty(wakeA, 'composedPath', { value: () => [btnA, islandA, shadowRoot, shell, doc] });
    doc.dispatchEvent(wakeA);
    assert.equal(shadowListeners, 1);

    // 2. While A is pending, user edits input inside B in the same shadowRoot (single listener reused).
    const inpB = new Event('input', { bubbles: true, composed: true });
    Object.defineProperty(inpB, 'composedPath', { value: () => [inputB, islandB, shadowRoot, shell, doc] });
    doc.dispatchEvent(inpB);
    assert.equal(shadowListeners, 1, 'must keep a single change listener per shadowRoot');

    // 3. A settles first: shadowRoot listener must stay attached for still-pending B.
    releaseA();
    await settle();
    await settle();
    assert.equal(shadowListeners, 1, 'listener must remain attached while B is still loading');

    // 4. Focus leaves shadowRoot, emitting non-composed change on B before B settles.
    const chB = new Event('change', { bubbles: true, composed: false });
    Object.defineProperty(chB, 'composedPath', { value: () => [inputB, islandB, shadowRoot] });
    shadowRoot.dispatchEvent(chB);

    // 5. B settles: B receives replayed change and the single shadow listener detaches.
    releaseB();
    await settle();
    await settle();
    assert.deepEqual(bChanges, [true], 'B must receive replayed change even after A settled first');
    assert.equal(shadowListeners, 0, 'listener must detach once the last load in shadowRoot settles');

    handle.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation replays edits in last-edit order, deduplicates overlapping delegators, and preserves InputEvent payload', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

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

  try {
    const doc = new FakeNode('#document');
    const island = new FakeNode('synced-inputs');
    const inputA = Object.assign(new FakeNode('input'), {
      ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
    });
    const inputB = Object.assign(new FakeNode('input'), {
      ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
    });

    let release1!: () => void;
    let release2!: () => void;
    const gate1 = new Promise<void>((r) => { release1 = r; });
    const gate2 = new Promise<void>((r) => { release2 = r; });
    let loads1 = 0;
    let loads2 = 0;
    const log: Array<{ target: string; data: string | null; inputType: string; isComposing: boolean; replayed: boolean }> = [];

    const attach = (): void => {
      if (defined.has('synced-inputs')) return;
      defined.set('synced-inputs', class {} as unknown as CustomElementConstructor);
      inputA.addEventListener('input', (e) => {
        const ie = e as FakeInputEvent;
        log.push({ target: 'A', data: ie.data, inputType: ie.inputType, isComposing: ie.isComposing, replayed: isIslandReplay(e) });
      });
      inputB.addEventListener('input', (e) => {
        const ie = e as FakeInputEvent;
        log.push({ target: 'B', data: ie.data, inputType: ie.inputType, isComposing: ie.isComposing, replayed: isIslandReplay(e) });
      });
    };

    // Two overlapping delegators on the same root watching the same island tag.
    const h1 = installIslandDelegation(
      { 'synced-inputs': async () => { loads1++; await gate1; attach(); } },
      { root: doc as unknown as Document },
    );
    const h2 = installIslandDelegation(
      { 'synced-inputs': async () => { loads2++; await gate2; attach(); } },
      { root: doc as unknown as Document },
    );

    const fire = (target: FakeNode, data: string, inputType: string, isComposing = false): void => {
      const ev = new FakeInputEvent('input', { bubbles: true, composed: true, data, inputType, isComposing });
      Object.defineProperty(ev, 'composedPath', { value: () => [target, island, doc] });
      doc.dispatchEvent(ev);
    };

    // Sequence A -> B -> A must replay as B then A (last-edit order), once each despite 2 delegators.
    fire(inputA, '1', 'insertText');
    fire(inputB, '2', 'insertText');
    fire(inputA, '3', 'insertCompositionText', true);

    release1();
    await settle();
    assert.equal(log.length, 0, 'waits until both overlapping delegators finish loading');

    release2();
    await settle();
    await settle();

    assert.equal(loads1, 1);
    assert.equal(loads2, 1);
    assert.deepEqual(log, [
      { target: 'B', data: '2', inputType: 'insertText', isComposing: false, replayed: true },
      { target: 'A', data: '3', inputType: 'insertCompositionText', isComposing: true, replayed: true },
    ]);

    h1.dispose();
    h2.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation releases pending edit ownership on dispose and ignores late settlement', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    // 1. Overlapping delegators: surviving h2 finishes, then h1 is disposed while its loader is still pending.
    const doc = new FakeNode('#document');
    const island = new FakeNode('disposed-island');
    const inputA = new FakeNode('input');
    const inputB = new FakeNode('input');

    let release1!: () => void;
    let release2!: () => void;
    const gate1 = new Promise<void>((r) => { release1 = r; });
    const gate2 = new Promise<void>((r) => { release2 = r; });
    const replayedOrder: string[] = [];

    const h1 = installIslandDelegation(
      { 'disposed-island': () => gate1 },
      { root: doc as unknown as Document },
    );
    const h2 = installIslandDelegation(
      {
        'disposed-island': async () => {
          await gate2;
          defined.set('disposed-island', class {} as unknown as CustomElementConstructor);
          inputA.addEventListener('input', (e) => { if (isIslandReplay(e)) replayedOrder.push('A'); });
          inputB.addEventListener('input', (e) => { if (isIslandReplay(e)) replayedOrder.push('B'); });
        },
      },
      { root: doc as unknown as Document },
    );

    const fire = (target: FakeNode, host: FakeNode): void => {
      const ev = new Event('input', { bubbles: true, composed: true });
      Object.defineProperty(ev, 'composedPath', { value: () => [target, host, doc] });
      doc.dispatchEvent(ev);
    };

    fire(inputA, island);
    fire(inputB, island);
    fire(inputA, island);

    release2();
    await settle();
    assert.deepEqual(replayedOrder, [], 'waits while h1 is still active');

    // Disposing h1 releases only h1's pending counts and triggers B -> A replay immediately.
    h1.dispose();
    await settle();
    assert.deepEqual(replayedOrder, ['B', 'A']);

    // Late settlement of h1's obsolete loader is a no-op.
    release1();
    await settle();
    assert.deepEqual(replayedOrder, ['B', 'A']);
    h2.dispose();

    // 1b. Overlapping delegators: h1b disposed BEFORE surviving h2b settles -> h2b replays once on settle.
    const island1b = new FakeNode('disposed-first-island');
    const inputD = new FakeNode('input');
    let release1b!: () => void;
    let release2b!: () => void;
    const gate1b = new Promise<void>((r) => { release1b = r; });
    const gate2b = new Promise<void>((r) => { release2b = r; });
    let replays1b = 0;

    const h1b = installIslandDelegation(
      { 'disposed-first-island': () => gate1b },
      { root: doc as unknown as Document },
    );
    const h2b = installIslandDelegation(
      {
        'disposed-first-island': async () => {
          await gate2b;
          defined.set('disposed-first-island', class {} as unknown as CustomElementConstructor);
          inputD.addEventListener('input', (e) => { if (isIslandReplay(e)) replays1b++; });
        },
      },
      { root: doc as unknown as Document },
    );
    fire(inputD, island1b);
    h1b.dispose();
    await settle();
    assert.equal(replays1b, 0, 'waits for surviving h2b');

    release2b();
    await settle();
    assert.equal(replays1b, 1, 'surviving h2b replays immediately on settle');

    release1b();
    await settle();
    assert.equal(replays1b, 1, 'late settlement of disposed h1b is a no-op');
    h2b.dispose();

    // 2. Disposing a lone delegator mid-load and reinstalling on the same root must not inherit the stale wait.
    const island2 = new FakeNode('reinstalled-island');
    const inputC = new FakeNode('input');
    let releaseStale!: () => void;
    let releaseFresh!: () => void;
    const staleGate = new Promise<void>((r) => { releaseStale = r; });
    const freshGate = new Promise<void>((r) => { releaseFresh = r; });
    let freshReplays = 0;

    const hStale = installIslandDelegation(
      { 'reinstalled-island': () => staleGate },
      { root: doc as unknown as Document },
    );
    fire(inputC, island2);
    hStale.dispose();

    const hFresh = installIslandDelegation(
      {
        'reinstalled-island': async () => {
          await freshGate;
          defined.set('reinstalled-island', class {} as unknown as CustomElementConstructor);
          inputC.addEventListener('input', (e) => { if (isIslandReplay(e)) freshReplays++; });
        },
      },
      { root: doc as unknown as Document },
    );
    fire(inputC, island2);

    releaseFresh();
    await settle();
    assert.equal(freshReplays, 1, 'fresh delegator replays without waiting on disposed loader');

    releaseStale();
    await settle();
    assert.equal(freshReplays, 1, 'late settlement of disposed loader is a no-op');
    hFresh.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation bounds pending subscriptions to one per control per delegator across repeated edits', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  class FakeInputEvent extends Event {
    readonly data: string | null;
    constructor(type: string, init: EventInit & { data?: string | null } = {}) {
      super(type, init);
      this.data = init.data ?? null;
    }
  }

  try {
    const doc = new FakeNode('#document');
    const island = new FakeNode('range-island');
    const sliderA = Object.assign(new FakeNode('input'), {
      ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
    });
    const sliderB = Object.assign(new FakeNode('input'), {
      ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
    });

    let release1!: () => void;
    let release2!: () => void;
    const gate1 = new Promise<void>((r) => { release1 = r; });
    const gate2 = new Promise<void>((r) => { release2 = r; });
    const log: Array<{ target: string; data: string | null }> = [];

    const h1 = installIslandDelegation(
      { 'range-island': () => gate1 },
      { root: doc as unknown as Document },
    );
    const h2 = installIslandDelegation(
      {
        'range-island': async () => {
          await gate2;
          defined.set('range-island', class {} as unknown as CustomElementConstructor);
          sliderA.addEventListener('input', (e) => {
            if (isIslandReplay(e)) log.push({ target: 'A', data: (e as FakeInputEvent).data });
          });
          sliderB.addEventListener('input', (e) => {
            if (isIslandReplay(e)) log.push({ target: 'B', data: (e as FakeInputEvent).data });
          });
        },
      },
      { root: doc as unknown as Document },
    );

    const fire = (target: FakeNode, data: string): void => {
      const ev = new FakeInputEvent('input', { bubbles: true, composed: true, data });
      Object.defineProperty(ev, 'composedPath', { value: () => [target, island, doc] });
      doc.dispatchEvent(ev);
    };

    fire(sliderA, 'a0');
    fire(sliderB, 'b0');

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

    release2();
    await settle();
    assert.deepEqual(log, []);

    h1.dispose();
    await settle();
    assert.deepEqual(log, [
      { target: 'B', data: 'b5' },
      { target: 'A', data: 'a40' },
    ]);

    release1();
    await settle();
    assert.equal(log.length, 2, 'late settlement of disposed delegator is a no-op');
    h2.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation enrolls newly encountered island when a pending control moves before the first island settles', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  class FakeInputEvent extends Event {
    readonly data: string | null;
    constructor(type: string, init: EventInit & { data?: string | null } = {}) {
      super(type, init);
      this.data = init.data ?? null;
    }
  }

  try {
    const doc = new FakeNode('#document');
    const islandA = new FakeNode('island-a');
    const islandB = new FakeNode('island-b');
    const control = Object.assign(new FakeNode('input'), {
      ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
    });

    let releaseA!: () => void;
    let releaseB!: () => void;
    const gateA = new Promise<void>((r) => { releaseA = r; });
    const gateB = new Promise<void>((r) => { releaseB = r; });
    let loadsA = 0;
    let loadsB = 0;
    const receivedByB: Array<string | null> = [];

    const handle = installIslandDelegation(
      {
        'island-a': async () => {
          loadsA++;
          await gateA;
          defined.set('island-a', class {} as unknown as CustomElementConstructor);
        },
        'island-b': async () => {
          loadsB++;
          await gateB;
          defined.set('island-b', class {} as unknown as CustomElementConstructor);
          control.addEventListener('input', (e) => {
            if (isIslandReplay(e)) receivedByB.push((e as FakeInputEvent).data);
          });
        },
      },
      { root: doc as unknown as Document },
    );

    const fireUnder = (host: FakeNode, data: string): void => {
      const ev = new FakeInputEvent('input', { bubbles: true, composed: true, data });
      Object.defineProperty(ev, 'composedPath', { value: () => [control, host, doc] });
      doc.dispatchEvent(ev);
    };

    // 1. Edit control under island A while A is loading.
    fireUnder(islandA, 'under-a');
    assert.equal(loadsA, 0);
    await settle();
    assert.equal(loadsA, 1);
    assert.equal(loadsB, 0);

    // 2. Move the same control under unloaded island B and emit a bubbling InputEvent before A settles.
    fireUnder(islandB, 'under-b-1');
    await settle();
    assert.equal(loadsB, 1, 'newly encountered island B must be scheduled even when reusing control item');

    // 3. Repeated edits on the same control while stationary under B must stay O(1) (no extra Promise reactions or Set copies).
    let extraThenCalls = 0;
    let someCalls = 0;
    const origThen = Promise.prototype.then;
    const origSome = Array.prototype.some;
    Promise.prototype.then = (function (this: Promise<unknown>, ...args: unknown[]) {
      extraThenCalls++;
      return origThen.apply(this, args as Parameters<typeof origThen>);
    }) as typeof origThen;
    Array.prototype.some = (function (this: unknown[], ...args: unknown[]) {
      someCalls++;
      return origSome.apply(this, args as Parameters<typeof origSome>);
    }) as typeof origSome;
    try {
      for (let i = 2; i <= 15; i++) fireUnder(islandB, `under-b-${i}`);
    } finally {
      Promise.prototype.then = origThen;
      Array.prototype.some = origSome;
    }
    assert.equal(extraThenCalls, 0, 'repeated edits under already-enrolled island B must not attach extra reactions');
    assert.equal(someCalls, 0, 'repeated edits must check ownership directly without copying Sets into arrays');

    // 4. Island A settles first — must NOT replay before B installs its handler!
    releaseA();
    await settle();
    assert.deepEqual(receivedByB, [], 'must wait for newly enrolled island B before replaying');

    // 5. Island B settles — latest edit replays once after B is ready!
    releaseB();
    await settle();
    assert.deepEqual(receivedByB, ['under-b-15']);

    handle.dispose();

    // 6. Disposing a delegator while both A2 and B2 are pending releases both contributions cleanly.
    const islandA2 = new FakeNode('island-a2');
    const islandB2 = new FakeNode('island-b2');
    const control2 = Object.assign(new FakeNode('input'), {
      ownerDocument: { defaultView: { MouseEvent: FakeMouseEvent, InputEvent: FakeInputEvent } },
    });
    let releaseA2!: () => void;
    let releaseB2!: () => void;
    const gateA2 = new Promise<void>((r) => { releaseA2 = r; });
    const gateB2 = new Promise<void>((r) => { releaseB2 = r; });
    let releaseFreshB2!: () => void;
    const freshGateB2 = new Promise<void>((r) => { releaseFreshB2 = r; });
    let freshReplays = 0;

    const hStale = installIslandDelegation(
      { 'island-a2': () => gateA2, 'island-b2': () => gateB2 },
      { root: doc as unknown as Document },
    );
    const fire2 = (host: FakeNode, data: string): void => {
      const ev = new FakeInputEvent('input', { bubbles: true, composed: true, data });
      Object.defineProperty(ev, 'composedPath', { value: () => [control2, host, doc] });
      doc.dispatchEvent(ev);
    };
    fire2(islandA2, '1');
    fire2(islandB2, '2');
    hStale.dispose();

    const hFresh = installIslandDelegation(
      {
        'island-b2': async () => {
          await freshGateB2;
          defined.set('island-b2', class {} as unknown as CustomElementConstructor);
          control2.addEventListener('input', (e) => { if (isIslandReplay(e)) freshReplays++; });
        },
      },
      { root: doc as unknown as Document },
    );
    fire2(islandB2, '3');
    releaseFreshB2();
    await settle();
    assert.equal(freshReplays, 1, 'disposing multi-island delegator released both A2 and B2 contributions');

    releaseA2();
    releaseB2();
    await settle();
    assert.equal(freshReplays, 1, 'late settlement of disposed multi-island loaders is a no-op');
    hFresh.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation does not assimilate an already-defined thenable custom element constructor', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  let thenInvoked = 0;
  class ThenableIsland {
    static then(): void {
      // Never settles: Promise assimilation would hang wake() and replay forever.
      thenInvoked++;
    }
  }
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    const island = new FakeNode('thenable-island');
    const control = new FakeNode('input');
    const btn = new FakeNode('button');
    let inputs = 0;
    let clicks = 0;

    const handle = installIslandDelegation(
      {
        'thenable-island': async () => {
          defined.set('thenable-island', ThenableIsland as unknown as CustomElementConstructor);
          control.addEventListener('input', (e) => { if (isIslandReplay(e)) inputs++; });
          btn.addEventListener('click', (e) => { if (isIslandReplay(e)) clicks++; });
        },
      },
      { root: doc as unknown as Document },
    );

    const inputEv = new Event('input', { bubbles: true, composed: true });
    Object.defineProperty(inputEv, 'composedPath', { value: () => [control, island, doc] });
    doc.dispatchEvent(inputEv);

    const clickEv = new FakeMouseEvent('click', { bubbles: true, cancelable: true, composed: true });
    Object.defineProperty(clickEv, 'composedPath', { value: () => [btn, island, doc] });
    doc.dispatchEvent(clickEv);

    await handle.wake('thenable-island');
    await settle();

    assert.equal(thenInvoked, 0, 'must not assimilate already-defined constructor as a thenable');
    assert.equal(inputs, 1, 'queued edit replays normally');
    assert.equal(clicks, 1, 'intercepted click replays normally');
    handle.dispose();
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('installIslandDelegation does not re-insert shadow root into map when drop runs after teardown or dispose', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  const defined = new Map<string, CustomElementConstructor>();
  Object.defineProperties(globalThis, {
    window: { configurable: true, value: {} },
    customElements: {
      configurable: true,
      value: {
        get: (tag: string) => defined.get(tag),
        whenDefined: async (tag: string) => defined.get(tag),
      },
    },
  });

  try {
    const doc = new FakeNode('#document');
    const island = new FakeNode('shadow-teardown-island');
    const shadowRoot = Object.assign(new FakeNode('#shadow-root'), { nodeType: 11, host: island });
    const input = new FakeNode('input');

    let shadowListeners = 0;
    const origAdd = shadowRoot.addEventListener.bind(shadowRoot);
    const origRemove = shadowRoot.removeEventListener.bind(shadowRoot);
    shadowRoot.addEventListener = (...args: Parameters<EventTarget['addEventListener']>) => {
      if (args[0] === 'change') shadowListeners++;
      return origAdd(...args);
    };
    shadowRoot.removeEventListener = (...args: Parameters<EventTarget['removeEventListener']>) => {
      if (args[0] === 'change') shadowListeners--;
      return origRemove(...args);
    };

    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });

    const handle = installIslandDelegation(
      {
        'shadow-teardown-island': async () => {
          await gate;
          defined.set('shadow-teardown-island', class {} as unknown as CustomElementConstructor);
        },
      },
      { root: doc as unknown as Document },
    );

    const ev = new Event('focusin', { bubbles: true, composed: true });
    Object.defineProperty(ev, 'composedPath', { value: () => [input, shadowRoot, island, doc] });
    doc.dispatchEvent(ev);
    assert.equal(shadowListeners, 1);

    // Track whether any Map.set re-inserts shadowRoot while load finishes & teardown clears shadows before drop runs.
    let reinsertedShadow = 0;
    const origMapSet = Map.prototype.set;
    Map.prototype.set = function (key: unknown, value: unknown) {
      if (key === shadowRoot) reinsertedShadow++;
      return origMapSet.call(this, key, value);
    };
    try {
      release();
      await settle();
    } finally {
      Map.prototype.set = origMapSet;
    }

    assert.equal(reinsertedShadow, 0, 'late drop after teardown must never re-insert shadowRoot into shadows map');
    assert.equal(shadowListeners, 0);

    // A follow-up dispose() must not find a stale negative entry or call removeEventListener again.
    handle.dispose();
    assert.equal(shadowListeners, 0);

    // Same check when dispose() runs mid-load before settlement.
    const island2 = new FakeNode('shadow-dispose-island');
    const shadowRoot2 = Object.assign(new FakeNode('#shadow-root'), { nodeType: 11, host: island2 });
    let shadow2Listeners = 0;
    const origAdd2 = shadowRoot2.addEventListener.bind(shadowRoot2);
    const origRemove2 = shadowRoot2.removeEventListener.bind(shadowRoot2);
    shadowRoot2.addEventListener = (...args: Parameters<EventTarget['addEventListener']>) => {
      if (args[0] === 'change') shadow2Listeners++;
      return origAdd2(...args);
    };
    shadowRoot2.removeEventListener = (...args: Parameters<EventTarget['removeEventListener']>) => {
      if (args[0] === 'change') shadow2Listeners--;
      return origRemove2(...args);
    };

    let release2!: () => void;
    const gate2 = new Promise<void>((r) => { release2 = r; });
    const handle2 = installIslandDelegation(
      { 'shadow-dispose-island': () => gate2 },
      { root: doc as unknown as Document },
    );
    const ev2 = new Event('focusin', { bubbles: true, composed: true });
    Object.defineProperty(ev2, 'composedPath', { value: () => [input, shadowRoot2, island2, doc] });
    doc.dispatchEvent(ev2);
    assert.equal(shadow2Listeners, 1);

    handle2.dispose();
    assert.equal(shadow2Listeners, 0);

    let reinsertedShadow2 = 0;
    Map.prototype.set = function (key: unknown, value: unknown) {
      if (key === shadowRoot2) reinsertedShadow2++;
      return origMapSet.call(this, key, value);
    };
    try {
      release2();
      await settle();
    } finally {
      Map.prototype.set = origMapSet;
    }
    assert.equal(reinsertedShadow2, 0, 'late drop after dispose must never re-insert shadowRoot2 into shadows map');
    handle2.dispose();
    assert.equal(shadow2Listeners, 0);
  } finally {
    if (savedWindow) Object.defineProperty(globalThis, 'window', savedWindow);
    else Reflect.deleteProperty(globalThis, 'window');
    if (savedCustom) Object.defineProperty(globalThis, 'customElements', savedCustom);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});
