// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test, type TestContext } from 'node:test';

import {
  adoptPromotedComponentLinks,
  cancelTemplateLinkStyleMount,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  installAotTemplateLinkStyles,
  installComponentLinkStyles,
  installTemplateLinkStyles,
  prepareComponentStyleLinks,
  prepareComponentStyleRoots,
  prepareRegisteredLinkStyles,
  prepareTemplateLinkStyles,
  preloadComponentAssetStyles,
  reconcileTemplateLinkStyles,
  rewriteCssUrls,
  setLinkGuardHook,
  templateMayContainAuthorStyles,
  templateMayContainLinkStyles,
} from './link-styles.js';
import { registerPreparedComponentStyles } from './style-catalog.js';
import { speculativeTemplates } from '../speculation.js';
import type { TemplateMeta } from '../template-types.js';

type GlobalName = 'CSSStyleSheet' | 'ShadowRoot' | 'document' | 'window';

function setGlobal(name: GlobalName, value: unknown): PropertyDescriptor | undefined {
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, {
    value,
    configurable: true,
    writable: true,
  });
  return previous;
}

function restoreGlobal(name: GlobalName, previous: PropertyDescriptor | undefined): void {
  if (previous) {
    Object.defineProperty(globalThis, name, previous);
  } else {
    Reflect.deleteProperty(globalThis, name);
  }
}

describe('Link stylesheet scanning', () => {
  test('skips Link-mode mount work for templates without link elements', () => {
    assert.equal(
      templateMayContainLinkStyles({ h: '<p class="card">Ready</p>' }),
      false,
    );
    assert.equal(
      templateMayContainLinkStyles({ h: '<link-card></link-card>' }),
      false,
    );
  });

  test('finds author styles in any template block', () => {
    assert.equal(
      templateMayContainAuthorStyles({ v: 8, h: '<p class="card">Ready</p>' }),
      false,
    );
    assert.equal(
      templateMayContainAuthorStyles({ v: 8, h: '<style-card></style-card><link-card></link-card>' }),
      false,
    );
    assert.equal(
      templateMayContainAuthorStyles({ v: 8, h: '<STYLE>.a{}</STYLE><p></p>' }),
      true,
    );
    assert.equal(
      templateMayContainAuthorStyles({
        v: 8,
        h: '<p></p>',
        b: [{ h: '<span></span>' }, { h: '<link rel="stylesheet" href="x.css">' }],
      }),
      true,
    );
  });

  test('returns rules without URL candidates unchanged', () => {
    const href = 'https://cdn.example.test/components/card.css';
    const css = '.a{color:rgb(1,2,3);margin:calc(1px + 2px);width:var(--w)}';
    assert.equal(rewriteCssUrls(css, href), css);
    assert.equal(rewriteCssUrls('.a{content:"\\2014"}', href), '.a{content:"\\2014"}');
    assert.equal(
      rewriteCssUrls('/* url(old.svg) */.a{color:red}', href),
      '/* url(old.svg) */.a{color:red}',
    );
  });

  test('still scans mixed-case URL functions and escapes', () => {
    const href = 'https://cdn.example.test/components/card.css';
    assert.equal(
      rewriteCssUrls('.a{width:calc(1px);--icon:URL(icons/a.svg)}', href),
      '.a{width:calc(1px);--icon:URL("https://cdn.example.test/components/icons/a.svg")}',
    );
    assert.equal(
      rewriteCssUrls('.a{background:-WEBKIT-IMAGE-SET("a.png" 1x)}', href),
      undefined,
    );
    assert.equal(rewriteCssUrls('.a\\:hover{color:red}', href), undefined);
  });

  test('resolves quoted and unquoted URLs against the stylesheet', () => {
    assert.equal(
      rewriteCssUrls(
        '.a{background:url(../icons/a.svg)}.b{mask:url("./b.svg#mask")}',
        'https://cdn.example.test/components/card/card.css',
      ),
      '.a{background:url("https://cdn.example.test/components/icons/a.svg")}' +
      '.b{mask:url("https://cdn.example.test/components/card/b.svg#mask")}',
    );
    assert.equal(
      rewriteCssUrls(
        ".a{background:url('icon.svg')}",
        "https://cdn.example.test/components/card's/card.css",
      ),
      ".a{background:url('https://cdn.example.test/components/card\\'s/icon.svg')}",
    );
  });

  test('preserves fragment URLs and ignores URL text in strings or comments', () => {
    const css = '.a{filter:url(#blur);content:"url(fake.svg)"}/* url(old.svg) */';
    assert.equal(
      rewriteCssUrls(css, 'https://cdn.example.test/components/card.css'),
      css,
    );
  });

  test('falls back for CSS URL forms that cannot be safely rewritten', () => {
    assert.equal(
      rewriteCssUrls(
        '.a{background:image-set("small.png" 1x,"large.png" 2x)}',
        'https://cdn.example.test/components/card.css',
      ),
      undefined,
    );
    assert.equal(
      rewriteCssUrls(
        '.a{background:url(var(--image))}',
        'https://cdn.example.test/components/card.css',
      ),
      undefined,
    );
    assert.equal(
      rewriteCssUrls(
        '.a{background:u\\72l(escaped.png)}',
        'https://cdn.example.test/components/card.css',
      ),
      undefined,
    );
  });

  test('allows a speculative href to preload again after TTL cleanup', async (context) => {
    class MockCssStyleSheet {
      replaceSync(): void {}
    }
    class MockShadowRoot {}
    Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
      value: [],
      configurable: true,
      writable: true,
    });

    const appended: Array<{ onload: (() => void) | null }> = [];
    const previousCssStyleSheet = setGlobal('CSSStyleSheet', MockCssStyleSheet);
    const previousShadowRoot = setGlobal('ShadowRoot', MockShadowRoot);
    context.mock.timers.enable({ apis: ['setTimeout'] });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      querySelector: () => null,
      createElement() {
        return {
          as: '',
          crossOrigin: '',
          href: '',
          integrity: '',
          onerror: null,
          onload: null,
          referrerPolicy: '',
          rel: '',
          remove() {},
        };
      },
      head: {
        appendChild(link: { onload: (() => void) | null }) {
          appended.push(link);
          link.onload?.();
          return link;
        },
      },
    });

    try {
      const href = '/retry.css';
      preloadComponentAssetStyles([href]);
      await Promise.resolve();
      context.mock.timers.tick(3_000);

      preloadComponentAssetStyles([href]);
      assert.equal(appended.length, 2);
      await Promise.resolve();
      context.mock.timers.tick(3_000);
    } finally {
      restoreGlobal('CSSStyleSheet', previousCssStyleSheet);
      restoreGlobal('ShadowRoot', previousShadowRoot);
      restoreGlobal('document', previousDocument);
    }
  });

  test('does not duplicate an SSR stylesheet preload', () => {
    class MockCssStyleSheet {
      replaceSync(): void {}
    }
    class MockShadowRoot {}
    Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
      value: [],
      configurable: true,
      writable: true,
    });

    const previousCssStyleSheet = setGlobal('CSSStyleSheet', MockCssStyleSheet);
    const previousShadowRoot = setGlobal('ShadowRoot', MockShadowRoot);
    const previousDocument = setGlobal('document', {
      baseURI: 'https://example.test/app/',
      querySelector: () => null,
      createElement() {
        return {
          as: '',
          crossOrigin: '',
          href: '',
          integrity: '',
          onerror: null,
          onload: null,
          referrerPolicy: '',
          rel: '',
          remove() {},
        };
      },
      head: {
        querySelectorAll() {
          return [{ href: 'https://example.test/dashboard.css' }];
        },
        appendChild() {
          assert.fail('an existing SSR preload should be reused');
        },
      },
    });

    try {
      assert.equal(
        preloadComponentAssetStyles(['/dashboard.css']),
        undefined,
      );
    } finally {
      restoreGlobal('CSSStyleSheet', previousCssStyleSheet);
      restoreGlobal('ShadowRoot', previousShadowRoot);
      restoreGlobal('document', previousDocument);
    }
  });

  test('catalog stylesheets preload from the runtime asset base', async (context) => {
    class MockCssStyleSheet {
      replaceSync(): void {}
    }
    class MockShadowRoot {}
    Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
      value: [],
      configurable: true,
      writable: true,
    });

    const appended: Array<{ href: string; onload: (() => void) | null }> = [];
    const previousCssStyleSheet = setGlobal('CSSStyleSheet', MockCssStyleSheet);
    const previousShadowRoot = setGlobal('ShadowRoot', MockShadowRoot);
    context.mock.timers.enable({ apis: ['setTimeout'] });
    const previousDocument = setGlobal('document', {
      baseURI: 'https://site.example/news/',
      defaultView: { __webui: { assetBase: 'https://cdn.example/assets/' } },
      createElement() {
        return { as: '', href: '', onerror: null, onload: null, rel: '', remove() {} };
      },
      head: {
        appendChild(link: { href: string; onload: (() => void) | null }) {
          appended.push(link);
          link.onload?.();
          return link;
        },
      },
    });

    try {
      const ready = prepareComponentStyleLinks({
        version: 1,
        strategy: 'link',
        resources: {
          card: { kind: 'link', href: 'app-card.css' },
          shell: { kind: 'link', href: 'https://fonts.example/shell.css' },
        },
        closures: { card: ['card', 'shell'] },
      });
      assert.deepEqual(appended.map(link => link.href), [
        'https://cdn.example/assets/app-card.css',
        'https://fonts.example/shell.css',
      ]);
      await ready;
      context.mock.timers.tick(3_000);
    } finally {
      restoreGlobal('CSSStyleSheet', previousCssStyleSheet);
      restoreGlobal('ShadowRoot', previousShadowRoot);
      restoreGlobal('document', previousDocument);
    }
  });
});

interface FakePreload {
  href: string;
  fetchPriority?: string;
  onload: (() => void) | null;
}

/**
 * A document that records stylesheet preloads without loading them. Its
 * `<template>` parses only the first `href` of the HTML it is given into one
 * stylesheet `<link>`.
 */
function preloadDocument(appended: FakePreload[]): { readyState: DocumentReadyState } {
  const page = {
    readyState: 'complete' as DocumentReadyState,
    baseURI: 'https://example.test/app/',
    querySelector: () => null,
    createElement(tag: string) {
      if (tag !== 'template') return { as: '', href: '', onerror: null, onload: null, rel: '', remove() {} };
      let href = '';
      const link = {
        localName: 'link',
        relList: { contains: (token: string) => token === 'stylesheet' },
        getAttribute: (name: string) => (name === 'href' ? href : null),
        attributes: [{ name: 'rel' }, { name: 'href' }],
        disabled: false,
        integrity: '',
        media: '',
        referrerPolicy: '',
        title: '',
        type: '',
      };
      return {
        set innerHTML(html: string) { href = /href="([^"]+)"/.exec(html)?.[1] ?? ''; },
        content: { querySelectorAll: () => [link], querySelector: () => null },
      };
    },
    head: {
      appendChild(link: FakePreload) {
        appended.push(link);
        return link;
      },
    },
  };
  return page;
}

describe('Speculative stylesheet preload priority', () => {
  class MockCssStyleSheet {
    replaceSync(): void {}
  }
  class MockShadowRoot {}
  Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
    value: [],
    configurable: true,
    writable: true,
  });

  async function withPreloadDocument(
    context: TestContext,
    run: (appended: FakePreload[], page: { readyState: DocumentReadyState }) => Promise<void> | void,
  ): Promise<void> {
    const appended: FakePreload[] = [];
    const page = preloadDocument(appended);
    // The template parser reads the window's Trusted Types support.
    const previous = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', MockCssStyleSheet)],
      ['ShadowRoot', setGlobal('ShadowRoot', MockShadowRoot)],
      ['document', setGlobal('document', page)],
      ['window', setGlobal('window', new EventTarget())],
    ] as const;
    context.mock.timers.enable({ apis: ['setTimeout'] });
    try {
      await run(appended, page);
    } finally {
      for (const link of appended) link.onload?.();
      context.mock.timers.tick(3_000);
      for (const [name, descriptor] of previous) restoreGlobal(name, descriptor);
    }
  }

  test('low priority marks new preloads, and later requests share them', async (context) => {
    await withPreloadDocument(context, async (appended) => {
      const speculative = preloadComponentAssetStyles(['region.css'], 'low');
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]), [
        ['https://example.test/app/region.css', 'low'],
      ]);
      const registration = preloadComponentAssetStyles(['region.css']);
      assert.equal(appended.length, 1, 'the pack registration joins the speculative request');
      preloadComponentAssetStyles(['active.css'], 'high');
      assert.equal(appended[1].fetchPriority, undefined, 'activation keeps the default priority');
      appended[0].onload?.();
      await Promise.all([speculative, registration]);
    });
  });

  test('style roots preload their catalog closure at the given priority', async (context) => {
    await withPreloadDocument(context, (appended) => {
      registerPreparedComponentStyles({
        version: 1,
        strategy: 'link',
        resources: { 'region-card': { kind: 'link', href: 'region-card.css' } },
        closures: { 'region-card': ['region-card'] },
      });
      void prepareComponentStyleRoots(['region-card'], 'low');
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]), [
        ['https://example.test/app/region-card.css', 'low'],
      ]);
    });
  });

  test('before the window loads, speculative preloads wait for it and nothing waits for them', async (context) => {
    await withPreloadDocument(context, (appended, page) => {
      page.readyState = 'interactive';
      registerPreparedComponentStyles({
        version: 1,
        strategy: 'link',
        resources: { 'held-card': { kind: 'link', href: 'held-card.css' } },
        closures: { 'held-card': ['held-card'] },
      });
      assert.equal(preloadComponentAssetStyles(['region.css'], 'low'), undefined);
      assert.equal(prepareComponentStyleRoots(['held-card'], 'low'), undefined);
      assert.equal(appended.length, 0, 'nothing speculative starts while the window loads');
      void preloadComponentAssetStyles(['active.css'], 'high');
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]), [
        ['https://example.test/app/active.css', undefined],
      ], 'an activation starts at once');

      page.readyState = 'complete';
      window.dispatchEvent(new Event('load'));
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]).slice(1), [
        ['https://example.test/app/region.css', 'low'],
        ['https://example.test/app/held-card.css', 'low'],
      ]);
    });
  });

  /** A template whose only stylesheet is `href`. */
  function linked(href: string): TemplateMeta {
    return { v: 8, h: `<link rel="stylesheet" href="${href}"><p></p>` };
  }

  test('after the window loads, templates a speculative lazy load registers preload their stylesheets at low priority', async (context) => {
    await withPreloadDocument(context, (appended) => {
      const speculative = linked('owned.css');
      const declared = linked('declared.css');
      const active = linked('active.css');
      speculativeTemplates.add(speculative);
      speculativeTemplates.add(declared);
      // Registration prepares the record; a definition that was waiting for
      // its template prepares that template directly.
      void prepareRegisteredLinkStyles({ 'owned-card': speculative });
      void prepareTemplateLinkStyles(declared);
      void prepareTemplateLinkStyles(active);
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]), [
        ['https://example.test/app/owned.css', 'low'],
        ['https://example.test/app/declared.css', 'low'],
        ['https://example.test/app/active.css', undefined],
      ]);
    });
  });

  test('before the window loads, nothing waits for a speculative template stylesheet and none starts', async (context) => {
    await withPreloadDocument(context, (appended, page) => {
      page.readyState = 'interactive';
      const speculative = linked('owned.css');
      const declared = linked('declared.css');
      const mounted = linked('mounted.css');
      const plain: TemplateMeta = { v: 8, h: '<p></p>' };
      for (const meta of [speculative, declared, mounted, plain]) speculativeTemplates.add(meta);
      assert.equal(prepareRegisteredLinkStyles({ 'owned-card': speculative, 'plain-card': plain }), undefined);
      assert.equal(prepareTemplateLinkStyles(declared), undefined);
      void prepareTemplateLinkStyles(mounted);
      assert.equal(appended.length, 0, 'speculative stylesheets wait for the window load event');

      // A region that activates first prepares the stylesheets it mounts at once.
      assert.equal(templateMayContainLinkStyles(mounted), true);
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]), [
        ['https://example.test/app/mounted.css', undefined],
      ]);

      page.readyState = 'complete';
      window.dispatchEvent(new Event('load'));
      assert.deepEqual(appended.map(link => [link.href, link.fetchPriority]).slice(1), [
        ['https://example.test/app/owned.css', 'low'],
        ['https://example.test/app/declared.css', 'low'],
      ], 'the rest start once the window has loaded, and a mounted template does not start twice');
    });
  });
});

describe('Link visibility guard completion contract', () => {
  class MockCssStyleSheet {
    replaceSync(): void {}
  }
  class MockShadowRoot {}
  Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
    value: [],
    configurable: true,
    writable: true,
  });

  function createMockLink(href: string, loaded: boolean) {
    const listeners = new Map<string, Set<EventListener>>();
    const link = {
      localName: 'link',
      rel: 'stylesheet',
      relList: { contains: (token: string) => token === 'stylesheet' },
      href,
      type: '',
      disabled: false,
      crossOrigin: null,
      integrity: '',
      referrerPolicy: '',
      sheet: loaded ? { cssRules: [] } : null,
      hasAttribute: (name: string) => name === 'href',
      addEventListener(type: string, listener: EventListener) {
        let set = listeners.get(type);
        if (!set) listeners.set(type, set = new Set());
        set.add(listener);
      },
      removeEventListener(type: string, listener: EventListener) {
        listeners.get(type)?.delete(listener);
      },
      dispatch(type: 'load' | 'error') {
        if (type === 'load') this.sheet = { cssRules: [] };
        for (const listener of [...(listeners.get(type) ?? [])]) {
          listener({ type } as Event);
        }
      },
      listenerCount() {
        let total = 0;
        for (const set of listeners.values()) total += set.size;
        return total;
      },
    };
    return link;
  }

  test('installComponentLinkStyles uses zero Promises, notifies hooks synchronously after guard release, and cancels cleanly', (context) => {
    const guards: Array<{ removed: boolean }> = [];
    const events: string[] = [];
    const owner = { baseURI: 'https://example.test/' } as unknown as Document;
    const host = { localName: 'test-card' } as unknown as HTMLElement;
    const root = {
      ownerDocument: owner,
      adoptedStyleSheets: [],
      prepend(style: { removed: boolean }) { guards.push(style); },
    } as unknown as ShadowRoot;

    const logged: string[] = [];
    context.mock.method(console, 'error', (message: string) => { logged.push(message); });

    const previous = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', MockCssStyleSheet)],
      ['ShadowRoot', setGlobal('ShadowRoot', MockShadowRoot)],
      ['window', setGlobal('window', {})],
      ['document', setGlobal('document', {
        baseURI: 'https://example.test/',
        head: {},
        createElement() {
          return {
            nonce: '',
            textContent: '',
            removed: false,
            sheet: { cssRules: [{}] },
            remove() { this.removed = true; },
          };
        },
      })],
    ] as const;

    setLinkGuardHook((target, state, error) => {
      assert.equal(target, host);
      if (!state) events.push('start');
      else events.push(error ? `error:${state > 1}:${error.message}` : `end:${state > 1}`);
    });

    try {
      // Fast path: already-loaded link allocates nothing and notifies no hooks.
      const loaded = createMockLink('https://example.test/loaded.css', true);
      installComponentLinkStyles(host, root, [loaded as unknown as HTMLLinkElement]);
      assert.equal(guards.length, 0);
      assert.deepEqual(events, []);

      // Pending load: installs guard and invokes end synchronously after guard.release().
      const pending = createMockLink('https://example.test/pending.css', false);
      installComponentLinkStyles(host, root, [pending as unknown as HTMLLinkElement]);
      assert.equal(guards.length, 1);
      assert.equal(guards[0].removed, false);
      assert.deepEqual(events, ['start']);
      pending.dispatch('load');
      assert.equal(guards[0].removed, true, 'guard must be released synchronously before end hook');
      assert.deepEqual(events, ['start', 'end:true']);
      assert.equal(pending.listenerCount(), 0);

      // Pending error: releases guard synchronously and delivers actionable error.
      const broken = createMockLink('https://example.test/broken.css', false);
      installComponentLinkStyles(host, root, [broken as unknown as HTMLLinkElement]);
      assert.equal(guards.length, 2);
      assert.equal(guards[1].removed, false);
      broken.dispatch('error');
      assert.equal(guards[1].removed, true, 'guard must be released synchronously on link error');
      assert.equal(broken.listenerCount(), 0);
      assert.equal(logged.length, 1);
      assert.match(logged[0], /broken\.css.*<test-card>/);
      assert.equal(events.length, 4);
      assert.match(events[3], /^error:true:.*broken\.css.*<test-card>/);

      // Cancellation on destroy removes listeners, releases guard, and prevents stale callbacks on reconnect.
      events.length = 0;
      const stale = createMockLink('https://example.test/stale.css', false);
      installComponentLinkStyles(host, root, [stale as unknown as HTMLLinkElement]);
      assert.equal(guards.length, 3);
      assert.equal(stale.listenerCount(), 2);
      assert.equal(cancelTemplateLinkStyleMount(null, host), false);
      assert.equal(guards[2].removed, true);
      assert.equal(stale.listenerCount(), 0);

      const replacement = createMockLink('https://example.test/replacement.css', false);
      installComponentLinkStyles(host, root, [replacement as unknown as HTMLLinkElement]);
      stale.dispatch('error');
      assert.equal(guards[3].removed, false, 'stale cancelled link must not touch replacement guard');
      assert.deepEqual(events, ['start', 'start']);
      assert.equal(logged.length, 1, 'cancelled link must not log errors');
      replacement.dispatch('load');
      assert.equal(guards[3].removed, true);
      assert.deepEqual(events, ['start', 'start', 'end:true']);

      // Concurrent guards on the same host only report completed=true after the last finishes.
      events.length = 0;
      const first = createMockLink('https://example.test/first.css', false);
      const second = createMockLink('https://example.test/second.css', false);
      installComponentLinkStyles(host, root, [first as unknown as HTMLLinkElement]);
      installComponentLinkStyles(host, root, [second as unknown as HTMLLinkElement]);
      assert.deepEqual(events, ['start']);
      first.dispatch('load');
      assert.deepEqual(events, ['start', 'end:false']);
      second.dispatch('load');
      assert.deepEqual(events, ['start', 'end:false', 'end:true']);
    } finally {
      setLinkGuardHook();
      for (const [name, descriptor] of previous) restoreGlobal(name, descriptor);
    }
  });

  test('installTemplateLinkStyles reports guarded/settled lifecycle when effective shadow guard is active', () => {
    const guards: Array<{ removed: boolean }> = [];
    const link = createMockLink('https://example.test/tpl.css', false);
    const meta: TemplateMeta = { v: 8, h: '<p>No preload needed</p>' };
    const host = { localName: 'test-tpl' } as unknown as HTMLElement;
    const root = {
      adoptedStyleSheets: [],
      prepend(style: { removed: boolean }) { guards.push(style); },
      querySelectorAll: () => [],
      replaceChildren() {},
    } as unknown as ShadowRoot;
    const staging = {
      firstChild: null,
      querySelector: () => null,
      querySelectorAll: () => [link],
    } as unknown as ParentNode;

    const previous = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', MockCssStyleSheet)],
      ['ShadowRoot', setGlobal('ShadowRoot', MockShadowRoot)],
      ['window', setGlobal('window', {})],
      ['document', setGlobal('document', {
        baseURI: 'https://example.test/',
        head: {},
        createElement() {
          return {
            nonce: '',
            textContent: '',
            removed: false,
            sheet: { cssRules: [{}] },
            remove() { this.removed = true; },
          };
        },
      })],
    ] as const;

    try {
      const events: string[] = [];
      const deferred = installTemplateLinkStyles(host, meta, root, staging, [], [
        () => { events.push('guarded'); },
        () => {
          assert.equal(guards[0].removed, true, 'guard must be released before settled callback');
          events.push('settled');
        },
        (append) => { events.push('run:start'); append(); events.push('run:end'); },
        () => { events.push('failed'); },
      ]);
      assert.equal(deferred, false, 'effective shadow guard does not defer DOM append');
      assert.deepEqual(events, ['guarded']);
      assert.equal(guards.length, 1);
      assert.equal(guards[0].removed, false);

      link.dispatch('load');
      assert.deepEqual(events, ['guarded', 'run:start', 'settled', 'run:end']);
      assert.equal(link.listenerCount(), 0);
    } finally {
      for (const [name, descriptor] of previous) restoreGlobal(name, descriptor);
    }
  });

  test('preloadComponentAssetStyles samples start time before head insertion so slow appendChild preserves sheet sharing', async (context) => {
    const href = 'https://example.test/slow-preload-insert.css';
    let now = 100;
    const timingEntries: Array<{
      initiatorType: string;
      startTime: number;
      redirectStart: number;
      redirectEnd: number;
      workerStart: number;
      responseStatus: number;
    }> = [];
    context.mock.method(performance, 'now', () => now);
    context.mock.method(performance, 'getEntriesByName', (name: string, type?: string) => (
      name === href && type === 'resource' ? timingEntries : []
    ) as unknown as PerformanceEntryList);

    const appended: Array<{ onload?: (() => void) | null; remove: () => void }> = [];
    const owner = { baseURI: 'https://example.test/' } as unknown as Document;
    const host = { localName: 'slow-preload-card' } as unknown as HTMLElement;
    const root1 = { ownerDocument: owner, adoptedStyleSheets: [] as CSSStyleSheet[] } as unknown as ShadowRoot;
    const root2 = { ownerDocument: owner, adoptedStyleSheets: [] as CSSStyleSheet[] } as unknown as ShadowRoot;

    const previous = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', MockCssStyleSheet)],
      ['ShadowRoot', setGlobal('ShadowRoot', MockShadowRoot)],
      ['window', setGlobal('window', {})],
      ['document', setGlobal('document', {
        baseURI: 'https://example.test/',
        readyState: 'complete',
        head: {
          querySelectorAll: () => [],
          appendChild(link: { onload?: (() => void) | null; remove: () => void }) {
            // Browser starts the preload fetch at t=101, then appendChild stalls >1ms before returning at t=108.
            timingEntries.push({
              initiatorType: 'link',
              startTime: 101,
              redirectStart: 0,
              redirectEnd: 0,
              workerStart: 0,
              responseStatus: 200,
            });
            now = 108;
            appended.push(link);
            return link;
          },
        },
        createElement() {
          return {
            rel: '',
            as: '',
            href: '',
            nonce: '',
            onload: null as (() => void) | null,
            onerror: null as (() => void) | null,
            remove() {},
          };
        },
      })],
    ] as const;

    try {
      const preloadReady = preloadComponentAssetStyles(['/slow-preload-insert.css']);
      assert.equal(appended.length, 1);
      appended[0].onload?.();
      await preloadReady;

      // Mount happens later (t=120) using the memory-cached response (no second ResourceTiming entry).
      now = 120;
      const mountedLink = createMockLink(href, true);
      (mountedLink as unknown as { sheet: { cssRules: Array<{ type: number; cssText: string }> } }).sheet = {
        cssRules: [{ type: 1, cssText: ':host { color: blue; }' }],
      };
      installComponentLinkStyles(host, root1, [mountedLink as unknown as HTMLLinkElement]);

      // Second ShadowRoot must be able to adopt the promoted shared sheet.
      assert.equal(adoptPromotedComponentLinks(root2, [href]), true);
      assert.equal(root2.adoptedStyleSheets.length, 1);
    } finally {
      for (const [name, descriptor] of previous) restoreGlobal(name, descriptor);
    }
  });

  test('installTemplateLinkStyles shares earliest document preload timing across distinct templates', async (context) => {
    const href = 'https://example.test/shared-child.css';
    let now = 200;
    const timingEntries = [{
      initiatorType: 'link',
      startTime: 202,
      redirectStart: 0,
      redirectEnd: 0,
      workerStart: 0,
      responseStatus: 200,
    }];
    context.mock.method(performance, 'now', () => now);
    context.mock.method(performance, 'getEntriesByName', (name: string, type?: string) =>
      name === href && type === 'resource' ? timingEntries : [],
    );

    const appended: Array<{ onload: (() => void) | null; href: string; remove(): void }> = [];
    const doc = {
      baseURI: 'https://example.test/',
      querySelector: () => null,
      createElement(tag: string) {
        if (tag === 'template') {
          let linkHref = '';
          const link = {
            localName: 'link',
            relList: { contains: (token: string) => token === 'stylesheet' },
            getAttribute: (name: string) => (name === 'href' ? linkHref : null),
            attributes: [{ name: 'rel' }, { name: 'href' }],
            disabled: false,
            integrity: '',
            media: '',
            referrerPolicy: '',
            title: '',
            type: '',
          };
          return {
            set innerHTML(html: string) { linkHref = /href="([^"]+)"/.exec(html)?.[1] ?? ''; },
            content: { querySelectorAll: () => [link], querySelector: () => null },
          };
        }
        if (tag === 'style') {
          return {
            textContent: '',
            sheet: { cssRules: [{}] },
            remove() {},
          };
        }
        return {
          as: '',
          crossOrigin: '',
          href: '',
          integrity: '',
          onerror: null,
          onload: null,
          referrerPolicy: '',
          rel: '',
          remove() {},
        };
      },
      head: {
        appendChild(link: { onload: (() => void) | null; href: string; remove(): void }) {
          appended.push(link);
          return link;
        },
      },
    } as unknown as Document;

    class MockShadowRoot {}
    Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
      value: [],
      configurable: true,
      writable: true,
    });
    const previous = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', class { replaceSync(): void {} })],
      ['ShadowRoot', setGlobal('ShadowRoot', MockShadowRoot)],
      ['document', setGlobal('document', doc)],
      ['window', setGlobal('window', {})],
    ] as const;

    try {
      const metaA: TemplateMeta = { v: 8, h: '<link rel="stylesheet" href="shared-child.css"><p>A</p>' };
      const metaB: TemplateMeta = { v: 8, h: '<link rel="stylesheet" href="shared-child.css"><p>B</p>' };

      // Component A warms the shared stylesheet at t=200 (browser records startTime=202).
      const readyA = prepareTemplateLinkStyles(metaA);
      // Under CPU contention (>1ms later), Component B warms the same URL at t=215.
      // Chromium deduplicates against A's fetch and emits no second ResourceTiming entry.
      now = 215;
      const readyB = prepareTemplateLinkStyles(metaB);
      for (const p of appended) p.onload?.();
      await Promise.all([readyA, readyB]);

      // Component B mounts at t=300 and must still promote using the shared t=200 window.
      now = 300;
      const linkB = createMockLink(href, false);
      (linkB as unknown as {
        ownerDocument: Document;
        rel: string;
        relList: { contains(t: string): boolean };
        type: string;
        crossOrigin: null;
        integrity: string;
        referrerPolicy: string;
        hasAttribute(name: string): boolean;
        sheet: { cssRules: Array<{ type: number; cssText: string }> };
      }).ownerDocument = doc;
      Object.assign(linkB, {
        rel: 'stylesheet',
        relList: { contains: (t: string) => t === 'stylesheet' },
        type: '',
        crossOrigin: null,
        integrity: '',
        referrerPolicy: '',
        hasAttribute: (name: string) => name === 'href',
        sheet: { cssRules: [{ type: 1, cssText: '.b { color: purple; }' }] },
      });
      const rootB = {
        ownerDocument: doc,
        adoptedStyleSheets: [] as unknown[],
        prepend() {},
        querySelectorAll: () => [],
      } as unknown as ShadowRoot;
      const stagingB = {
        querySelectorAll: () => [linkB],
        querySelector: () => null,
      } as unknown as ParentNode;
      const hostB = {
        style: { getPropertyValue: () => '', setProperty() {}, removeProperty() {} },
        hasAttribute: () => false,
        getAttribute: () => null,
        removeAttribute() {},
      } as unknown as HTMLElement;

      installTemplateLinkStyles(hostB, metaB, rootB, stagingB, []);
      linkB.dispatch('load');

      assert.equal(rootB.adoptedStyleSheets.length, 1);
      assert.equal(linkB.disabled, true);
    } finally {
      for (const [name, descriptor] of previous) restoreGlobal(name, descriptor);
    }
  });
});

describe('adoptPreparedSheets no-op guard', () => {
  class MockCssStyleSheet {
    cssText = '';
    replaceSync(text: string): void {
      this.cssText = text;
    }
  }
  class MockShadowRoot {}
  Object.defineProperty(MockShadowRoot.prototype, 'adoptedStyleSheets', {
    value: [],
    configurable: true,
    writable: true,
  });

  function createPromotableLink(href: string, cssText: string): HTMLLinkElement {
    return {
      href,
      disabled: false,
      media: '',
      rel: 'stylesheet',
      relList: { contains: (token: string) => token === 'stylesheet' },
      sheet: { cssRules: [{ cssText }] },
      addEventListener() {},
      removeEventListener() {},
      remove() {},
      getAttribute(name: string) {
        return name === 'href' ? href : null;
      },
      hasAttribute() {
        return false;
      },
    } as unknown as HTMLLinkElement;
  }

  function createTrackedRoot(owner: Document, initial: CSSStyleSheet[]): {
    root: ShadowRoot;
    getSetterCalls: () => number;
    getSheets: () => CSSStyleSheet[];
    setSheets: (sheets: CSSStyleSheet[]) => void;
  } {
    let current = initial;
    let setterCalls = 0;
    const root = {
      ownerDocument: owner,
      get adoptedStyleSheets(): CSSStyleSheet[] {
        return current;
      },
      set adoptedStyleSheets(next: CSSStyleSheet[]) {
        setterCalls += 1;
        current = next;
      },
    } as unknown as ShadowRoot;
    return {
      root,
      getSetterCalls: () => setterCalls,
      getSheets: () => current,
      setSheets: (sheets: CSSStyleSheet[]) => {
        current = sheets;
        setterCalls = 0;
      },
    };
  }

  test('skips adoptedStyleSheets assignment when sheets already match target prefix or suffix, and still updates on order/duplicate mismatches', (context) => {
    const owner = { baseURI: 'https://example.test/' } as unknown as Document;
    const host = { localName: 'test-adopted' } as unknown as HTMLElement;
    const hrefA = 'https://example.test/a.css';
    const hrefB = 'https://example.test/b.css';
    context.mock.method(performance, 'getEntriesByName', (name: string) => {
      if (name !== hrefA && name !== hrefB) return [];
      return [{
        initiatorType: 'link',
        startTime: performance.now() + 10,
        redirectStart: 0,
        redirectEnd: 0,
        workerStart: 0,
        responseStatus: 200,
        transferSize: 128,
        encodedBodySize: 128,
        decodedBodySize: 128,
      }];
    });
    const previous = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', MockCssStyleSheet)],
      ['ShadowRoot', setGlobal('ShadowRoot', MockShadowRoot)],
      ['window', setGlobal('window', {})],
      ['document', setGlobal('document', { baseURI: 'https://example.test/', head: {} })],
    ] as const;

    try {
      const seedRoot = { ownerDocument: owner, adoptedStyleSheets: [] as CSSStyleSheet[] } as unknown as ShadowRoot;
      installComponentLinkStyles(
        host,
        seedRoot,
        [createPromotableLink(hrefA, '.a{color:red}'), createPromotableLink(hrefB, '.b{color:blue}')],
        COMPONENT_LINKS_EAGER,
      );
      const [sheetA, sheetB] = seedRoot.adoptedStyleSheets;
      assert.ok(sheetA && sheetB, 'expected promoted sheets');
      const existing = new MockCssStyleSheet() as unknown as CSSStyleSheet;

      // Prepend no-op: sheets already at prefix with no duplicates.
      const tracked = createTrackedRoot(owner, [sheetA, sheetB, existing]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA, hrefB]), true);
      assert.equal(tracked.getSetterCalls(), 0);
      assert.deepEqual(tracked.getSheets(), [sheetA, sheetB, existing]);

      // Append no-op: sheets already at suffix with no duplicates.
      tracked.setSheets([existing, sheetA, sheetB]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA, hrefB], COMPONENT_LINKS_APPEND), true);
      assert.equal(tracked.getSetterCalls(), 0);
      assert.deepEqual(tracked.getSheets(), [existing, sheetA, sheetB]);

      // Order mismatch: must reassign to move sheets to prefix.
      tracked.setSheets([existing, sheetA, sheetB]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA, hrefB]), true);
      assert.equal(tracked.getSetterCalls(), 1);
      assert.deepEqual(tracked.getSheets(), [sheetA, sheetB, existing]);

      // Duplicate outside prefix slice: must reassign and deduplicate.
      tracked.setSheets([sheetA, existing, sheetA]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA]), true);
      assert.equal(tracked.getSetterCalls(), 1);
      assert.deepEqual(tracked.getSheets(), [sheetA, existing]);

      // Duplicate outside suffix slice: must reassign and deduplicate.
      tracked.setSheets([sheetA, existing, sheetA]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA], COMPONENT_LINKS_APPEND), true);
      assert.equal(tracked.getSetterCalls(), 1);
      assert.deepEqual(tracked.getSheets(), [existing, sheetA]);

      // Missing sheet: must reassign.
      tracked.setSheets([existing]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA]), true);
      assert.equal(tracked.getSetterCalls(), 1);
      assert.deepEqual(tracked.getSheets(), [sheetA, existing]);

      // Prepend boundary (current.length < sheets.length): partial overlap.
      tracked.setSheets([sheetA]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA, hrefB]), true);
      assert.equal(tracked.getSetterCalls(), 1);
      assert.deepEqual(tracked.getSheets(), [sheetA, sheetB]);

      // Prepend boundary (current.length < sheets.length): disjoint existing sheet.
      tracked.setSheets([existing]);
      assert.equal(adoptPromotedComponentLinks(tracked.root, [hrefA, hrefB]), true);
      assert.equal(tracked.getSetterCalls(), 1);
      assert.deepEqual(tracked.getSheets(), [sheetA, sheetB, existing]);
    } finally {
      for (const [name, descriptor] of previous) restoreGlobal(name, descriptor);
    }
  });
});

describe('warm Shadow <link> promotion reconciliation (Threads #5, #9, #10, #11, #14)', () => {
  test('skips reconciler allocation when hasHook is omitted, and reconciles <style> append, adoptedStyleSheets replacement, link href/media mutation, and link removal', async (context) => {
    const href = 'https://example.test/warm-reconcile.css';
    const timingEntries = [{
      initiatorType: 'link',
      startTime: 50,
      redirectStart: 0,
      redirectEnd: 0,
      workerStart: 0,
      responseStatus: 200,
    }];
    context.mock.method(performance, 'now', () => 50);
    context.mock.method(performance, 'getEntriesByName', (name: string, type?: string) =>
      name === href && type === 'resource' ? timingEntries : [],
    );

    const doc = {
      baseURI: 'https://example.test/',
      querySelector: () => null,
      head: { appendChild: (l: { onload?: (() => void) | null }) => (l.onload?.(), l), querySelectorAll: () => [] },
      createElement(tag: string) {
        if (tag === 'template') {
          const link = {
            localName: 'link',
            relList: { contains: (t: string) => t === 'stylesheet' },
            getAttribute: (n: string) => (n === 'href' ? 'warm-reconcile.css' : null),
            attributes: [{ name: 'rel' }, { name: 'href' }],
            disabled: false, integrity: '', media: '', referrerPolicy: '', title: '', type: '',
          };
          return {
            set innerHTML(_h: string) {},
            content: { querySelectorAll: () => [link], querySelector: () => null },
          };
        }
        return {
          as: '', crossOrigin: '', href: '', integrity: '', nonce: '', onerror: null, onload: null,
          referrerPolicy: '', rel: '', textContent: '', sheet: { cssRules: [{}] }, remove() {},
        };
      },
    } as unknown as Document;

    class MockSheet { replaceSync(): void {} }
    class MockSR {}
    Object.defineProperty(MockSR.prototype, 'adoptedStyleSheets', { value: [], configurable: true, writable: true });

    const prev = [
      ['CSSStyleSheet', setGlobal('CSSStyleSheet', MockSheet)],
      ['ShadowRoot', setGlobal('ShadowRoot', MockSR)],
      ['document', setGlobal('document', doc)],
      ['window', setGlobal('window', {})],
    ] as const;

    const makeMockLink = (root: ShadowRoot) => {
      const l = {
        localName: 'link',
        ownerDocument: doc,
        parentNode: root as unknown as ParentNode | null,
        rel: 'stylesheet',
        relList: { contains: (t: string) => t === 'stylesheet' },
        href,
        media: '',
        type: '',
        disabled: false,
        crossOrigin: null,
        integrity: '',
        referrerPolicy: '',
        sheet: { cssRules: [{ type: 1, cssText: '.x { color: red; }' }] },
        hasAttribute: (n: string) => n === 'href',
        addEventListener(_t: string, _fn: EventListener) {},
        removeEventListener() {},
        dispatchLoad() {},
      };
      return l;
    };

    try {
      const meta: TemplateMeta = { v: 8, h: '<link rel="stylesheet" href="warm-reconcile.css"><p></p>' };
      await prepareTemplateLinkStyles(meta);
      const host = { localName: 'warm-rec-el' } as unknown as HTMLElement;

      // 1. Cold mount warms state.sh via native load AND registers reconciler via cbs[4]
      let loadFn: EventListener | undefined;
      let coldHasStyle = false;
      let coldReconcile: (() => boolean) | undefined;
      const coldLinks: ReturnType<typeof makeMockLink>[] = [];
      const coldRoot = {
        ownerDocument: doc,
        adoptedStyleSheets: [] as unknown[],
        prepend() {},
        contains: (n: Node) => coldLinks.includes(n as never),
        querySelector: (s: string) => (s === 'style' && coldHasStyle ? ({} as Element) : null),
        querySelectorAll: (s: string) => (s === 'style' ? (coldHasStyle ? [{}] : []) : coldLinks),
        replaceChildren() { coldLinks.length = 0; },
      } as unknown as ShadowRoot;
      const coldLink = {
        ...makeMockLink(coldRoot),
        addEventListener(t: string, fn: EventListener) { if (t === 'load') loadFn = fn; },
      };
      coldLinks.push(coldLink);
      installTemplateLinkStyles(host, meta, coldRoot, {
        firstChild: null,
        querySelector: () => null,
        querySelectorAll: () => [coldLink],
      } as unknown as ParentNode, [], [undefined, undefined, undefined, undefined, (fn) => { coldReconcile = fn; }]);
      loadFn?.({ type: 'load' } as Event);
      assert.equal(coldRoot.adoptedStyleSheets.length, 1, 'cold mount must promote state.sh');
      assert.ok(coldReconcile, 'cold mount must also register reconciler');
      assert.equal(coldReconcile!(), false, 'clean cold instance keeps promoted sheet');
      coldHasStyle = true;
      assert.equal(coldReconcile!(), true, 'reconnecting cold instance with <style> append reverts promoted sheet');
      assert.equal(coldRoot.adoptedStyleSheets.length, 0);
      assert.equal(coldLink.disabled, false);

      // 2. Hook-free warm mount (no cbs[4]) adopts synchronously without allocating reconciler
      const plainRoot = {
        ownerDocument: doc, adoptedStyleSheets: [] as unknown[],
        prepend() {}, contains: () => true, querySelector: () => null, querySelectorAll: () => [],
      } as unknown as ShadowRoot;
      const plainLink = makeMockLink(plainRoot);
      assert.equal(
        installTemplateLinkStyles(host, meta, plainRoot, {
          querySelector: () => null, querySelectorAll: () => [plainLink],
        } as unknown as ParentNode, []),
        false,
      );
      assert.equal(plainRoot.adoptedStyleSheets.length, 1);
      assert.equal(plainLink.disabled, true);

      // Helper for warm mounts with a reconciler (cbs[4])
      const warmMount = (nested = false) => {
        let hasStyle = false;
        const rootLinks: ReturnType<typeof makeMockLink>[] = [];
        const root = {
          ownerDocument: doc,
          adoptedStyleSheets: [] as unknown[],
          prepend() {},
          contains: (n: Node) => rootLinks.includes(n as never),
          querySelector: (s: string) => (s === 'style' && hasStyle ? ({} as Element) : null),
          querySelectorAll: (s: string) => (s === 'style' ? (hasStyle ? [{}] : []) : rootLinks),
          setHasStyle(v: boolean) { hasStyle = v; },
        };
        const link = makeMockLink(nested ? ({ localName: 'div' } as unknown as ShadowRoot) : (root as unknown as ShadowRoot));
        rootLinks.push(link);
        let reconcile: (() => boolean) | undefined;
        installTemplateLinkStyles(host, meta, root as unknown as ShadowRoot, {
          querySelector: () => null, querySelectorAll: () => [link],
        } as unknown as ParentNode, [], [undefined, undefined, undefined, undefined, (fn) => { reconcile = fn; }]);
        assert.equal(root.adoptedStyleSheets.length, 1);
        assert.equal(link.disabled, true);
        assert.ok(reconcile);
        return { root, link, rootLinks, reconcile: reconcile! };
      };

      // 3. Nested template <link> stays promoted (not treated as removed) and re-enables cleanly on fallback
      const mNested = warmMount(true);
      assert.equal(mNested.reconcile(), false, 'nested template <link> inside shadow tree must not falsely revert');
      assert.equal(mNested.root.adoptedStyleSheets.length, 1);
      mNested.root.setHasStyle(true);
      assert.equal(mNested.reconcile(), true, 'nested template <link> reverts when <style> is appended');
      assert.equal(mNested.root.adoptedStyleSheets.length, 0);
      assert.equal(mNested.link.disabled, false, 'nested template <link> must be re-enabled on fallback');

      // 3b. Added or reordered <link rel="stylesheet"> triggers fallback so cascade order stays accurate
      const mExtra = warmMount();
      const extraLink = makeMockLink(mExtra.root as unknown as ShadowRoot);
      mExtra.rootLinks.push(extraLink);
      assert.equal(mExtra.reconcile(), true, 'extra stylesheet <link> added by hook must revert promoted sheets');
      assert.equal(mExtra.root.adoptedStyleSheets.length, 0);
      assert.equal(mExtra.link.disabled, false);

      // 4. Replacing shadowRoot.adoptedStyleSheets re-enables native link while preserving author sheet
      const mAdopted = warmMount();
      const authorSheet = new MockSheet();
      mAdopted.root.adoptedStyleSheets = [authorSheet];
      assert.equal(mAdopted.reconcile(), true);
      assert.deepEqual(mAdopted.root.adoptedStyleSheets, [authorSheet]);
      assert.equal(mAdopted.link.disabled, false);

      // 5. Mutating link.media / link.href reverts promoted sheet and preserves author-set attributes
      const mMut = warmMount();
      mMut.link.media = 'print';
      mMut.link.href = 'https://example.test/other.css';
      assert.equal(mMut.reconcile(), true);
      assert.equal(mMut.root.adoptedStyleSheets.length, 0);
      assert.equal(mMut.link.disabled, false);
      assert.equal(mMut.link.media, 'print');
      assert.equal(mMut.link.href, 'https://example.test/other.css');

      // 6. Removing template link drops promoted sheet without re-enabling detached link
      const mRm = warmMount();
      mRm.rootLinks.length = 0;
      mRm.link.parentNode = null;
      assert.equal(mRm.reconcile(), true);
      assert.equal(mRm.root.adoptedStyleSheets.length, 0);
      assert.equal(mRm.link.disabled, true, 'detached link must remain untouched');

      // 7. Completed warm mount keeps its reconciler across $destroy() (retained shadow DOM) so
      //    reconnecting and appending <style> still reverts old adopted CSS cleanly.
      let retHasStyle = false;
      const retLinks: ReturnType<typeof makeMockLink>[] = [];
      const retRoot = {
        ownerDocument: doc,
        adoptedStyleSheets: [] as unknown[],
        prepend() {},
        contains: (n: Node) => retLinks.includes(n as never),
        querySelector: (s: string) => (s === 'style' && retHasStyle ? ({} as Element) : null),
        querySelectorAll: (s: string) => (s === 'style' ? (retHasStyle ? [{}] : []) : retLinks),
        replaceChildren() { retLinks.length = 0; },
      } as unknown as ShadowRoot;
      const retLink = makeMockLink(retRoot);
      retLinks.push(retLink);
      const retHost = { localName: 'warm-rec-el', shadowRoot: retRoot, $b: (fn: () => void) => fn() } as unknown as HTMLElement & import('./aot-types.js').AotHost;
      installAotTemplateLinkStyles(
        retHost,
        meta,
        { querySelector: () => null, querySelectorAll: () => [retLink] } as unknown as Element,
        { c: retRoot, n: [], t: [], cd: [], rp: [], up() {} },
        true,
        () => {},
      );
      assert.equal(retRoot.adoptedStyleSheets.length, 1);
      // $destroy() calls cancelTemplateLinkStyleMount on a completed mount (retained shadow root):
      assert.equal(cancelTemplateLinkStyleMount(retRoot, retHost), false);
      // Later reconnect hydrates retained shadow root and mountedCallback() appends <style>:
      retHasStyle = true;
      reconcileTemplateLinkStyles(retHost);
      assert.equal(retRoot.adoptedStyleSheets.length, 0, 'retained reconciler must revert old adopted CSS after post-$destroy reconnect');
      assert.equal(retLink.disabled, false);

      // 8. Cold deferred mount: a media-only change during beforeAppend must NOT re-arm a load listener
      //    (browsers never re-fire load for media-only changes), so content commits immediately.
      let defLoadFn: EventListener | undefined;
      let defLoadArms = 0;
      let defCommitted = false;
      let defSettled = false;
      const defAppended: unknown[] = [];
      const defRoot = {
        ownerDocument: doc,
        adoptedStyleSheets: [] as unknown[],
        prepend() {},
        appendChild(n: unknown) { defAppended.push(n); return n; },
        contains: () => true,
        querySelector: () => null,
        querySelectorAll: () => [],
        replaceChildren() {},
      } as unknown as ShadowRoot;
      const defLink = {
        ...makeMockLink(defRoot),
        media: 'not all',
        sheet: null as unknown,
        addEventListener(t: string, fn: EventListener) {
          if (t === 'load') { defLoadArms++; defLoadFn = fn; }
        },
      };
      const defContentNode = { localName: 'span' };
      const defStaging = {
        _children: [defContentNode] as unknown[],
        get firstChild() { return this._children[0] ?? null; },
        querySelector: () => null,
        querySelectorAll: () => [defLink],
      };
      // Emulate CSP-blocked shadow guard (s.sheet is null -> guard.e = false -> deferContent = true)
      const origCreate = doc.createElement.bind(doc);
      (doc as unknown as { createElement: (t: string) => unknown }).createElement = (t: string) =>
        t === 'style' ? { nonce: '', textContent: '', sheet: null, remove() {} } : origCreate(t);
      const defHost = {
        localName: 'warm-rec-el',
        style: { getPropertyValue: () => '', getPropertyPriority: () => '', setProperty() {}, removeProperty() {} },
        hasAttribute: () => false,
        getAttribute: () => null,
        removeAttribute() {},
      } as unknown as HTMLElement;
      try {
        const deferred = installTemplateLinkStyles(
          defHost,
          meta,
          defRoot,
          defStaging as unknown as ParentNode,
          [defLink as unknown as Node],
          [
            undefined,
            () => { defSettled = true; },
            undefined,
            undefined,
            undefined,
            () => {
              // Simulate beforeAppend updating only media from 'not all' -> 'all'
              defLink.media = 'all';
              defStaging._children.length = 0;
            },
            () => { defCommitted = true; },
          ],
        );
        assert.equal(deferred, true, 'CSP-blocked guard must take deferred cold mount path');
        assert.equal(defLoadArms, 1);
        defLoadFn?.({ type: 'load' } as Event);
        assert.equal(defLoadArms, 1, 'media-only change must not re-arm load listener');
        assert.equal(defCommitted, true, 'deferred mount must commit content on media-only change');
        assert.equal(defSettled, true, 'deferred mount must settle MOUNT_WORK on media-only change');
      } finally {
        (doc as unknown as { createElement: typeof origCreate }).createElement = origCreate;
      }

      // 9. Cold mount with effective guard: mutating link.href before load settles must reject
      //    shared promotion so state.sh is NOT poisoned with the mutated URL's CSS.
      const poisonHref = 'https://example.test/cold-poison-orig.css';
      const mutatedHref = 'https://example.test/cold-poison-mutated.css';
      const origEntries = [{
        initiatorType: 'link',
        startTime: 50,
        redirectStart: 0,
        redirectEnd: 0,
        workerStart: 0,
        responseStatus: 200,
      }];
      context.mock.method(performance, 'getEntriesByName', (name: string, type?: string) =>
        (name === poisonHref || name === mutatedHref) && type === 'resource' ? origEntries : [],
      );
      const origCreate2 = doc.createElement.bind(doc);
      (doc as unknown as { createElement: (t: string) => unknown }).createElement = (t: string) => {
        if (t === 'template') {
          const tLink = {
            localName: 'link',
            relList: { contains: (tok: string) => tok === 'stylesheet' },
            getAttribute: (n: string) => (n === 'href' ? 'cold-poison-orig.css' : null),
            attributes: [{ name: 'rel' }, { name: 'href' }],
            disabled: false, integrity: '', media: '', referrerPolicy: '', title: '', type: '',
          };
          return {
            set innerHTML(_h: string) {},
            content: { querySelectorAll: () => [tLink], querySelector: () => null },
          };
        }
        return origCreate2(t);
      };
      try {
        const poisonMeta: TemplateMeta = { v: 8, h: '<link rel="stylesheet" href="cold-poison-orig.css"><p></p>' };
        await prepareTemplateLinkStyles(poisonMeta);
        let pLoad1: EventListener | undefined;
        const pLinks1: Array<ReturnType<typeof makeMockLink>> = [];
        const pRoot1 = {
          ownerDocument: doc,
          adoptedStyleSheets: [] as unknown[],
          prepend() {},
          contains: (n: Node) => pLinks1.includes(n as never),
          querySelector: () => null,
          querySelectorAll: (s: string) => (s === 'style' ? [] : pLinks1),
          replaceChildren() { pLinks1.length = 0; },
        } as unknown as ShadowRoot;
        const pLink1 = {
          ...makeMockLink(pRoot1),
          href: poisonHref,
          sheet: { cssRules: [{ type: 1, cssText: '.mutated { color: green; }' }] },
          addEventListener(t: string, fn: EventListener) { if (t === 'load') pLoad1 = fn; },
        };
        pLinks1.push(pLink1);
        assert.equal(
          installTemplateLinkStyles(host, poisonMeta, pRoot1, {
            firstChild: null, querySelector: () => null, querySelectorAll: () => [pLink1],
          } as unknown as ParentNode, []),
          false,
        );
        // Hook mutates link.href before native load settles:
        pLink1.href = mutatedHref;
        pLoad1?.({ type: 'load' } as Event);
        assert.equal(pRoot1.adoptedStyleSheets.length, 0, 'mutated cold instance must stay on native link');
        assert.equal(pLink1.disabled, false, 'mutated cold instance must not disable its native link');

        // Subsequent unmodified instance must NOT receive a poisoned state.sh; it loads & promotes original CSS:
        let pLoad2: EventListener | undefined;
        const pLinks2: Array<ReturnType<typeof makeMockLink>> = [];
        const pRoot2 = {
          ownerDocument: doc,
          adoptedStyleSheets: [] as unknown[],
          prepend() {},
          contains: (n: Node) => pLinks2.includes(n as never),
          querySelector: () => null,
          querySelectorAll: (s: string) => (s === 'style' ? [] : pLinks2),
          replaceChildren() { pLinks2.length = 0; },
        } as unknown as ShadowRoot;
        const pLink2 = {
          ...makeMockLink(pRoot2),
          href: poisonHref,
          sheet: { cssRules: [{ type: 1, cssText: '.orig { color: blue; }' }] },
          addEventListener(t: string, fn: EventListener) { if (t === 'load') pLoad2 = fn; },
        };
        pLinks2.push(pLink2);
        installTemplateLinkStyles(host, poisonMeta, pRoot2, {
          firstChild: null, querySelector: () => null, querySelectorAll: () => [pLink2],
        } as unknown as ParentNode, []);
        assert.equal(pRoot2.adoptedStyleSheets.length, 0, 'second instance must not adopt a poisoned sheet before load');
        assert.ok(pLoad2, 'second instance must perform clean native load of original stylesheet');
        pLoad2!({ type: 'load' } as Event);
        assert.equal(pRoot2.adoptedStyleSheets.length, 1, 'unmodified second instance promotes original CSS cleanly');
        assert.equal(pLink2.disabled, true);
      } finally {
        (doc as unknown as { createElement: typeof origCreate2 }).createElement = origCreate2;
      }
    } finally {
      for (const [name, descriptor] of prev) restoreGlobal(name, descriptor);
    }
  });
});
