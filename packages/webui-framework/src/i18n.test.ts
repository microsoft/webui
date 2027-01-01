// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { beforeEach, describe, test } from 'node:test';
import fc from 'fast-check';
import {
  collectI18n,
  configureI18n,
  prepareI18n,
  type LocalePack,
} from './i18n.js';
import { __resetI18nForTests } from './i18n-core.js';
import {
  _clf,
  _glz,
  _ii,
  _il,
  _im,
  _ip,
  _is,
  _ix,
  _rll,
  _rlz,
  _stb,
  _vw,
  clearTplCache,
  getTplCacheSize,
  type AotBlockSpec,
  type AotHost,
  type AotHtmlBox,
} from './aot-runtime.js';
import { registerTrustedBox } from './element/dom.js';
import { lazyAotEngine } from './element/lazy-contract.js';
import { installComponentStyleRuntime } from './element/style-runtime.js';
import { requestWhenRendered } from './render-completion-contract.js';

interface FakeNode {
  readonly nodeType: number;
  parentNode: FakeContainer | null;
  readonly childNodes: FakeNode[];
  readonly firstChild: FakeNode | null;
  readonly lastChild: FakeNode | null;
  readonly nextSibling: FakeNode | null;
  readonly previousSibling: FakeNode | null;
  cloneNode(deep?: boolean): FakeNode;
}

class FakeText implements FakeNode {
  readonly nodeType = 3;
  parentNode: FakeContainer | null = null;
  readonly childNodes: FakeNode[] = [];
  data: string;
  constructor(data: string) {
    this.data = data;
  }
  get firstChild(): FakeNode | null { return null; }
  get lastChild(): FakeNode | null { return null; }
  get nextSibling(): FakeNode | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.childNodes.indexOf(this);
    return i >= 0 && i + 1 < this.parentNode.childNodes.length ? this.parentNode.childNodes[i + 1] : null;
  }
  get previousSibling(): FakeNode | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.childNodes.indexOf(this);
    return i > 0 ? this.parentNode.childNodes[i - 1] : null;
  }
  cloneNode(): FakeText {
    return new FakeText(this.data);
  }
}

class FakeContainer implements FakeNode {
  readonly nodeType: number;
  parentNode: FakeContainer | null = null;
  readonly childNodes: FakeNode[] = [];
  ownerDocument: FakeDocument;

  constructor(nodeType: number, ownerDocument: FakeDocument) {
    this.nodeType = nodeType;
    this.ownerDocument = ownerDocument;
  }

  get firstChild(): FakeNode | null { return this.childNodes[0] ?? null; }
  get lastChild(): FakeNode | null { return this.childNodes[this.childNodes.length - 1] ?? null; }
  get firstElementChild(): FakeElement | null {
    for (const c of this.childNodes) if (c.nodeType === 1) return c as FakeElement;
    return null;
  }
  get nextElementSibling(): FakeElement | null {
    if (!this.parentNode) return null;
    const list = this.parentNode.childNodes;
    for (let i = list.indexOf(this) + 1; i < list.length; i++) {
      if (list[i].nodeType === 1) return list[i] as FakeElement;
    }
    return null;
  }
  get nextSibling(): FakeNode | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.childNodes.indexOf(this);
    return i >= 0 && i + 1 < this.parentNode.childNodes.length ? this.parentNode.childNodes[i + 1] : null;
  }
  get previousSibling(): FakeNode | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.childNodes.indexOf(this);
    return i > 0 ? this.parentNode.childNodes[i - 1] : null;
  }

  appendChild<T extends FakeNode>(child: T): T {
    if (child.parentNode) {
      const idx = child.parentNode.childNodes.indexOf(child);
      if (idx >= 0) child.parentNode.childNodes.splice(idx, 1);
    }
    if (child.nodeType === 11) {
      while (child.childNodes.length) this.appendChild(child.childNodes[0]);
      return child;
    }
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }

  insertBefore<T extends FakeNode>(child: T, ref: FakeNode | null): T {
    if (!ref) return this.appendChild(child);
    const idx = this.childNodes.indexOf(ref);
    if (idx < 0) return this.appendChild(child);
    child.parentNode = this;
    this.childNodes.splice(idx, 0, child);
    return child;
  }

  cloneNode(deep = false): FakeContainer {
    const copy = new FakeContainer(this.nodeType, this.ownerDocument);
    if (deep) for (const c of this.childNodes) copy.appendChild(c.cloneNode(true));
    return copy;
  }
}

class FakeElement extends FakeContainer {
  readonly localName: string;
  readonly namespaceURI: string;
  readonly attrs = new Map<string, string>();
  readonly content: FakeContainer;

  constructor(localName: string, namespaceURI: string, ownerDocument: FakeDocument) {
    super(1, ownerDocument);
    this.localName = localName;
    this.namespaceURI = namespaceURI;
    this.content = new FakeContainer(11, ownerDocument);
  }

  setAttribute(name: string, value: string): void {
    this.attrs.set(name, String(value));
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null;
  }

  set innerHTML(raw: string | { toString(): string }) {
    const html = String(raw);
    const target = this.localName === 'template' ? this.content : this;
    target.childNodes.length = 0;
    parseSimpleHtml(html, target, this.namespaceURI, this.ownerDocument);
  }

  override cloneNode(deep = false): FakeElement {
    const copy = new FakeElement(this.localName, this.namespaceURI, this.ownerDocument);
    for (const [k, v] of this.attrs) copy.attrs.set(k, v);
    if (deep) for (const c of this.childNodes) copy.appendChild(c.cloneNode(true));
    return copy;
  }
}

/** Tiny deterministic HTML fragment parser for unit tests (handles tags + text, no regex). */
function parseSimpleHtml(
  html: string,
  root: FakeContainer,
  ns: string,
  doc: FakeDocument,
): void {
  const stack: FakeContainer[] = [root];
  let i = 0;
  const len = html.length;
  while (i < len) {
    const lt = html.indexOf('<', i);
    if (lt < 0) {
      stack[stack.length - 1].appendChild(new FakeText(html.slice(i)));
      break;
    }
    if (lt > i) {
      stack[stack.length - 1].appendChild(new FakeText(html.slice(i, lt)));
    }
    const gt = html.indexOf('>', lt + 1);
    if (gt < 0) break;
    const inside = html.slice(lt + 1, gt).trim();
    if (inside.startsWith('/')) {
      if (stack.length > 1) stack.pop();
    } else {
      const selfClosing = inside.endsWith('/');
      const body = selfClosing ? inside.slice(0, -1).trim() : inside;
      const space = body.indexOf(' ');
      const tag = space >= 0 ? body.slice(0, space) : body;
      const el = new FakeElement(tag, ns, doc);
      stack[stack.length - 1].appendChild(el);
      if (!selfClosing) stack.push(el);
    }
    i = gt + 1;
  }
}

class FakeDocument {
  readonly readyState = 'complete';
  readonly visibilityState = 'visible';
  createElement(tag: string): FakeElement {
    return new FakeElement(tag, 'http://www.w3.org/1999/xhtml', this);
  }
  createElementNS(ns: string, tag: string): FakeElement {
    return new FakeElement(tag, ns, this);
  }
  createTextNode(data: string): FakeText {
    return new FakeText(data);
  }
  importNode<T extends FakeNode>(node: T, deep: boolean): T {
    return node.cloneNode(deep) as T;
  }
  addEventListener(): void {}
  removeEventListener(): void {}
}

// The lazy engine installs once per JS realm, not once per mock document.
const fakeWindow: { __webui: { _lp?: (id: string) => Promise<unknown> } } = { __webui: {} };

function installDomEnv(): { doc: FakeDocument; upgraded: FakeNode[]; restore(): void } {
  const saved = [
    ['HTMLElement', Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement')],
    ['Element', Object.getOwnPropertyDescriptor(globalThis, 'Element')],
    ['window', Object.getOwnPropertyDescriptor(globalThis, 'window')],
    ['document', Object.getOwnPropertyDescriptor(globalThis, 'document')],
    ['customElements', Object.getOwnPropertyDescriptor(globalThis, 'customElements')],
  ] as const;

  const doc = new FakeDocument();
  const upgraded: FakeNode[] = [];

  class MockHTMLElement extends FakeElement {}

  Object.defineProperties(globalThis, {
    HTMLElement: { configurable: true, value: MockHTMLElement },
    Element: { configurable: true, value: FakeElement },
    document: { configurable: true, value: doc },
    window: { configurable: true, value: fakeWindow },
    customElements: {
      configurable: true,
      value: {
        upgrade(node: FakeNode) {
          upgraded.push(node);
        },
      },
    },
  });

  return {
    doc,
    upgraded,
    restore() {
      clearTplCache();
      for (const [name, desc] of saved) {
        if (desc) Object.defineProperty(globalThis, name, desc);
        else Reflect.deleteProperty(globalThis, name);
      }
    },
  };
}

describe('i18n runtime', () => {
  beforeEach(() => {
    __resetI18nForTests();
  });

  test('pure SSR call sites work without window or document', async () => {
    const savedWin = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const savedDoc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    Reflect.deleteProperty(globalThis, 'window');
    Reflect.deleteProperty(globalThis, 'document');
    try {
      configureI18n({
        locale: 'en',
        load: (id) => ({ id, locale: 'en', messages: ['Hello', ['Hi ', 0, '!']] }),
      });
      await prepareI18n(['ssr-scope']);
      const scope = _is('ssr-scope');
      assert.equal(_ix(scope, 0), 'Hello');
      assert.equal(_im(scope, 1, 'World'), 'Hi World!');
      assert.equal(collectI18n(new Set()), 1);
    } finally {
      if (savedWin) Object.defineProperty(globalThis, 'window', savedWin);
      if (savedDoc) Object.defineProperty(globalThis, 'document', savedDoc);
    }
  });

  test('configureI18n validates input, rejects invalid Intl locales without fallback, and enforces once-per-document', () => {
    assert.throws(() => configureI18n(null as unknown as { locale: string; load: () => LocalePack }), TypeError);
    assert.throws(() => configureI18n({ locale: '', load: () => ({ id: '', locale: '', messages: [] }) }), TypeError);
    assert.throws(() => configureI18n({ locale: '   ', load: () => ({ id: '', locale: '', messages: [] }) }), TypeError);
    assert.throws(() => configureI18n({ locale: 'en', load: null as unknown as () => LocalePack }), TypeError);
    // Invalid BCP-47 locale must reject via Intl.PluralRules without falling back to 'en'.
    assert.throws(() => configureI18n({ locale: 'not_a_valid_locale!!!', load: (id) => ({ id, locale: 'not_a_valid_locale!!!', messages: [] }) }), RangeError);
    assert.throws(() => configureI18n({ locale: 'en--US', load: (id) => ({ id, locale: 'en--US', messages: [] }) }), RangeError);

    configureI18n({ locale: 'en', load: (id) => ({ id, locale: 'en', messages: [] }) });
    assert.throws(
      () => configureI18n({ locale: 'fr', load: (id) => ({ id, locale: 'fr', messages: [] }) }),
      /already configured/,
    );
  });

  test('no-data and unconfigured prepareI18n/accessors fail explicitly', async () => {
    await prepareI18n([]);
    await assert.rejects(() => prepareI18n(['s1']), /not configured/);
    await assert.rejects(() => prepareI18n(null as unknown as string[]), TypeError);

    const scope = _is('s1');
    assert.throws(() => _ix(scope, 0), /Missing i18n pack for scope "s1"/);
    assert.throws(() => _im(scope, 0, 'x'), /Missing i18n pack for scope "s1"/);
    assert.throws(() => collectI18n(null as unknown as Set<string>), TypeError);
  });

  test('rejects malformed batches before loading and never guesses a plural language', async () => {
    let calls = 0;
    configureI18n({
      locale: 'zz',
      load(id) {
        calls++;
        return { id, locale: 'zz', messages: id === 'label' ? ['OK'] : [{ n: 0, other: 'items' }] };
      },
    });
    await assert.rejects(prepareI18n(['label', '']), TypeError);
    assert.equal(calls, 0);
    await prepareI18n(['label']);
    assert.equal(_ix(_is('label'), 0), 'OK');
    await assert.rejects(prepareI18n(['count']), /cardinal plural rules/);
  });

  test('enforces release limits before admitting a phrase or any plural branch', async () => {
    const parts = Array.from({ length: 2049 }, (_, i) => i % 2 ? 0 : '');
    const forms = { n: 0, other: parts, ...Object.fromEntries(
      Array.from({ length: 255 }, (_, i) => [`=${i}`, 'exact']),
    ) };
    configureI18n({ locale: 'en', load: id => ({ id, locale: 'en', messages: [forms] }) });
    await prepareI18n(['limit']);
    assert.equal(_im(_is('limit'), 0, 255), '255'.repeat(1024));
    parts.push(0, '');
    await assert.rejects(prepareI18n(['oversized-phrase']), /parts/);
    parts.length = 1;
    Object.assign(forms, { '=255': 'extra' });
    await assert.rejects(prepareI18n(['oversized-plural']), /plural/);
    assert.equal(collectI18n(new Set()), 1);
  });

  test('checked immutable admission rejects invalid shapes, mismatched id/locale, and isolates mutations', async () => {
    const badPacks: Record<string, unknown> = {
      'null-pack': null,
      'array-pack': [],
      'wrong-id': { id: 'other', locale: 'en', messages: [] },
      'null-proto-id': { id: Object.create(null), locale: 'en', messages: [] },
      'symbol-id': { id: Symbol('bad'), locale: 'en', messages: [] },
      'wrong-locale': { id: 'wrong-locale', locale: 'fr', messages: [] },
      'null-proto-locale': { id: 'null-proto-locale', locale: Object.create(null), messages: [] },
      'bad-messages': { id: 'bad-messages', locale: 'en', messages: 'nope' },
      'bad-prog': { id: 'bad-prog', locale: 'en', messages: [123] },
      'even-parts': { id: 'even-parts', locale: 'en', messages: [['a', 0]] },
      'empty-parts': { id: 'empty-parts', locale: 'en', messages: [[]] },
      'non-string-lit': { id: 'non-string-lit', locale: 'en', messages: [[42]] },
      'neg-arg': { id: 'neg-arg', locale: 'en', messages: [['', -1, '']] },
      'oob-arg': { id: 'oob-arg', locale: 'en', messages: [['', 16, '']] },
      'float-arg': { id: 'float-arg', locale: 'en', messages: [['', 1.5, '']] },
      'plural-no-n': { id: 'plural-no-n', locale: 'en', messages: [{ other: 'x' }] },
      'plural-bad-n': { id: 'plural-bad-n', locale: 'en', messages: [{ n: 16, other: 'x' }] },
      'plural-no-other': { id: 'plural-no-other', locale: 'en', messages: [{ n: 0, one: 'x' }] },
      'plural-bad-exact-neg': { id: 'plural-bad-exact-neg', locale: 'en', messages: [{ n: 0, '=-1': 'x', other: 'y' }] },
      'plural-bad-exact-zero': { id: 'plural-bad-exact-zero', locale: 'en', messages: [{ n: 0, '=01': 'x', other: 'y' }] },
      'plural-bad-exact-empty': { id: 'plural-bad-exact-empty', locale: 'en', messages: [{ n: 0, '=': 'x', other: 'y' }] },
      'plural-bad-exact-unsafe': { id: 'plural-bad-exact-unsafe', locale: 'en', messages: [{ n: 0, '=9007199254740992': 'x', other: 'y' }] },
      'plural-unknown-key': { id: 'plural-unknown-key', locale: 'en', messages: [{ n: 0, bogus: 'x', other: 'y' }] },
      'plural-nested': { id: 'plural-nested', locale: 'en', messages: [{ n: 0, other: { n: 0, other: 'x' } }] },
    };

    const mutableParts: (string | number)[] = ['Hello ', 0, '!'];
    const mutablePlural: Record<string, unknown> = { n: 0, '=0': 'None', one: 'One', other: ['', 0, ' items'] };
    const mutablePack = {
      id: 'good',
      locale: 'en',
      messages: ['Static', mutableParts, mutablePlural],
    };

    configureI18n({
      locale: 'en',
      load: (id) => (id === 'good' ? (mutablePack as unknown as LocalePack) : (badPacks[id] as LocalePack)),
    });

    for (const id of Object.keys(badPacks)) {
      await assert.rejects(
        () => prepareI18n([id]),
        (err: unknown) => err instanceof Error && !(err instanceof TypeError) && err.message.startsWith('[WebUI] '),
        `[WebUI] expected framework Error (not TypeError) for ${id}`,
      );
    }
    await assert.rejects(() => prepareI18n(['']), TypeError);

    await prepareI18n(['good']);
    // Mutate caller's original objects after admission.
    mutablePack.messages[0] = 'Hacked';
    mutableParts[0] = 'Hacked ';
    mutablePlural['=0'] = 'Hacked';

    const scope = _is('good');
    assert.equal(_ix(scope, 0), 'Static');
    assert.equal(_im(scope, 1, 'Alice'), 'Hello Alice!');
    assert.equal(_im(scope, 2, 0), 'None');
    assert.throws(() => _ix(scope, 1), /Expected static string program/);
    assert.throws(() => _ix(scope, 99), /Out-of-range i18n slot/);
    assert.throws(() => _im(scope, 99), /Out-of-range i18n slot/);
  });

  test('coalesces concurrent prepareI18n calls, has no pin counts, and retries after failures', async () => {
    let calls = 0;
    let resolveFirst!: (pack: LocalePack) => void;
    let shouldFail = true;
    let shouldThrowSync = true;

    configureI18n({
      locale: 'en',
      load: (id) => {
        calls++;
        if (id === 'flaky') {
          if (shouldFail) {
            shouldFail = false;
            return Promise.reject(new Error('network blip'));
          }
          return { id, locale: 'en', messages: ['Recovered'] };
        }
        if (id === 'sync-throw') {
          if (shouldThrowSync) {
            shouldThrowSync = false;
            throw new Error('sync boom');
          }
          return { id, locale: 'en', messages: ['Sync ok'] };
        }
        return new Promise<LocalePack>((resolve) => {
          resolveFirst = resolve;
        });
      },
    });

    // Coalesce concurrent requests including duplicates.
    const p1 = prepareI18n(['coalesced', 'coalesced']);
    const p2 = _ip(['coalesced']);
    assert.equal(calls, 1);
    resolveFirst({ id: 'coalesced', locale: 'en', messages: ['Ready'] });
    await Promise.all([p1, p2]);
    assert.equal(calls, 1);

    // Repeated prepareI18n does not reload or pin-count.
    await prepareI18n(['coalesced']);
    await prepareI18n(['coalesced']);
    assert.equal(calls, 1);
    assert.equal(collectI18n(new Set()), 1);

    // Retry after async rejection.
    await assert.rejects(() => prepareI18n(['flaky']), /network blip/);
    await prepareI18n(['flaky']);
    assert.equal(_ix(_is('flaky'), 0), 'Recovered');

    // Retry after synchronous throw.
    await assert.rejects(() => prepareI18n(['sync-throw']), /sync boom/);
    await prepareI18n(['sync-throw']);
    assert.equal(_ix(_is('sync-throw'), 0), 'Sync ok');
  });

  test('plural precedence (=N > CLDR category > other), multi-category locales, and strict count validation', async () => {
    configureI18n({
      locale: 'ar',
      load: (id) => ({
        id,
        locale: 'ar',
        messages: [
          {
            n: 0,
            '=0': 'exact zero',
            '=1': 'exact one',
            '=9007199254740991': 'exact max safe',
            zero: 'cldr zero',
            one: 'cldr one',
            two: 'cldr two',
            few: ['cldr few: ', 0, ''],
            many: ['cldr many: ', 0, ''],
            other: ['other: ', 0, ''],
          },
          {
            n: 1,
            '=0': ['none for ', 0, ''],
            one: ['1 for ', 0, ''],
            other: ['', 1, ' for ', 0, ''],
          },
        ],
      }),
    });
    await prepareI18n(['plurals']);
    const s = _is('plurals');

    // Exact =N wins over CLDR categories.
    assert.equal(_im(s, 0, 0), 'exact zero');
    assert.equal(_im(s, 0, -0), 'exact zero');
    assert.equal(_im(s, 0, 1), 'exact one');
    assert.equal(_im(s, 0, 9007199254740991), 'exact max safe');

    // Arabic CLDR categories: 2 -> two, 3 -> few, 11 -> many, 100 -> other.
    assert.equal(_im(s, 0, 2), 'cldr two');
    assert.equal(_im(s, 0, 3), 'cldr few: 3');
    assert.equal(_im(s, 0, 11), 'cldr many: 11');
    assert.equal(_im(s, 0, 100), 'other: 100');

    // Never coerce strings or invalid counts — strict error parity with Rust & JS SSR.
    for (const bad of [
      '1',
      '0',
      -1,
      1.5,
      Number.NaN,
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
      9007199254740992,
      null,
      undefined,
      true,
      false,
      1n,
      {},
      [],
      Symbol('n'),
    ]) {
      assert.throws(() => _im(s, 0, bad), /Invalid i18n plural count/, `expected strict error for count ${String(bad)}`);
    }
    // Missing plural selector argument throws strictly.
    assert.throws(() => _im(s, 0), /Missing i18n plural selector/);
    assert.throws(() => _im(s, 1, 'Alice'), /Missing i18n plural selector/);

    // Non-zero selector arg index and reordered args.
    assert.equal(_im(s, 1, 'Alice', 0), 'none for Alice');
    assert.equal(_im(s, 1, 'Alice', 1), '1 for Alice');
    assert.equal(_im(s, 1, 'Alice', 100), '100 for Alice');
  });

  test('_im supports all 16 positional args, repeated args, constant gaps, and strict scalar/index errors', async () => {
    configureI18n({
      locale: 'en',
      load: (id) => ({
        id,
        locale: 'en',
        messages: [
          ['', 15, '-', 0, '-', 15, ''],
          ['[', 0, '|', 1, '|', 2, '|', 3, '|', 4, ']'],
        ],
      }),
    });
    await prepareI18n(['args']);
    const s = _is('args');

    assert.equal(
      _im(s, 0, 'first', void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, void 0, 'last'),
      'last-first-last',
    );
    assert.equal(
      _im(s, 1, -0, false, 99n, null, undefined),
      '[0|false|99||]',
    );

    // Non-scalar and non-finite arguments throw strictly (parity with Rust & JS SSR).
    for (const bad of [{}, [], Object.create(null), () => {}, Symbol('secret')]) {
      assert.throws(() => _im(s, 1, bad, true, 1, '', ''), /Non-scalar i18n argument/);
    }
    for (const nonFinite of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
      assert.throws(() => _im(s, 1, nonFinite, true, 1, '', ''), /Invalid non-finite i18n argument/);
    }

    // Out-of-range arg indices and invalid slot indices throw strictly (no fallback).
    assert.throws(() => _im(s, 0, 'only-one-arg'), /Out-of-range i18n argument index/);
    assert.throws(() => _im(s, -1, 'a'), /Out-of-range i18n slot/);
    assert.throws(() => _im(s, 1.5, 'a'), /Out-of-range i18n slot/);
    assert.throws(() => _im(s, Number.NaN, 'a'), /Out-of-range i18n slot/);
    assert.throws(() => _ix(s, -1), /Out-of-range i18n slot/);
    assert.throws(() => _ix(s, 0.5), /Out-of-range i18n slot/);
    assert.throws(() => _ix(s, Number.NaN), /Out-of-range i18n slot/);
  });

  test('_ii rejects invalid element, text-node, and attribute indices strictly', () => {
    const env = installDomEnv();
    try {
      const tpl = env.doc.createElement('template');
      tpl.innerHTML = '<div><span>\u200b</span></div>';
      const frag = tpl.content as unknown as DocumentFragment;
      assert.throws(() => _ii(frag, [[-1, 0, 'x']]), /Invalid i18n target element index/);
      assert.throws(() => _ii(frag, [[99, 0, 'x']]), /Out-of-range i18n target element index/);
      assert.throws(() => _ii(frag, [[2, 5, 'x']]), /Out-of-range i18n text node index/);
      assert.throws(() => _ii(frag, [[1, 0, 'x']]), /Expected text node/);
      assert.throws(() => _ii(frag, [[0, 'title', 'x']]), /Invalid i18n attribute target/);
      assert.throws(() => _ii(frag, [[1, '', 'x']]), /Invalid i18n attribute target/);
    } finally {
      env.restore();
    }
  });

  test('literal injection safety in _im and _ii (no dynamic HTML parsing)', async () => {
    const env = installDomEnv();
    try {
      const payload = '<script>alert("xss")</script><img src=x onerror=alert(1)>';
      configureI18n({
        locale: 'en',
        load: (id) => ({
          id,
          locale: 'en',
          messages: [payload, ['User: ', 0, '']],
        }),
      });
      await prepareI18n(['xss']);
      const s = _is('xss');

      assert.equal(_im(s, 1, payload), `User: ${payload}`);

      const box: AotHtmlBox = {
        h: '<div>\u200b<button>\u200b</button></div>',
        i(frag) {
          _ii(frag, [
            [1, 0, _ix(s, 0)],
            [2, 'aria-label', _ix(s, 0)],
            [2, 0, ''],
          ]);
        },
      };
      registerTrustedBox(box);
      const frag = _clf(box, env.doc as unknown as Document, null, 0) as unknown as FakeContainer;
      const div = frag.firstElementChild!;
      assert.equal(div.childNodes.length, 2, 'must not parse injected tags into child elements');
      assert.equal((div.childNodes[0] as FakeText).data, payload);
      const btn = div.childNodes[1] as FakeElement;
      assert.equal(btn.getAttribute('aria-label'), payload);
      assert.equal(btn.childNodes.length, 1, 'empty localized string must preserve text node ordinal');
      assert.equal((btn.childNodes[0] as FakeText).data, '');
    } finally {
      env.restore();
    }
  });

  test('_ii runs on cold HTML & foreign SVG boxes before upgrade, and collectI18n invalidates prototypes + _il cache', async () => {
    const env = installDomEnv();
    try {
      let initCount = 0;
      let svgInitCount = 0;
      let leafInitCount = 0;

      configureI18n({
        locale: 'en',
        load: (id) => ({
          id,
          locale: 'en',
          messages: id === 'keep' ? ['Kept'] : ['Title', 'Close', 'SVG Label', 'Row Label'],
        }),
      });
      await prepareI18n(['keep', 'drop']);
      const sKeep = _is('keep');
      const sDrop = _is('drop');

      const keepBox: AotHtmlBox = {
        h: '<p>\u200b</p>',
        i(frag) {
          _ii(frag, [[1, 0, _ix(sKeep, 0)]]);
        },
      };
      const htmlBox: AotHtmlBox = {
        h: '\u200b<div><span>\u200b</span><button>\u200b</button></div>',
        i(frag) {
          initCount++;
          _ii(frag, [
            [0, 0, _ix(sDrop, 0)],
            [2, 0, _ix(sDrop, 0)],
            [3, 'title', _ix(sDrop, 1)],
            [3, 0, _ix(sDrop, 1)],
          ]);
        },
      };
      const svgBox: AotHtmlBox = {
        h: '<g><title>\u200b</title></g>',
        i(frag) {
          svgInitCount++;
          _ii(frag, [[2, 0, _ix(sDrop, 2)]]);
        },
      };
      const leafBox: AotHtmlBox = {
        h: '<li><span></span><small>\u200b</small></li>',
        i(frag) {
          leafInitCount++;
          _ii(frag, [[3, 0, _ix(sDrop, 3)]]);
        },
      };

      for (const b of [keepBox, htmlBox, svgBox, leafBox]) registerTrustedBox(b);

      // Mount HTML box with hasCE=1 and verify localization ran BEFORE customElements.upgrade().
      let seenTextAtUpgrade = '';
      (globalThis.customElements as unknown as { upgrade: (n: FakeNode) => void }).upgrade = (node) => {
        seenTextAtUpgrade = (node.childNodes[0] as FakeText).data;
      };
      const staged1 = _clf(htmlBox, env.doc as unknown as Document, null, 1) as unknown as FakeContainer;
      assert.equal(seenTextAtUpgrade, 'Title');
      assert.equal((staged1.childNodes[0] as FakeText).data, 'Title');
      assert.equal(initCount, 1);

      // Second clone hits cache — box.i is NOT re-run.
      _clf(htmlBox, env.doc as unknown as Document, null, 0);
      assert.equal(initCount, 1);

      // Foreign SVG context runs box.i on cold parse too.
      const svgCtx = env.doc.createElementNS('http://www.w3.org/2000/svg', 'svg');
      const svgStaged = _clf(svgBox, env.doc as unknown as Document, svgCtx as unknown as Element, 0) as unknown as FakeElement;
      const g = svgStaged.firstElementChild!;
      const titleEl = g.firstElementChild!;
      assert.equal((titleEl.firstChild as FakeText).data, 'SVG Label');
      assert.equal(svgInitCount, 1);

      // Keep box cached too.
      _clf(keepBox, env.doc as unknown as Document, null, 0);

      // Localized fast leaf (_il) caches prototype on scope handle.
      const proto1 = _il(sDrop, leafBox, [0, ~1], [1]);
      const proto2 = _il(sDrop, leafBox, [0, ~1], [1]);
      assert.strictEqual(proto1, proto2);
      assert.equal(leafInitCount, 1);
      assert.equal(((proto1 as unknown as FakeElement).childNodes[1].firstChild as FakeText).data, 'Row Label');

      // Evict 'drop', keep 'keep'.
      assert.equal(collectI18n(new Set(['keep'])), 1);
      assert.equal(_ix(sKeep, 0), 'Kept');
      assert.throws(() => _ix(sDrop, 0), /Missing i18n pack/);
      assert.throws(() => _il(sDrop, leafBox, [0, ~1], [1]), /Missing i18n pack/);
      // Only keepBox remains in tplCache (htmlBox, svgBox, leafBox evicted!).
      assert.equal(getTplCacheSize(), 1);

      // Reload 'drop' and verify prototypes rebuild cleanly.
      await prepareI18n(['drop']);
      _clf(htmlBox, env.doc as unknown as Document, null, 0);
      assert.equal(initCount, 2);
      const proto3 = _il(sDrop, leafBox, [0, ~1], [1]);
      assert.notStrictEqual(proto3, proto1);
      assert.equal(leafInitCount, 2);
    } finally {
      env.restore();
    }
  });

  test('collectI18n handles in-flight prepareI18n races cleanly', async () => {
    const resolvers = new Map<string, (pack: LocalePack) => void>();
    let loadCalls = 0;

    configureI18n({
      locale: 'en',
      load: (id) => {
        loadCalls++;
        return new Promise<LocalePack>((resolve) => {
          resolvers.set(id, resolve);
        });
      },
    });

    // Race 1: collectI18n evicts while r1 is in-flight -> must NOT resurrect r1.
    const p1 = prepareI18n(['r1']);
    assert.equal(collectI18n(new Set()), 0);
    resolvers.get('r1')!({ id: 'r1', locale: 'en', messages: ['Stale'] });
    await assert.rejects(p1, /cancelled by collection/);
    assert.throws(() => _ix(_is('r1'), 0), /Missing i18n pack/);

    // Race 2: collectI18n runs while r2 is in-flight, then a new prepareI18n(['r2']) joins before resolve -> coalesces & admits!
    const p2a = prepareI18n(['r2']);
    assert.equal(loadCalls, 2);
    collectI18n(new Set());
    const p2b = prepareI18n(['r2']);
    assert.equal(loadCalls, 2, 'must coalesce onto the in-flight load');
    resolvers.get('r2')!({ id: 'r2', locale: 'en', messages: ['Fresh'] });
    await Promise.all([p2a, p2b]);
    assert.equal(_ix(_is('r2'), 0), 'Fresh');

    // Race 3: collectI18n keeps r3 in liveIds while in-flight -> admits cleanly.
    const p3 = prepareI18n(['r3']);
    collectI18n(new Set(['r2', 'r3']));
    resolvers.get('r3')!({ id: 'r3', locale: 'en', messages: ['Live'] });
    await p3;
    assert.equal(_ix(_is('r3'), 0), 'Live');
  });

  for (const fastMode of ['sync', 'async'] as const) {
    test(`a multi-scope preparation rejects if an earlier ${fastMode} scope is collected`, async () => {
      let finish!: (pack: LocalePack) => void;
      configureI18n({
        locale: 'en',
        load(id) {
          if (id === 'slow') return new Promise<LocalePack>(resolve => { finish = resolve; });
          const pack = { id, locale: 'en', messages: ['Fast'] };
          return fastMode === 'sync' ? pack : Promise.resolve(pack);
        },
      });
      const batch = prepareI18n(['fast', 'slow']);
      await prepareI18n(['fast']);
      assert.equal(collectI18n(new Set(['slow'])), 1);
      finish({ id: 'slow', locale: 'en', messages: ['Slow'] });
      await assert.rejects(batch, /cancelled by collection/);
      assert.throws(() => _ix(_is('fast'), 0), /Missing i18n pack/);
      await prepareI18n(['fast', 'slow']);
      assert.equal(_ix(_is('fast'), 0), 'Fast');
      assert.equal(_ix(_is('slow'), 0), 'Slow');
    });
  }

  test('a missing pack cannot register a lazy module or redirect its script retry', async () => {
    const env = installDomEnv();
    try {
      let loads = 0;
      let imports = 0;
      let registered = 0;
      configureI18n({
        locale: 'en',
        async load(id) {
          if (++loads === 1) throw new Error('Unavailable: https://example.test/data.json');
          return { id, locale: 'en', messages: ['Ready'] };
        },
      });
      const load = async () => {
        imports++;
        return { register() {
          assert.equal(_ix(_is('retry'), 0), 'Ready');
          registered++;
        } };
      };
      const id = 'x-retry::r0';
      _rll([[id, load, 0, 0, 0, 0, 0, ['retry']]]);
      const open = fakeWindow.__webui._lp;
      assert.ok(open);
      await assert.rejects(open(id), { transient: true });
      assert.equal(registered, 0);
      await open(id);
      assert.equal(imports, 2);
      assert.equal(loads, 2);
      assert.equal(registered, 1);
    } finally {
      env.restore();
    }
  });

  test('promotion while import is pending waits for a collected pack to be admitted again', async () => {
    const env = installDomEnv();
    try {
      const id = 'x-prefetch::r0';
      const code = Promise.withResolvers<{ register(): void }>();
      const refreshed = Promise.withResolvers<LocalePack>();
      const first = Promise.withResolvers<void>();
      const pack = { id: 's', locale: 'en', messages: ['Loaded'] };
      let attempts = 0;
      configureI18n({ locale: 'en', load() {
        if (++attempts !== 1) return refreshed.promise;
        first.resolve();
        return pack;
      } });
      const block = _stb({ h: '<p></p>' });
      _rll([[id, () => code.promise, 0, 0, 0, 0, 0, ['s']]]);
      assert.ok(lazyAotEngine && fakeWindow.__webui._lp);
      const prefetch = lazyAotEngine.p('x-prefetch');
      await first.promise;
      assert.equal(collectI18n(new Set()), 1);
      const open = fakeWindow.__webui._lp(id);
      code.resolve({ register() {
        assert.equal(_ix(_is('s'), 0), 'Loaded');
        _rlz(id, block);
      } });
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(attempts, 2);
      assert.equal(_glz(id), undefined);
      refreshed.resolve(pack);
      await prefetch;
      assert.equal(await open, block);
      assert.equal(_glz(id), block);
    } finally {
      env.restore();
    }
  });

  for (const phase of ['initial', 'reopen', 'promotion'] as const) {
    test(`lazy ${phase} rejects collected translations while scripts are pending and retries without reimporting`, async () => {
      const env = installDomEnv();
      try {
        const owner = `x-script-${phase}`;
        const id = `${owner}::r0`;
        const block = _stb({ h: '<p></p>' });
        const started = Promise.withResolvers<void>();
        const script = Promise.withResolvers<void>();
        let imports = 0;
        let loads = 0;
        let scripts = 0;
        configureI18n({ locale: 'en', load(scope) {
          loads++;
          return { id: scope, locale: 'en', messages: ['Ready'] };
        } });
        _rll([[id, async () => {
          imports++;
          return { register() { _rlz(id, block); } };
        }, 0, 0, [() => {
          scripts++;
          started.resolve();
          return script.promise;
        }], 0, 0, ['label']]]);

        const open = fakeWindow.__webui._lp;
        assert.ok(open && lazyAotEngine);
        if (phase !== 'initial') {
          const prefetch = lazyAotEngine.p(owner);
          // Promote an in-flight prefetch or reopen an already registered block.
          await (phase === 'promotion' ? started.promise : prefetch);
        }
        const pending = open(id);
        await new Promise(resolve => setImmediate(resolve));
        assert.equal(_glz(id), block);
        assert.equal(collectI18n(new Set()), 1);
        script.resolve();
        await assert.rejects(pending, { transient: true });
        assert.equal(_glz(id), undefined);

        assert.equal(await open(id), block);
        assert.equal(_ix(_is('label'), 0), 'Ready');
        assert.deepEqual([imports, scripts, loads], [1, 1, 2]);
      } finally {
        env.restore();
      }
    });
  }

  test('collection during lazy style installation fails activation before mounting', async () => {
    const env = installDomEnv();
    try {
      const id = 'x-style::r0';
      const block = _stb({ h: '<p></p>' });
      const styling = Promise.withResolvers<void>();
      const styles = Promise.withResolvers<void>();
      installComponentStyleRuntime({
        install: () => undefined,
        lz() { styling.resolve(); return styles.promise; },
      });
      configureI18n({ locale: 'en', load: scope => ({ id: scope, locale: 'en', messages: ['Ready'] }) });
      _rll([[id, async () => ({ register() { _rlz(id, block); } }), 0, 0, 0, 0, 0, ['label']]]);
      const host = Object.assign(new EventTarget(), {
        isConnected: true, nodeType: 1, ownerDocument: document, getRootNode: (): Node => document,
      }) as AotHost;
      const view = _vw(host, undefined, undefined, 0, 1, 0, () => {});
      const anchor = { get parentNode(): ParentNode | null { return host; } } as Comment;
      view.cd[0] = anchor;
      let transient = false;
      host.addEventListener('lazyerror', event => {
        event.preventDefault();
        transient = (event as CustomEvent<{ transient: boolean }>).detail.transient;
      });
      let mounts = 0;
      assert.ok(lazyAotEngine);
      lazyAotEngine.t(host, view, 0, anchor, id, false, 0, undefined, undefined, () => { mounts++; });
      const completion = requestWhenRendered(host);
      await styling.promise;
      assert.equal(collectI18n(new Set()), 1);
      styles.resolve();
      await assert.rejects(completion, /translations were collected/);
      assert.equal(transient, true);
      assert.equal(mounts, 0);
    } finally {
      env.restore();
    }
  });

  test('lazy region reopening after collectI18n re-prepares evicted i18n scopes without re-importing module', async () => {
    const env = installDomEnv();
    try {
      let packLoads = 0;
      let moduleImports = 0;

      configureI18n({
        locale: 'en',
        load: (id) => {
          packLoads++;
          return { id, locale: 'en', messages: ['Lazy text'] };
        },
      });
      await prepareI18n(['lazy-s1']);
      assert.equal(packLoads, 1);

      const block: AotBlockSpec = _stb({ h: '<div>\u200b</div>' });

      _rll([[
        'x-host::r0',
        async () => {
          moduleImports++;
          return { register() { _rlz('x-host::r0', block); } };
        },
        0, 0, 0, 0, 0, ['lazy-s1'],
      ]]);
      _rlz('x-host::r0', block);

      // While scope is admitted, _glz returns block synchronously.
      assert.strictEqual(_glz('x-host::r0'), block);

      // Evict lazy scope while module remains registered.
      assert.equal(collectI18n(new Set()), 1);
      assert.equal(_glz('x-host::r0'), undefined, '_glz must force async re-prepare after eviction');

      // Reopen via lazy loader bridge (_lp): re-prepares i18n without re-importing JS module!
      const lp = fakeWindow.__webui._lp;
      assert.ok(lp);
      const reopened = await lp('x-host::r0');
      assert.strictEqual(reopened, block);
      assert.equal(moduleImports, 0, 'already-registered module must not be re-imported');
      assert.equal(packLoads, 2, 'evicted i18n scope must be reloaded on reopen');
      assert.equal(_ix(_is('lazy-s1'), 0), 'Lazy text');
      assert.strictEqual(_glz('x-host::r0'), block);
    } finally {
      env.restore();
    }
  });

  test('collectI18n releases admitted packs, template fragments, and _il prototypes for GC (WeakRef)', async () => {
    const env = installDomEnv();
    async function collectAfterTurn(): Promise<void> {
      const { setFlagsFromString } = await import('node:v8');
      const { runInNewContext } = await import('node:vm');
      setFlagsFromString('--expose-gc');
      const gc = runInNewContext('gc') as () => void;
      await new Promise((resolve) => setTimeout(resolve, 0));
      gc();
    }

    try {
      configureI18n({
        locale: 'en',
        load: (id) => ({
          id,
          locale: 'en',
          messages: [`Static-${id}`, ['Dynamic ', 0, '']],
        }),
      });
      await prepareI18n(['gc-keep', 'gc-drop']);

      const sKeep = _is('gc-keep');
      const sDrop = _is('gc-drop');

      let htmlFragRef!: WeakRef<DocumentFragment>;
      let svgFragRef!: WeakRef<DocumentFragment>;
      let keepFragRef!: WeakRef<DocumentFragment>;
      let leafProtoRef!: WeakRef<Element>;
      let dropMsgsRef!: WeakRef<object>;
      let keepMsgsRef!: WeakRef<object>;

      (() => {
        const keepBox: AotHtmlBox = {
          h: '<p>\u200b</p>',
          i(frag) {
            keepFragRef = new WeakRef(frag);
            _ii(frag, [[1, 0, _ix(sKeep, 0)]]);
          },
        };
        const htmlBox: AotHtmlBox = {
          h: '<div>\u200b</div>',
          i(frag) {
            htmlFragRef = new WeakRef(frag);
            _ii(frag, [[1, 0, _ix(sDrop, 0)]]);
          },
        };
        const svgBox: AotHtmlBox = {
          h: '<g><title>\u200b</title></g>',
          i(frag) {
            svgFragRef = new WeakRef(frag);
            _ii(frag, [[2, 0, _ix(sDrop, 0)]]);
          },
        };
        const leafBox: AotHtmlBox = {
          h: '<li><span></span><small>\u200b</small></li>',
          i(frag) {
            _ii(frag, [[3, 0, _ix(sDrop, 0)]]);
          },
        };

        for (const b of [keepBox, htmlBox, svgBox, leafBox]) registerTrustedBox(b);

        _clf(keepBox, env.doc as unknown as Document, null, 0);
        _clf(htmlBox, env.doc as unknown as Document, null, 0);
        const svgCtx = env.doc.createElementNS('http://www.w3.org/2000/svg', 'svg');
        _clf(svgBox, env.doc as unknown as Document, svgCtx as unknown as Element, 0);
        const proto = _il(sDrop, leafBox, [0, ~1], [1]);
        leafProtoRef = new WeakRef(proto);
        dropMsgsRef = new WeakRef(sDrop.m!);
        keepMsgsRef = new WeakRef(sKeep.m!);
      })();

      assert.notEqual(dropMsgsRef.deref(), undefined);
      assert.notEqual(htmlFragRef.deref(), undefined);
      assert.notEqual(svgFragRef.deref(), undefined);
      assert.notEqual(leafProtoRef.deref(), undefined);

      assert.equal(collectI18n(new Set(['gc-keep'])), 1);

      await collectAfterTurn();
      await collectAfterTurn();

      assert.equal(dropMsgsRef.deref(), undefined, 'evicted scope messages must be garbage-collected');
      assert.equal(htmlFragRef.deref(), undefined, 'evicted HTML template fragment must be garbage-collected');
      assert.equal(svgFragRef.deref(), undefined, 'evicted foreign SVG fragment must be garbage-collected');
      assert.equal(leafProtoRef.deref(), undefined, 'evicted _il leaf prototype must be garbage-collected');
      assert.notEqual(keepMsgsRef.deref(), undefined, 'live scope messages must remain retained');
      assert.notEqual(keepFragRef.deref(), undefined, 'live scope template fragment must remain retained');
    } finally {
      env.restore();
    }
  });

  test('stateful fast-check model: prepareI18n / collectI18n / pending load interleavings', async () => {
    const scopePool = ['s0', 's1', 's2', 's3'] as const;
    type ScopeId = (typeof scopePool)[number];

    type Action =
      | { kind: 'acquire'; id: ScopeId }
      | { kind: 'prepare'; ids: ScopeId[] }
      | { kind: 'collect'; live: ScopeId[] }
      | { kind: 'resolve'; id: ScopeId; valid: boolean }
      | { kind: 'reject'; id: ScopeId };

    const arbScope = fc.constantFrom<ScopeId>(...scopePool);
    const arbAction: fc.Arbitrary<Action> = fc.oneof(
      fc.record({ kind: fc.constant('acquire' as const), id: arbScope }),
      fc.record({ kind: fc.constant('prepare' as const), ids: fc.array(arbScope, { minLength: 0, maxLength: 4 }) }),
      fc.record({ kind: fc.constant('collect' as const), live: fc.array(arbScope, { minLength: 0, maxLength: 4 }) }),
      fc.record({ kind: fc.constant('resolve' as const), id: arbScope, valid: fc.boolean() }),
      fc.record({ kind: fc.constant('reject' as const), id: arbScope }),
    );

    await fc.assert(
      fc.asyncProperty(fc.array(arbAction, { minLength: 1, maxLength: 30 }), async (actions) => {
        __resetI18nForTests();

        interface PendingDeferred {
          resolve: (pack: LocalePack) => void;
          reject: (err: Error) => void;
          evicted: boolean;
        }

        const modelLoaded = new Set<ScopeId>();
        const modelPending = new Map<ScopeId, PendingDeferred>();
        const acquired = new Map<ScopeId, ReturnType<typeof _is>>();
        const trackedPromises: Promise<unknown>[] = [];
        let loadCount = 0;

        configureI18n({
          locale: 'en',
          load: (rawId) => {
            const id = rawId as ScopeId;
            loadCount++;
            assert.equal(modelPending.has(id), false, `duplicate concurrent load for ${id}`);
            let resolve!: (pack: LocalePack) => void;
            let reject!: (err: Error) => void;
            const promise = new Promise<LocalePack>((res, rej) => {
              resolve = res;
              reject = rej;
            });
            modelPending.set(id, { resolve, reject, evicted: false });
            return promise;
          },
        });

        for (const action of actions) {
          if (action.kind === 'acquire') {
            acquired.set(action.id, _is(action.id));
          } else if (action.kind === 'prepare') {
            const expectedNewLoads = new Set<ScopeId>();
            for (const id of action.ids) {
              if (!modelLoaded.has(id)) {
                const pending = modelPending.get(id);
                if (pending) pending.evicted = false;
                else expectedNewLoads.add(id);
              }
            }
            const beforeLoads = loadCount;
            const p = prepareI18n(action.ids);
            trackedPromises.push(p.catch(() => {}));
            assert.equal(loadCount - beforeLoads, expectedNewLoads.size, 'coalescing load count mismatch');
          } else if (action.kind === 'collect') {
            const liveSet = new Set<string>(action.live);
            let expectedEvicted = 0;
            for (const id of [...modelLoaded]) {
              if (!liveSet.has(id)) {
                modelLoaded.delete(id);
                expectedEvicted++;
              }
            }
            for (const [id, pending] of modelPending) {
              if (!liveSet.has(id)) pending.evicted = true;
            }
            const actualEvicted = collectI18n(liveSet);
            assert.equal(actualEvicted, expectedEvicted, 'collectI18n evicted count mismatch');
          } else if (action.kind === 'resolve') {
            const pending = modelPending.get(action.id);
            if (!pending) continue;
            modelPending.delete(action.id);
            if (action.valid) {
              pending.resolve({ id: action.id, locale: 'en', messages: [`ok:${action.id}`] });
              if (!pending.evicted) modelLoaded.add(action.id);
            } else {
              pending.resolve({ id: 'wrong-id', locale: 'en', messages: [] });
            }
            await new Promise((r) => setTimeout(r, 0));
          } else if (action.kind === 'reject') {
            const pending = modelPending.get(action.id);
            if (!pending) continue;
            modelPending.delete(action.id);
            pending.reject(new Error('transient'));
            await new Promise((r) => setTimeout(r, 0));
          }

          // Verify acquired handles match the model without forcing _is() on unacquired scopes.
          for (const [id, handle] of acquired) {
            if (modelLoaded.has(id)) {
              assert.equal(_ix(handle, 0), `ok:${id}`);
            } else {
              assert.throws(() => _ix(handle, 0), /Missing i18n pack/);
            }
          }
        }

        // Verify all scopes (including those never acquired earlier) match the final model.
        for (const id of scopePool) {
          const handle = _is(id);
          if (modelLoaded.has(id)) {
            assert.equal(_ix(handle, 0), `ok:${id}`);
          } else {
            assert.throws(() => _ix(handle, 0), /Missing i18n pack/);
          }
        }

        // Drain any still-pending loads cleanly.
        for (const [id, pending] of modelPending) {
          pending.resolve({ id, locale: 'en', messages: [`ok:${id}`] });
        }
        await Promise.all(trackedPromises);
      }),
      { numRuns: 60, seed: 0x1818_2026 },
    );
  });

  test('flat plural =0/-0 slot, Arabic prototype-pollution isolation, and unreferenced scope eviction', async () => {
    configureI18n({
      locale: 'ar',
      load: (id) => ({
        id,
        locale: 'ar',
        messages: [
          { n: 0, '=0': '', '=1': 'exact-one', one: 'cat-one', other: ['', 0, ' items'] },
          { n: 0, '=0': ['zero:', 0, ''], other: 'nonzero' },
          { n: 0, one: 'one-only', other: 'fallback' },
        ],
      }),
    });

    // Prepare without calling _is() first, then evict and verify zero retained pack.
    await prepareI18n(['unreferenced']);
    assert.equal(collectI18n(new Set()), 1);
    assert.equal(collectI18n(new Set()), 0);
    await prepareI18n(['unreferenced']);

    const proto = Object.prototype as Record<string, unknown>;
    proto['zero'] = 'polluted-zero';
    proto['two'] = 'polluted-two';
    proto['few'] = 'polluted-few';
    proto['many'] = 'polluted-many';
    try {
      await prepareI18n(['p']);
      const s = _is('p');
      assert.equal(_im(s, 0, 0), '');
      assert.equal(_im(s, 0, -0), '');
      assert.equal(_im(s, 0, 1), 'exact-one');
      assert.equal(_im(s, 0, 2), '2 items');
      assert.equal(_im(s, 1, -0), 'zero:0');
      assert.equal(_im(s, 1, 3), 'nonzero');
      // Arabic selects zero (0), one (1), two (2), few (3), many (11), other (100).
      // All omitted categories must fall back to "other", never inherited Object.prototype keys.
      assert.equal(_im(s, 2, 0), 'fallback');
      assert.equal(_im(s, 2, 1), 'one-only');
      assert.equal(_im(s, 2, 2), 'fallback');
      assert.equal(_im(s, 2, 3), 'fallback');
      assert.equal(_im(s, 2, 11), 'fallback');
      assert.equal(_im(s, 2, 100), 'fallback');
    } finally {
      delete proto['zero'];
      delete proto['two'];
      delete proto['few'];
      delete proto['many'];
    }
  });

  test('production bundle (__WEBUI_DEV__ = false) strips diagnostic prose while keeping compact error codes', async () => {
    const { createRequire } = await import('node:module');
    const { dirname, resolve } = await import('node:path');
    const { fileURLToPath } = await import('node:url');
    const here = dirname(fileURLToPath(import.meta.url));
    const repoRoot = resolve(here, '..', '..', '..');
    const require = createRequire(resolve(repoRoot, 'packages/webui-test-support/package.json'));
    const { build } = require('esbuild') as {
      build: (opts: Record<string, unknown>) => Promise<{ outputFiles: Array<{ text: string }> }>;
    };
    const result = await build({
      absWorkingDir: repoRoot,
      stdin: {
        contents: `export { configureI18n, prepareI18n, collectI18n } from './i18n.js';\nexport { _is, _ix, _im } from './element/i18n-aot.js';`,
        resolveDir: here,
        loader: 'js',
      },
      bundle: true,
      minify: true,
      format: 'esm',
      target: 'es2022',
      write: false,
      define: { __WEBUI_DEV__: 'false' },
    });
    const code = result.outputFiles[0].text;
    assert.equal(code.includes('expected an odd-length array'), false);
    assert.equal(code.includes('Missing mandatory "other"'), false);
    assert.equal(code.includes('Out-of-range i18n slot'), false);
    assert.equal(code.includes('expected nonnegative safe integer'), false);

    const mod = await import(`data:text/javascript;base64,${Buffer.from(code, 'utf8').toString('base64')}`) as {
      configureI18n: typeof configureI18n;
      prepareI18n: typeof prepareI18n;
      collectI18n: typeof collectI18n;
      _is: typeof _is;
      _ix: typeof _ix;
      _im: typeof _im;
    };
    assert.throws(
      () => mod.configureI18n(null as unknown as { locale: string; load: () => LocalePack }),
      (err: unknown) => err instanceof TypeError && err.message === '[WebUI] i18n:config',
    );
    await assert.rejects(() => mod.prepareI18n(['s']), /\[WebUI\] i18n:config/);
    assert.throws(
      () => mod.collectI18n(null as unknown as Set<string>),
      (err: unknown) => err instanceof TypeError && err.message === '[WebUI] i18n:config',
    );

    let resolvePending!: (pack: LocalePack) => void;
    mod.configureI18n({
      locale: 'en',
      load: (id) => {
        if (id === 'good') {
          return { id, locale: 'en', messages: ['OK', { n: 0, '=0': 'None', one: 'One', other: ['', 0, ' items'] }, ['Hi ', 0, '!']] };
        }
        if (id === 'pending') {
          return new Promise<LocalePack>((resolve) => { resolvePending = resolve; });
        }
        return { id: 'wrong', locale: 'en', messages: [] };
      },
    });
    await assert.rejects(() => mod.prepareI18n(['bad']), /\[WebUI\] i18n:pack:bad/);
    const cancelled = mod.prepareI18n(['pending']);
    mod.collectI18n(new Set());
    resolvePending({ id: 'pending', locale: 'en', messages: ['Late'] });
    await assert.rejects(() => cancelled, /\[WebUI\] i18n:cancelled:pending/);

    await mod.prepareI18n(['good']);
    const s = mod._is('good');
    assert.equal(mod._ix(s, 0), 'OK');
    assert.equal(mod._im(s, 1, 0), 'None');
    assert.equal(mod._im(s, 1, 3), '3 items');
    assert.equal(mod._im(s, 2, 'Ada'), 'Hi Ada!');
    assert.throws(() => mod._ix(s, 9), /\[WebUI\] i18n:slot/);
    assert.throws(() => mod._im(s, 1, -1), /\[WebUI\] i18n:count/);
    assert.throws(() => mod._im(s, 2, {}), /\[WebUI\] i18n:arg/);
    assert.equal(mod.collectI18n(new Set()), 1);
    assert.throws(() => mod._ix(s, 0), /\[WebUI\] i18n:missing:good/);
  });
});
