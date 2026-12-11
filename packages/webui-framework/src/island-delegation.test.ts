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
