// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  registerTrustedTemplateBlock,
  resolveCspNonce,
  setImportMapContent,
  setImportMapJson,
  setTemplateContent,
  trustedTypesPolicy,
} from './trusted-types-policy.js';
import { startRuntime } from './runtime.js';
import { cloneTemplateContent, createTemplateContainer, getTemplateFragment } from './template-content.js';
import { getTemplateSSRLayout } from './template-layout.js';
import type { TemplateBlockMeta } from './template-types.js';

interface Rules {
  createHTML(input: string, capability: object): string;
  createScript(input: string, capability: object): string;
}

class Trusted {
  constructor(readonly value: string, readonly kind: 'html' | 'script') {}
  toString(): string { return this.value; }
}

function fixture(options: { absent?: boolean; denied?: boolean } = {}) {
  let rules: Rules | undefined;
  let creations = 0;
  let conversions = 0;
  const parsed: (Trusted | string)[] = [];
  const container = (localName: string, namespaceURI = 'http://www.w3.org/1999/xhtml') => {
    const attributes = new Map<string, string>();
    const element = {
      localName, namespaceURI, firstChild: null,
      getAttribute(name: string) { return attributes.get(name) ?? null; },
      setAttribute(name: string, value: string) { attributes.set(name, value); },
      set innerHTML(value: Trusted | string) {
        if (options.absent) assert.equal(typeof value, 'string');
        else {
          assert.ok(value instanceof Trusted);
          assert.equal(value.kind, 'html');
        }
        parsed.push(value);
      },
    };
    if (localName === 'template') Object.defineProperty(element, 'content', { value: { ownerDocument: document } });
    return element;
  };
  const names = new Set<string>();
  const fakeWindow = {
    trustedTypes: options.absent ? undefined : {
      createPolicy(name: string, supplied: Rules) {
        creations++;
        assert.equal(name, 'webui');
        if (options.denied || names.has(name)) throw new TypeError('CSP denied name');
        names.add(name);
        rules = supplied;
        return {
          createHTML(input: string, capability: object) {
            conversions++;
            return new Trusted(supplied.createHTML(input, capability), 'html');
          },
          createScript(input: string, capability: object) {
            return new Trusted(supplied.createScript(input, capability), 'script');
          },
        };
      },
    },
  };
  Object.defineProperty(globalThis, 'window', { value: fakeWindow, configurable: true });
  Object.defineProperty(globalThis, 'HTMLElement', { value: class {}, configurable: true });
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: {
      createElement(tag: string) {
        if (tag === 'script') return { textContent: '', remove() {} };
        return container(tag);
      },
      createElementNS(namespace: string, name: string) { return container(name, namespace); },
      createDocumentFragment() { return {}; },
      importNode(node: object, deep: boolean) {
        assert.equal(deep, true);
        return { cloned: node };
      },
    },
  });
  return {
    parsed,
    get rules() { return rules!; },
    get creations() { return creations; },
    get conversions() { return conversions; },
  };
}

test('registration is lazy and policy denial propagates without a string fallback', () => {
  const f = fixture({ denied: true });
  const meta = { h: '<p>Compiler output</p>' };
  registerTrustedTemplateBlock(meta);
  assert.equal(f.creations, 0);
  assert.throws(() => getTemplateFragment(meta), error =>
    error instanceof Error &&
    error.message.includes('Could not create Trusted Types policy') &&
    error.message.includes('Allow "webui" in CSP') &&
    error.cause instanceof TypeError);
  assert.equal(f.creations, 1);
  assert.equal(f.conversions, 0);
  assert.deepEqual(f.parsed, []);
});

test('SSR layout checks compiler trust without parsing HTML or creating a trusted HTML value', () => {
  const f = fixture();
  const meta: TemplateBlockMeta = { h: '<p>Compiler output</p>', l: [3, 1] };
  registerTrustedTemplateBlock(meta);
  assert.equal(getTemplateSSRLayout(meta), meta.l);
  assert.equal(getTemplateSSRLayout(meta), meta.l);
  assert.equal(f.creations, 1);
  assert.equal(f.conversions, 0);
  assert.deepEqual(f.parsed, []);
});

test('SSR topology cannot bypass policy denial or modified compiler HTML checks', () => {
  const denied = fixture({ denied: true });
  const meta: TemplateBlockMeta = { h: '<p>Compiler output</p>', l: [3, 1] };
  registerTrustedTemplateBlock(meta);
  assert.throws(() => getTemplateSSRLayout(meta), /Allow "webui" in CSP/);
  assert.equal(denied.conversions, 0);
  fixture();
  registerTrustedTemplateBlock(meta);
  meta.h = '<p>Modified</p>';
  assert.throws(() => getTemplateSSRLayout(meta), /Unregistered or modified/);
});

test('malformed SSR layout fails explicitly before DOM adoption', () => {
  const f = fixture();
  assert.throws(() => getTemplateSSRLayout({ h: '<p>Old metadata</p>' }), /Invalid compiled SSR layout/);
  for (const serialized of [
    '{"h":"","l":[]}',
    '{"h":"<p></p>","l":[[3,1],[],1]}',
    // Layouts from compilers that emitted a root node count under `s`.
    '{"h":"<p></p>","s":[1,3,1]}',
    '{"h":"<i></i>","s":[2,3,1]}',
  ]) {
    const meta: TemplateBlockMeta = JSON.parse(serialized);
    registerTrustedTemplateBlock(meta);
    assert.throws(() => getTemplateSSRLayout(meta), /Invalid compiled SSR layout/);
  }
  for (const l of [
    [3], [1, 1], [-1], [3, -1], [3, 1, 1], [1.5],
  ] satisfies NonNullable<TemplateBlockMeta['l']>[]) {
    const meta: TemplateBlockMeta = { h: '', l };
    registerTrustedTemplateBlock(meta);
    assert.throws(() => getTemplateSSRLayout(meta), /Invalid compiled SSR layout/);
  }
  for (const ref of [0, -1, 4, 1.5, 0x80000001]) {
    const meta: TemplateBlockMeta = {
      h: '<p></p>', l: [3, 1], tx: [[[1, 0], [0], 0, ref]],
    };
    registerTrustedTemplateBlock(meta);
    assert.throws(() => getTemplateSSRLayout(meta), /Invalid compiled SSR layout/);
  }
  assert.deepEqual(f.parsed, []);
});

test('compact SSR layout accepts nonzero static successors without materializing HTML', () => {
  const f = fixture();
  const meta: TemplateBlockMeta = {
    h: '<div><span></span></div>', l: [3, 3, 1],
    tx: [[[1, 0], [0], 0, 1]],
  };
  registerTrustedTemplateBlock(meta);
  assert.equal(getTemplateSSRLayout(meta), meta.l);
  assert.deepEqual(f.parsed, []);
});

test('the fixed-name policy is created automatically once and rejects unscoped conversions', () => {
  const f = fixture();
  assert.equal(f.creations, 0);
  for (const meta of [{ h: '<p>First</p>' }, { h: '<p>Second</p>' }]) {
    registerTrustedTemplateBlock(meta);
    getTemplateFragment(meta);
  }
  assert.equal(f.creations, 1);
  assert.equal(f.conversions, 2);
  assert.throws(() => f.rules.createHTML('<img>', {}), /Only the compiled-template runtime/);
  assert.throws(() => f.rules.createScript('alert(1)', {}), /Only the compiled-template runtime/);
  assert.equal(Object.hasOwn(f.rules, 'createScriptURL'), false);
});

test('automatic policy creation exposes no global state or trust operations', () => {
  fixture();
  const before = Reflect.ownKeys(window);
  const meta = { h: '<p>Compiler output</p>' };
  registerTrustedTemplateBlock(meta);
  getTemplateFragment(meta);
  assert.deepEqual(Reflect.ownKeys(window), before);
});

test('an independent framework copy cannot recover an existing policy or bypass duplicate-name denial', async () => {
  const f = fixture();
  const first = { h: '<p>First</p>' };
  registerTrustedTemplateBlock(first);
  getTemplateFragment(first);
  const duplicate: typeof import('./trusted-types-policy.js') =
    await import(new URL('./trusted-types-policy.js?independent-copy', import.meta.url).href);
  const meta = { h: '<p>Second</p>' };
  duplicate.registerTrustedTemplateBlock(meta);
  assert.throws(() => duplicate.setTemplateContent(document.createElement('template'), meta), /share one framework module/);
  assert.equal(f.creations, 2);
  assert.equal(f.conversions, 1);
});

test('only registered unchanged template HTML enters the sink and each template is parsed once', () => {
  const f = fixture();
  const meta = { h: '<p>Compiler output</p>' };
  assert.throws(() => getTemplateFragment(meta), /Unregistered or modified/);
  registerTrustedTemplateBlock(meta);
  const first = getTemplateFragment(meta);
  assert.equal(first, getTemplateFragment(meta));
  assert.equal(f.conversions, 1);
  assert.deepEqual(f.parsed.map(String), ['<p>Compiler output</p>']);

  const changed = { h: '<span>Original</span>' };
  registerTrustedTemplateBlock(changed);
  changed.h = '<img src=x onerror=alert(1)>';
  registerTrustedTemplateBlock(changed);
  assert.throws(() => getTemplateFragment(changed), /Unregistered or modified/);
  assert.equal(f.conversions, 1);
});

test('registered empty templates remain valid compiler output', () => {
  const f = fixture();
  const meta = { h: '' };
  registerTrustedTemplateBlock(meta);
  assert.equal(getTemplateFragment(meta), getTemplateFragment(meta));
  assert.deepEqual(f.parsed.map(String), ['']);
  assert.equal(f.conversions, 1);
});

test('foreign fragments retain the private HTML sink and cache compatible parsing contexts', () => {
  const f = fixture();
  const meta = { h: '<a>Compiled content</a>' };
  registerTrustedTemplateBlock(meta);
  const contexts = [
    document.createElement('div'),
    document.createElementNS('http://www.w3.org/2000/svg', 'svg'),
    document.createElementNS('http://www.w3.org/2000/svg', 'foreignObject'),
  ];
  for (const context of contexts) {
    cloneTemplateContent(meta, document, context);
    cloneTemplateContent(meta, document, context);
  }
  assert.equal(f.conversions, 3, 'parse once per compatible context, never on every clone');
  assert.deepEqual(f.parsed.map(String), [meta.h, meta.h, meta.h]);
  contexts[2].setAttribute('id', 'live-parent');
  const staging = createTemplateContainer(document, contexts[2]);
  assert.equal(staging.namespaceURI, contexts[2].namespaceURI);
  assert.equal(staging.localName, 'foreignObject');
  assert.equal(staging.getAttribute('id'), null, 'do not clone unrelated parent attributes');
});

test('MathML annotation encodings select two cache modes rather than retaining arbitrary values', () => {
  const f = fixture();
  const meta = { h: '<a>Compiled content</a>' };
  registerTrustedTemplateBlock(meta);
  const context = document.createElementNS('http://www.w3.org/1998/Math/MathML', 'annotation-xml');
  for (const encoding of ['TEXT/HTML', 'application/xhtml+xml', 'text/html']) {
    context.setAttribute('encoding', encoding);
    cloneTemplateContent(meta, document, context);
    assert.equal(createTemplateContainer(document, context).getAttribute('encoding'), 'text/html');
  }
  assert.equal(f.conversions, 1);
  for (const encoding of ['text/plain', 'application/xml', '', 'x'.repeat(10_000)]) {
    context.setAttribute('encoding', encoding);
    cloneTemplateContent(meta, document, context);
    assert.equal(createTemplateContainer(document, context).getAttribute('encoding'), null);
  }
  assert.equal(f.conversions, 2);
});

test('foreign parsing rejects unregistered or changed compiler HTML and never bypasses policy denial', () => {
  const f = fixture();
  const meta = { h: '<rect></rect>' };
  const context = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  assert.throws(() => cloneTemplateContent(meta, document, context), /Unregistered or modified/);
  registerTrustedTemplateBlock(meta);
  meta.h = '<path></path>';
  assert.throws(() => cloneTemplateContent(meta, document, context), /Unregistered or modified/);
  assert.equal(f.conversions, 0);
  assert.deepEqual(f.parsed, []);
  const denied = fixture({ denied: true });
  const registered = { h: '<rect></rect>' };
  registerTrustedTemplateBlock(registered);
  assert.throws(() => cloneTemplateContent(registered, document, context), /Allow "webui" in CSP/);
  assert.deepEqual(denied.parsed, []);
});

test('each document receives its own private policy', () => {
  const first = fixture();
  const meta = { h: '<p>Compiler output</p>' };
  registerTrustedTemplateBlock(meta);
  setTemplateContent(document.createElement('template'), meta);
  const second = fixture();
  registerTrustedTemplateBlock(meta);
  setTemplateContent(document.createElement('template'), meta);
  assert.equal(first.creations, 1);
  assert.equal(second.creations, 1);
  assert.equal(first.conversions, 1);
  assert.equal(second.conversions, 1);
});

test('CSS import maps retain nonce and contain only serialized CSS data, not executable source', () => {
  const f = fixture();
  const script = document.createElement('script');
  script.type = 'importmap';
  script.nonce = 'document-nonce';
  const css = 'a::after{content:"</script><script>bad()</script>"}';
  setImportMapContent(script, 'component-css', css, window);
  assert.equal(f.creations, 1);
  const value = script.textContent as unknown as Trusted;
  assert.equal(script.nonce, 'document-nonce');
  assert.equal(value.kind, 'script');
  assert.deepEqual(JSON.parse(value.value), {
    imports: { 'component-css': `data:text/css,${encodeURIComponent(css)}` },
  });
  const executable = document.createElement('script');
  assert.throws(() => setImportMapContent(executable, 'component-css', css, window), /type="importmap"/);
  assert.equal(executable.textContent, '');

  const rawMap = document.createElement('script');
  rawMap.type = 'importmap';
  setImportMapJson(rawMap, '{"imports":{"a":"data:text/css,body{}"}}', window);
  assert.equal((rawMap.textContent as unknown as Trusted).kind, 'script');
  assert.throws(() => setImportMapJson(rawMap, '{not-json', window), SyntaxError);
  assert.throws(() => setImportMapJson(executable, '{}', window), /type="importmap"/);
});

test('template HTML and CSS import maps retain the string path without browser support', () => {
  const f = fixture({ absent: true });
  const meta = { h: '<p>Compiler output</p>' };
  registerTrustedTemplateBlock(meta);
  getTemplateFragment(meta);
  assert.deepEqual(f.parsed, [meta.h]);
  const script = document.createElement('script');
  script.type = 'importmap';
  setImportMapContent(script, 'component-css', 'p{color:red}', window);
  assert.equal(script.textContent, '{"imports":{"component-css":"data:text/css,p%7Bcolor%3Ared%7D"}}');
  assert.equal(f.creations, 0);
});

test('trustedTypesPolicy installer supports custom policy names, validates eagerly, and restores default webui policy', () => {
  const created: string[] = [];
  let rules: Rules | undefined;
  const parsed: Trusted[] = [];
  const fakeWindow = {
    trustedTypes: {
      createPolicy(name: string, supplied: Rules) {
        created.push(name);
        if (name === 'denied-policy') throw new TypeError('CSP denied');
        rules = supplied;
        return {
          createHTML: (input: string, cap: object) => new Trusted(supplied.createHTML(input, cap), 'html'),
          createScript: (input: string, cap: object) => new Trusted(supplied.createScript(input, cap), 'script'),
        };
      },
    },
  };
  Object.defineProperty(globalThis, 'window', { value: fakeWindow, configurable: true });
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: {
      createElement: () => ({
        set innerHTML(v: Trusted) { parsed.push(v); },
      }),
    },
  });

  try {
    // Creating an installer does not mutate active policy until invoked.
    const installCustom = trustedTypesPolicy('host-custom-policy');
    installCustom();
    const meta = { h: '<p>Custom policy</p>' };
    registerTrustedTemplateBlock(meta);
    setTemplateContent(document.createElement('template'), meta);
    assert.deepEqual(created, ['host-custom-policy']);
    assert.equal(parsed.length, 1);
    assert.equal(parsed[0].value, '<p>Custom policy</p>');
    assert.throws(() => rules!.createHTML('<img>', {}), /Only the compiled-template runtime/);

    trustedTypesPolicy('denied-policy')();
    assert.throws(
      () => setTemplateContent(document.createElement('template'), meta),
      /Allow "denied-policy" in CSP/,
    );

    // Production builds (__WEBUI_DEV__ === false) also report the configured policy name, not "webui".
    (globalThis as { __WEBUI_DEV__?: boolean }).__WEBUI_DEV__ = false;
    try {
      assert.throws(
        () => setTemplateContent(document.createElement('template'), meta),
        /Policy "denied-policy" CSP\/module error/,
      );
    } finally {
      delete (globalThis as { __WEBUI_DEV__?: boolean }).__WEBUI_DEV__;
    }

    // Invalid inputs throw eagerly when creating the installer.
    assert.throws(() => trustedTypesPolicy(''), /non-empty name/);
    assert.throws(() => trustedTypesPolicy({} as unknown as { createHTML: (s: string) => unknown }), /createHTML/);

    // Resetting to undefined restores default 'webui' policy creation.
    trustedTypesPolicy(undefined)();
    setTemplateContent(document.createElement('template'), meta);
    assert.equal(created.at(-1), 'webui');
  } finally {
    trustedTypesPolicy(undefined)();
  }
});

test('trustedTypesPolicy reuses cached named policies on the same window without duplicate createPolicy calls', () => {
  const created = new Set<string>();
  const creationOrder: string[] = [];
  const parsed: Trusted[] = [];
  const fakeWindow = {
    trustedTypes: {
      createPolicy(name: string, supplied: Rules) {
        if (created.has(name)) {
          throw new TypeError(`Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy with name "${name}" already exists.`);
        }
        created.add(name);
        creationOrder.push(name);
        return {
          createHTML: (input: string, cap: object) => new Trusted(supplied.createHTML(input, cap), 'html'),
          createScript: (input: string, cap: object) => new Trusted(supplied.createScript(input, cap), 'script'),
        };
      },
    },
  };
  Object.defineProperty(globalThis, 'window', { value: fakeWindow, configurable: true });
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: {
      createElement: () => ({
        set innerHTML(v: Trusted) { parsed.push(v); },
      }),
    },
  });

  try {
    const meta = { h: '<p>Strict no-duplicates</p>' };
    registerTrustedTemplateBlock(meta);

    // 1. Default 'webui' policy is created once for fakeWindow.
    setTemplateContent(document.createElement('template'), meta);
    assert.deepEqual(creationOrder, ['webui']);

    // 2. Switching to a custom policy name creates it once.
    const customStrict = trustedTypesPolicy('custom-strict');
    customStrict();
    setTemplateContent(document.createElement('template'), meta);
    assert.deepEqual(creationOrder, ['webui', 'custom-strict']);

    // 3. Switching to a pre-created host policy and back to default reuses cached 'webui'.
    let hostHits = 0;
    trustedTypesPolicy({ createHTML: (s: string) => { hostHits++; return new Trusted(s, 'html'); } })();
    setTemplateContent(document.createElement('template'), meta);
    assert.equal(hostHits, 1);

    trustedTypesPolicy(undefined)();
    setTemplateContent(document.createElement('template'), meta);
    assert.deepEqual(creationOrder, ['webui', 'custom-strict']);

    // 4. Switching back to 'custom-strict' reuses its cached policy without calling createPolicy again.
    customStrict();
    setTemplateContent(document.createElement('template'), meta);
    assert.deepEqual(creationOrder, ['webui', 'custom-strict']);
    assert.equal(parsed.length, 5);
  } finally {
    trustedTypesPolicy(undefined)();
  }
});

test('trustedTypesPolicy supports a pre-created host policy object without leaking internal tokens', () => {
  const f = fixture();
  const htmlCalls: unknown[][] = [];
  const scriptCalls: unknown[][] = [];
  const hostPolicy = {
    createHTML(...args: unknown[]) {
      htmlCalls.push(args);
      return new Trusted(String(args[0]), 'html');
    },
    createScript(...args: unknown[]) {
      scriptCalls.push(args);
      return new Trusted(String(args[0]), 'script');
    },
  };

  try {
    trustedTypesPolicy(hostPolicy)();
    const meta = { h: '<div>Injected</div>' };
    registerTrustedTemplateBlock(meta);
    setTemplateContent(document.createElement('template'), meta);
    assert.equal(f.creations, 0, 'pre-created policy never invokes trustedTypes.createPolicy');
    assert.deepEqual(htmlCalls, [['<div>Injected</div>']]);
    assert.deepEqual(f.parsed.map(String), ['<div>Injected</div>']);

    // Unregistered / modified HTML is still rejected before calling hostPolicy.
    const modified = { h: '<span>Safe</span>' };
    registerTrustedTemplateBlock(modified);
    modified.h = '<span>Tampered</span>';
    assert.throws(() => setTemplateContent(document.createElement('template'), modified), /Unregistered or modified/);
    assert.equal(htmlCalls.length, 1);

    const script = document.createElement('script');
    script.type = 'importmap';
    setImportMapJson(script, '{"imports":{"x":"data:text/css,a{}"}}', window);
    assert.deepEqual(scriptCalls, [['{"imports":{"x":"data:text/css,a{}"}}']]);

    // A host policy without createScript fails explicitly on importmap sinks.
    trustedTypesPolicy({ createHTML: (s: string) => new Trusted(s, 'html') })();
    assert.throws(
      () => setImportMapJson(script, '{"imports":{"y":"data:text/css,b{}"}}', window),
      /must implement createScript/,
    );
  } finally {
    trustedTypesPolicy(undefined)();
  }
});

test('startRuntime and startStreaming invoke options.trustedTypes before startup', async () => {
  const calls: string[] = [];
  const win = Object.assign(new EventTarget(), { __webui: {} });
  const doc = {
    readyState: 'complete',
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: () => [],
    addEventListener: () => {},
    dispatchEvent: () => true,
  };
  Object.defineProperty(globalThis, 'window', { value: win, configurable: true });
  Object.defineProperty(globalThis, 'document', { value: doc, configurable: true });
  if (typeof (globalThis as { HTMLElement?: unknown }).HTMLElement === 'undefined') {
    (globalThis as { HTMLElement?: unknown }).HTMLElement = class {};
  }
  if (typeof (globalThis as { customElements?: unknown }).customElements === 'undefined') {
    const defined = new Map<string, unknown>();
    (globalThis as { customElements?: unknown }).customElements = {
      get: (name: string) => defined.get(name),
      define: (name: string, ctor: unknown) => { defined.set(name, ctor); },
    };
  }
  const { startStreaming } = await import('./streaming-runtime.js');

  startRuntime({
    trustedTypes: () => { calls.push('runtime-tt'); },
    styles: () => { calls.push('runtime-styles'); },
  });
  assert.deepEqual(calls, ['runtime-tt', 'runtime-styles']);

  calls.length = 0;
  startStreaming({
    trustedTypes: () => { calls.push('streaming-tt'); },
    spans: () => { calls.push('streaming-spans'); },
  });
  assert.deepEqual(calls, ['streaming-tt', 'streaming-spans']);
});

test('resolveCspNonce checks window.__webui.nonce first and falls back to meta[name="webui-nonce"]', () => {
  const withGlobal = {
    defaultView: { __webui: { nonce: 'global-nonce' } },
    querySelector: () => ({ content: 'meta-nonce' }),
  } as unknown as Document;
  assert.equal(resolveCspNonce(withGlobal), 'global-nonce');

  const withMetaContent = {
    defaultView: { __webui: {} },
    querySelector: (sel: string) => sel === 'meta[name="webui-nonce"]' ? { content: 'meta-content-nonce' } : null,
  } as unknown as Document;
  assert.equal(resolveCspNonce(withMetaContent), 'meta-content-nonce');

  const withMetaAttr = {
    defaultView: null,
    querySelector: (sel: string) => sel === 'meta[name="webui-nonce"]'
      ? { content: '', getAttribute: (name: string) => name === 'content' ? 'meta-attr-nonce' : null }
      : null,
  } as unknown as Document;
  assert.equal(resolveCspNonce(withMetaAttr), 'meta-attr-nonce');

  const empty = {
    defaultView: null,
    querySelector: () => null,
  } as unknown as Document;
  assert.equal(resolveCspNonce(empty), '');
  assert.equal(resolveCspNonce(null), '');
});
