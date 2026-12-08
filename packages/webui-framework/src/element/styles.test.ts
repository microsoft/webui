// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import { sameComponentStyleResource } from './style-catalog.js';
import {
  activateRouteStyles,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  COMPONENT_LAZY_OWNER,
  enableLazyComponentStyles,
  installComponentStyles,
  installMountedComponentStyles,
  installLazyComponentStyles,
  prepareRouteStyles,
  registerComponentStyles,
  setCssModuleLoaderForTests,
  type ComponentStyles,
} from './styles.js';
import { setLinkGuardHook } from './link-styles.js';

enableLazyComponentStyles();

test('resource equality shares member comparison without conflating absent and empty members', () => {
  const resource = { kind: 'link' as const, href: '/component.css' };
  assert.equal(sameComponentStyleResource(resource, { ...resource }), true);
  assert.equal(sameComponentStyleResource(resource, { ...resource, members: [] }), false);
  assert.equal(sameComponentStyleResource({ ...resource, members: [] }, resource), false);
  const members = ['first', 'second'];
  assert.equal(sameComponentStyleResource({ ...resource, members }, { ...resource, members }), true);
  assert.equal(sameComponentStyleResource(
    { ...resource, members }, { ...resource, members: [...members] },
  ), true);
  assert.equal(sameComponentStyleResource(
    { ...resource, members }, { ...resource, members: ['second', 'first'] },
  ), false);
});

class FakeElement extends EventTarget {
  localName: string;
  type = '';
  rel = '';
  href = '';
  media = '';
  disabled = false;
  nonce = '';
  textContent = '';
  removed = false;
  parent?: FakeParent;
  sheet: CSSStyleSheet | null = null;
  private readonly attributes = new Map<string, string>();

  constructor(localName = '') {
    super();
    this.localName = localName;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  get parentNode(): FakeParent | undefined {
    return this.parent;
  }

  removeAttribute(name: string): void {
    this.attributes.delete(name);
  }

  remove(): void {
    this.removed = true;
    this.parent?.detach(this);
  }
}

class FakeParent {
  private readonly childElements: FakeElement[] = [];
  private readonly nestedElements: FakeElement[] = [];
  markerScans = 0;

  get children(): FakeElement[] {
    this.markerScans++;
    return this.childElements;
  }

  /** Mirrors the DOM property, which reading must not count as a scan. */
  get childElementCount(): number {
    return this.childElements.length;
  }

  querySelectorAll(): FakeElement[] {
    return this.childElements.concat(this.nestedElements).filter(child =>
      child.getAttribute('data-webui-resource') !== null
    );
  }

  appendChild(child: FakeElement): FakeElement {
    child.parent?.detach(child);
    this.childElements.push(child);
    child.parent = this;
    return child;
  }

  insertBefore(child: FakeElement, before: FakeElement | null): FakeElement {
    child.parent?.detach(child);
    const index = before ? this.childElements.indexOf(before) : -1;
    if (index < 0) this.childElements.push(child);
    else this.childElements.splice(index, 0, child);
    child.parent = this;
    return child;
  }

  appendNested(child: FakeElement): FakeElement {
    child.parent?.detach(child);
    this.nestedElements.push(child);
    child.parent = this;
    return child;
  }

  detach(child: FakeElement): void {
    let index = this.childElements.indexOf(child);
    if (index >= 0) this.childElements.splice(index, 1);
    index = this.nestedElements.indexOf(child);
    if (index >= 0) this.nestedElements.splice(index, 1);
    if (child.parent === this) child.parent = undefined;
  }
}

function fakeDocument(globalNonce = '', metaNonce = ''): Document {
  const head = new FakeParent();
  return {
    nodeType: 9,
    head,
    createElement: (name: string) => new FakeElement(name),
    defaultView: globalNonce ? { __webui: { nonce: globalNonce } } : null,
    querySelector: () => metaNonce ? { content: metaNonce } : null,
    querySelectorAll: (_selector?: string) => head.querySelectorAll(),
  } as unknown as Document;
}

function fakeShadow(ownerDocument: Document): ShadowRoot {
  const root = new FakeParent() as FakeParent & {
    nodeType: number;
    ownerDocument: Document;
    adoptedStyleSheets: CSSStyleSheet[];
  };
  root.nodeType = 11;
  root.ownerDocument = ownerDocument;
  root.adoptedStyleSheets = [];
  return root as unknown as ShadowRoot;
}

function styles(closures: Record<string, string[]>): ComponentStyles {
  return {
    version: 1,
    strategy: 'style',
    resources: {
      first: { kind: 'style', css: '.first{}' },
      second: { kind: 'style', css: '.second{}' },
    },
    closures,
  };
}

describe('component style resources', () => {
  test('lazy installation appends missing resources after eager shared rules and completes synchronously', () => {
    const document = fakeDocument();
    const host = new FakeElement() as unknown as HTMLElement;
    registerComponentStyles(styles({ eager: ['second'], lazy: ['first', 'second'] }), document);
    installComponentStyles('eager', document);
    assert.equal(installLazyComponentStyles('lazy', document, host), undefined);
    assert.deepEqual((document.head as unknown as FakeParent).children
      .map(child => child.getAttribute('data-webui-resource')), ['second', 'first']);
    assert.equal(installLazyComponentStyles('lazy', document, host), undefined);
  });

  test('claims lazy SSR markers into the persistent style scope before hydration', () => {
    for (const shadow of [false, true]) {
      const document = fakeDocument();
      const target = shadow ? fakeShadow(document) : document;
      const scope = (shadow ? target : document.head) as unknown as FakeParent;
      const marker = new FakeElement('style');
      marker.setAttribute('data-webui-resource', 'first');
      marker.setAttribute('data-webui-lazy-style', '');
      scope.appendNested(marker);
      Object.defineProperty(marker, 'parentNode', { value: null });
      registerComponentStyles(styles({ eager: [], lazy: ['first'] }), document);
      installMountedComponentStyles('eager', target, new FakeElement() as unknown as HTMLElement, 0);
      assert.deepEqual(scope.children, [marker]);
      assert.equal(marker.getAttribute('data-webui-lazy-style'), null);
      assert.equal(installLazyComponentStyles('lazy', target, new FakeElement() as unknown as HTMLElement), undefined);
      assert.equal(scope.children.length, 1);
    }
  });

  test('lazy native links gate completion, reject on failure, and retry without stale installed state', async () => {
    const document = fakeDocument();
    const host = new FakeElement() as unknown as HTMLElement;
    registerComponentStyles({
      version: 1, strategy: 'link',
      resources: { first: { kind: 'link', href: 'first.css', members: ['member-a', 'member-b'] } },
      closures: { lazy: ['first'] },
    }, document);
    const first = installLazyComponentStyles('lazy', document, host);
    assert.ok(first);
    const failed = (document.head as unknown as FakeParent).children[0];
    failed.dispatchEvent(new Event('error'));
    await assert.rejects(first, /Stylesheet failed to load/);
    assert.equal((document.head as unknown as FakeParent).children.length, 0);
    const retry = installLazyComponentStyles('lazy', document, host);
    assert.ok(retry);
    let completed = false;
    void retry.then(() => { completed = true; });
    await Promise.resolve();
    assert.equal(completed, false);
    const link = (document.head as unknown as FakeParent).children[0];
    link.sheet = {} as CSSStyleSheet;
    link.dispatchEvent(new Event('load'));
    await retry;
    assert.equal(installLazyComponentStyles('lazy', document, host), undefined);
    assert.equal((document.head as unknown as FakeParent).children.length, 1);
  });

  test('only a late streamed lazy owner needs another scoped SSR marker scan', () => {
    const document = fakeDocument();
    const parent = document.head as unknown as FakeParent;
    registerComponentStyles(styles({ eager: [], lazy: ['first'] }), document);
    installMountedComponentStyles('eager', document, new FakeElement() as unknown as HTMLElement, 0);
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'first');
    marker.setAttribute('data-webui-lazy-style', '');
    parent.appendNested(marker);
    Object.defineProperty(marker, 'parentNode', { value: null });
    let scans = 0;
    const host = {
      hasAttribute: () => true,
      querySelectorAll: () => { scans++; return [marker]; },
    } as unknown as HTMLElement;
    installMountedComponentStyles('eager', document, host, 0);
    assert.equal(scans, 0);
    installMountedComponentStyles('eager', document, host, COMPONENT_LAZY_OWNER);
    assert.equal(scans, 1);
    assert.deepEqual(parent.children, [marker]);
  });

  test('unstyled mounts skip DOM claiming and still install styles registered later', async () => {
    const document = fakeDocument();
    const source = new FakeElement() as unknown as HTMLElement;
    const query = document.querySelectorAll.bind(document);
    let scans = 0;
    Object.defineProperty(document, 'querySelectorAll', {
      value(selector: string) { scans++; return query(selector); },
    });
    registerComponentStyles({
      version: 1, strategy: 'style', resources: {}, closures: { empty: [] },
    }, document);
    assert.equal(installMountedComponentStyles('empty', document, source, 0), undefined);
    assert.equal(scans, 0);

    registerComponentStyles(styles({ root: ['first'] }), document);
    await installMountedComponentStyles('root', document, source, 0);
    assert.equal(scans, 1, 'a skipped empty catalog must not suppress later SSR claiming');
    const children = (document.head as unknown as FakeParent).children;
    assert.equal(children.length, 1);
    assert.equal(children[0].textContent, '.first{}');
  });

  test('an unresolved style closure still fails when the resource catalog is empty', () => {
    const document = fakeDocument();
    const source = new FakeElement() as unknown as HTMLElement;
    registerComponentStyles({
      version: 1, strategy: 'style', resources: {}, closures: { root: ['missing'] },
    }, document);
    assert.throws(
      () => installMountedComponentStyles('root', document, source, 0),
      /Missing component style resource "missing"/,
    );
  });

  test('an empty own closure still adopts registered SSR Module resources', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'shared');
    marker.setAttribute('data-webui-strategy', 'module');
    parent.appendNested(marker);
    registerComponentStyles({
      version: 1, strategy: 'module',
      resources: { shared: { kind: 'module', specifier: 'shared', css: '.shared{}' } },
      closures: { empty: [] },
    }, document);
    const sheet = {} as CSSStyleSheet;
    setCssModuleLoaderForTests(() => Promise.resolve({ default: sheet }));
    try {
      const source = new FakeElement() as unknown as HTMLElement;
      await installMountedComponentStyles('empty', root, source, 0);
      assert.deepEqual(root.adoptedStyleSheets, [sheet]);
      assert.equal(parent.querySelectorAll().length, 0);
    } finally {
      setCssModuleLoaderForTests();
    }
  });

  test('rejects registration without componentStyles', () => {
    assert.throws(
      () => registerComponentStyles(undefined, fakeDocument()),
      /componentStyles is required/,
    );
  });

  test('installs once per Document in closure order', async () => {
    const document = fakeDocument();
    registerComponentStyles(styles({ root: ['second', 'first'] }), document);

    await installComponentStyles('root', document);
    await installComponentStyles('root', document);

    const children = (document.head as unknown as FakeParent).children;
    assert.deepEqual(
      children.map(child => child.getAttribute('data-webui-resource')),
      ['second', 'first'],
    );
    assert.deepEqual(
      children.map(child => child.getAttribute('data-webui-strategy')),
      ['style', 'style'],
    );
  });

  test('warns in development when existing markers contradict closure order', () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const second = new FakeElement('style');
    second.setAttribute('data-webui-resource', 'second');
    parent.appendChild(second);
    const first = Object.assign(new FakeElement('style'), {
      compareDocumentPosition: () => 2,
    });
    first.setAttribute('data-webui-resource', 'first');
    parent.appendChild(first);
    const catalog = styles({ root: ['first', 'second', 'third'] });
    catalog.resources.third = { kind: 'style', css: '.third{}' };
    registerComponentStyles(catalog, document);
    const messages: string[] = [];
    const previousWarn = console.warn;
    console.warn = (...args: unknown[]) => messages.push(args.map(String).join(' '));
    try {
      installComponentStyles('root', root);
    } finally {
      console.warn = previousWarn;
    }
    assert.equal(messages.length, 1);
    assert.match(messages[0], /already installed in the opposite order/);
  });

  test('link resources resolve compiler paths against the runtime asset base', async () => {
    const document = Object.assign(fakeDocument(), {
      baseURI: 'https://site.example/news/',
      defaultView: { __webui: { assetBase: 'https://cdn.example/assets/' } },
    });
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: { card: { kind: 'link', href: 'app-card.css' } },
      closures: { root: ['card'] },
    }, document);

    await installComponentStyles('root', document);

    const [link] = (document.head as unknown as FakeParent).children;
    assert.equal(link.rel, 'stylesheet');
    assert.equal(link.href, 'https://cdn.example/assets/app-card.css');
    assert.equal(link.getAttribute('data-webui-resource'), 'card');
  });

  test('a bundled resource covers its member component closures', async () => {
    const document = fakeDocument();
    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: {
        '_chunk-first-2': {
          kind: 'style',
          css: '.first{}.second{}',
          members: ['first', 'second'],
        },
        first: { kind: 'style', css: '.first{}' },
        second: { kind: 'style', css: '.second{}' },
      },
      closures: {
        root: ['_chunk-first-2'],
        first: ['first'],
        second: ['second'],
      },
    }, document);

    await installComponentStyles('root', document);
    await installComponentStyles('first', document);
    await installComponentStyles('second', document);

    assert.deepEqual(
      (document.head as unknown as FakeParent).children
        .map(child => child.getAttribute('data-webui-resource')),
      ['_chunk-first-2'],
    );
  });

  test('claims nested SSR route styles before a descendant installs', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    for (const id of ['first', 'second']) {
      const marker = new FakeElement('style');
      marker.setAttribute('data-webui-resource', id);
      marker.setAttribute('data-webui-strategy', 'style');
      parent.appendNested(marker);
    }
    registerComponentStyles(styles({
      route: ['first', 'second'],
      descendant: ['second'],
    }), document);

    await installComponentStyles('descendant', root);
    await installComponentStyles('route', root);

    assert.equal(parent.children.length, 0, 'nested SSR markers must prevent direct duplicates');
    assert.deepEqual(
      parent.querySelectorAll().map(child => child.getAttribute('data-webui-resource')),
      ['first', 'second'],
    );
  });

  test('claims route markers added after the CSS tree was first scanned', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    registerComponentStyles(styles({
      empty: [],
      lateRoute: ['first'],
    }), document);
    await installComponentStyles('empty', root);

    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'first');
    marker.setAttribute('data-webui-strategy', 'style');
    const host = {
      parentElement: {
        localName: 'webui-route',
        children: [marker],
      },
    } as unknown as HTMLElement;
    await installMountedComponentStyles('lateRoute', root, host, 0);

    assert.equal(
      (root as unknown as FakeParent).children.length,
      0,
      'a streamed route marker must prevent a direct duplicate',
    );
  });

  test('adopts nested Module markers in route order when a descendant installs first', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const firstSheet = {} as CSSStyleSheet;
    const secondSheet = {} as CSSStyleSheet;
    for (const id of ['first', 'second']) {
      const marker = new FakeElement('style');
      marker.setAttribute('data-webui-resource', id);
      marker.setAttribute('data-webui-strategy', 'module');
      parent.appendNested(marker);
    }
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        first: { kind: 'module', specifier: 'first', css: '.first{}' },
        second: { kind: 'module', specifier: 'second', css: '.second{}' },
      },
      closures: {
        route: ['first', 'second'],
        descendant: ['second'],
      },
    }, document);
    setCssModuleLoaderForTests((specifier) => Promise.resolve({
      default: specifier === 'first' ? firstSheet : secondSheet,
    }));

    await Promise.all([
      installComponentStyles('descendant', root),
      installComponentStyles('route', root),
    ]);
    setCssModuleLoaderForTests();

    assert.deepEqual(root.adoptedStyleSheets, [firstSheet, secondSheet]);
    assert.equal(parent.querySelectorAll().length, 0, 'adopted SSR fallbacks must be removed');
  });

  test('installs around existing markers synchronously and caches the completed closure', () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const second = new FakeElement('style');
    second.setAttribute('data-webui-resource', 'second');
    parent.appendChild(second);
    registerComponentStyles(styles({ root: ['first', 'second'] }), document);

    assert.equal(installComponentStyles('root', root), undefined);
    assert.equal(parent.markerScans, 1);
    assert.equal(installComponentStyles('root', root), undefined);
    assert.equal(parent.markerScans, 1, 'a completed closure should not rescan markers');
    assert.deepEqual(
      parent.children.map(child => child.getAttribute('data-webui-resource')),
      ['first', 'second'],
    );
  });

  test('successive closures reuse cached markers instead of rescanning', async () => {
    const document = fakeDocument();
    const head = document.head as unknown as FakeParent;
    registerComponentStyles(
      styles({ 'root-a': ['first'], 'root-b': ['first', 'second'] }),
      document,
    );

    await installComponentStyles('root-a', document);
    const afterFirst = head.markerScans;
    await installComponentStyles('root-b', document);

    assert.equal(
      head.markerScans,
      afterFirst,
      'the second closure must reuse the marker cache the first install updated',
    );
    assert.deepEqual(
      head.children.map(child => child.getAttribute('data-webui-resource')),
      ['first', 'second'],
      'reused markers must still anchor the new resource in closure order',
    );
  });

  test('external mutation of the style scope invalidates the marker cache', async () => {
    const document = fakeDocument();
    const head = document.head as unknown as FakeParent;
    registerComponentStyles(
      styles({ 'root-a': ['second'], 'root-b': ['first', 'second'] }),
      document,
    );

    await installComponentStyles('root-a', document);
    // Somebody else drops our marker. The cached anchor is now stale, so the
    // next install has to notice and rescan rather than insert before a
    // detached element.
    head.children[0].remove();
    await installComponentStyles('root-b', document);

    assert.deepEqual(
      head.children.map(child => child.getAttribute('data-webui-resource')),
      ['first'],
      'only the resource that was not already installed should be appended',
    );
  });

  test('installs once in each ShadowRoot without a global proxy', async () => {
    const document = fakeDocument();
    const firstRoot = fakeShadow(document);
    const secondRoot = fakeShadow(document);
    registerComponentStyles(styles({ root: ['first'] }), document);

    await installComponentStyles('root', firstRoot);
    await installComponentStyles('root', firstRoot);
    await installComponentStyles('root', secondRoot);

    assert.equal((firstRoot as unknown as FakeParent).children.length, 1);
    assert.equal((secondRoot as unknown as FakeParent).children.length, 1);
  });

  test('installs a fresh inline closure without resolving insertion markers', () => {
    const document = fakeDocument('document-nonce');
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const host = new FakeElement() as unknown as HTMLElement;
    let anchorChecks = 0;
    let ssrScans = 0;
    const scan = parent.querySelectorAll.bind(parent);
    parent.querySelectorAll = () => { ssrScans++; return scan(); };
    Object.defineProperties(parent, {
      firstChild: { get: () => parent.children[0] ?? null },
      childElementCount: { get: () => { anchorChecks++; return parent.children.length; } },
    });
    registerComponentStyles(styles({ root: ['first'], descendant: ['first'] }), document);

    assert.equal(installMountedComponentStyles('root', root, host, COMPONENT_ROOT_FRESH), undefined);
    assert.equal(anchorChecks, 0);
    assert.equal(ssrScans, 0);
    assert.equal(installMountedComponentStyles('descendant', root, host, 0), undefined);
    assert.equal(parent.children.length, 1, 'a later closure must reuse the installed resource');
    assert.equal(parent.children[0].nonce, 'document-nonce');
    assert.equal(parent.children[0].textContent, '.first{}');
  });

  test('claims preexisting markers even when mount says its ShadowRoot is fresh', () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const host = new FakeElement() as unknown as HTMLElement;
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'first');
    parent.appendChild(marker);
    Object.defineProperty(parent, 'firstChild', { get: () => marker });
    registerComponentStyles(styles({ root: ['first'] }), document);

    assert.equal(installMountedComponentStyles('root', root, host, COMPONENT_ROOT_FRESH), undefined);
    assert.deepEqual(parent.children, [marker]);
  });

  test('applies the owning Document nonce to Document and ShadowRoot styles', async () => {
    const document = fakeDocument('document-nonce');
    const root = fakeShadow(document);
    registerComponentStyles(styles({ root: ['first'] }), document);

    await installComponentStyles('root', document);
    await installComponentStyles('root', root);

    assert.equal(
      (document.head as unknown as FakeParent).children[0].nonce,
      'document-nonce',
    );
    assert.equal(
      (root as unknown as FakeParent).children[0].nonce,
      'document-nonce',
    );

    const metaDocument = fakeDocument('', 'meta-nonce');
    const metaRoot = fakeShadow(metaDocument);
    registerComponentStyles(styles({ root: ['first'] }), metaDocument);
    await installComponentStyles('root', metaRoot);
    assert.equal(
      (metaRoot as unknown as FakeParent).children[0].nonce,
      'meta-nonce',
    );
  });

  test('claims only an exact SSR resource marker', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const nearMatch = new FakeElement('style');
    nearMatch.setAttribute('data-webui-resource', 'first-child');
    const exact = new FakeElement('style');
    exact.setAttribute('data-webui-resource', 'first');
    (root as unknown as FakeParent).appendChild(nearMatch);
    (root as unknown as FakeParent).appendChild(exact);
    registerComponentStyles(styles({ root: ['first'] }), document);

    await installComponentStyles('root', root);

    assert.equal((root as unknown as FakeParent).children.length, 2);
  });

  test('rejects conflicting definitions before publishing their closure', async () => {
    const document = fakeDocument();
    registerComponentStyles(styles({ root: ['first'] }), document);

    assert.doesNotThrow(() => registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { first: { css: '.first{}', kind: 'style' } },
      closures: { root: ['first'] },
    }, document));
    assert.throws(() => registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { first: { kind: 'style', css: '.conflict{}' } },
      closures: { conflicting: ['first'] },
    }, document), /Conflicting component style resource/);

    await installComponentStyles('conflicting', document);
    assert.equal((document.head as unknown as FakeParent).children.length, 0);
  });

  test('keeps unrelated adopted sheets and clears failed Module work for retry', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const unrelated = {} as CSSStyleSheet;
    const componentSheet = {} as CSSStyleSheet;
    root.adoptedStyleSheets = [unrelated];
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'module');
    (root as unknown as FakeParent).appendChild(marker);
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        module: { kind: 'module', specifier: 'module', css: '.retry{}' },
      },
      closures: { root: ['module'] },
    }, document);
    let attempts = 0;
    setCssModuleLoaderForTests(() => {
      attempts++;
      return attempts === 1
        ? Promise.reject(new Error('not registered yet'))
        : Promise.resolve({ default: componentSheet });
    });

    const failedInstall = installComponentStyles('root', root);
    assert.ok(failedInstall);
    await assert.rejects(failedInstall);
    assert.equal(marker.removed, false);
    const retry = installComponentStyles('root', root);
    assert.ok(retry);
    await retry;
    setCssModuleLoaderForTests();

    assert.equal(attempts, 2);
    assert.deepEqual(root.adoptedStyleSheets, [unrelated, componentSheet]);
    assert.equal(marker.removed, true);

    const importMaps = (document.head as unknown as FakeParent).children.filter(
      (child) => (child as unknown as { type: string }).type === 'importmap',
    );
    assert.equal(importMaps.length, 1);
  });

  test('keeps a successful Module prefix and retries only the rejected suffix', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const dependencySheet = {} as CSSStyleSheet;
    const componentSheet = {} as CSSStyleSheet;
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        dependency: { kind: 'module', specifier: 'dependency', css: '.dependency{}' },
        component: { kind: 'module', specifier: 'component', css: '.component{}' },
      },
      closures: { component: ['dependency', 'component'] },
    }, document);
    const loaded: string[] = [];
    let componentAttempts = 0;
    setCssModuleLoaderForTests((specifier) => {
      loaded.push(specifier);
      if (specifier === 'dependency') {
        return Promise.resolve({ default: dependencySheet });
      }
      componentAttempts++;
      return componentAttempts === 1
        ? Promise.reject(new Error('component failed'))
        : Promise.resolve({ default: componentSheet });
    });

    const failedInstall = installComponentStyles('component', root);
    assert.ok(failedInstall);
    await assert.rejects(failedInstall);
    assert.deepEqual(root.adoptedStyleSheets, [dependencySheet]);

    const retry = installComponentStyles('component', root);
    assert.ok(retry);
    await retry;
    setCssModuleLoaderForTests();

    assert.deepEqual(loaded, ['dependency', 'component', 'component']);
    assert.deepEqual(root.adoptedStyleSheets, [dependencySheet, componentSheet]);
  });

  test('adopts concurrent closures in reserved order when a descendant resolves first', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parentSheet = {} as CSSStyleSheet;
    const childSheet = {} as CSSStyleSheet;
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        parent: { kind: 'module', specifier: 'parent', css: '.parent{}' },
        child: { kind: 'module', specifier: 'child', css: '.child{}' },
      },
      closures: { parent: ['parent', 'child'], child: ['child'] },
    }, document);
    let releaseParent: (() => void) | undefined;
    const parentGate = new Promise<void>((resolve) => {
      releaseParent = resolve;
    });
    setCssModuleLoaderForTests((specifier) =>
      specifier === 'parent'
        ? parentGate.then(() => ({ default: parentSheet }))
        : Promise.resolve({ default: childSheet }));

    // The parent reserves both slots first, then the child closure resolves
    // ahead of it.
    const parentInstall = installComponentStyles('parent', root);
    const childInstall = installComponentStyles('child', root);
    await childInstall;
    releaseParent?.();
    await parentInstall;
    setCssModuleLoaderForTests();

    assert.deepEqual(root.adoptedStyleSheets, [parentSheet, childSheet]);
  });

  test('releases adopted Module fallback markers', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const sheet = {} as CSSStyleSheet;
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'component');
    marker.setAttribute('data-webui-strategy', 'module');
    parent.appendNested(marker);
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: { component: { kind: 'module', specifier: 'component', css: '.component{}' } },
      closures: { component: ['component'] },
    }, document);
    setCssModuleLoaderForTests(() => Promise.resolve({ default: sheet }));

    await installComponentStyles('component', root);
    setCssModuleLoaderForTests();

    assert.equal(marker.removed, true);
    assert.equal(marker.parent, undefined, 'adopted marker must not stay reachable');
    assert.deepEqual(root.adoptedStyleSheets, [sheet]);
  });

  test('loads and adopts Module resources in closure order', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        dependency: { kind: 'module', specifier: 'dependency', css: '.dependency{}' },
        component: { kind: 'module', specifier: 'component', css: '.component{}' },
      },
      closures: { component: ['dependency', 'component'] },
    }, document);
    const loaded: string[] = [];
    setCssModuleLoaderForTests((specifier) => {
      loaded.push(specifier);
      return Promise.resolve({ default: {} as CSSStyleSheet });
    });

    await installComponentStyles('component', root);
    setCssModuleLoaderForTests();

    assert.deepEqual(loaded, ['dependency', 'component']);
    assert.equal(root.adoptedStyleSheets.length, 2);
  });

  test('starts Module loads concurrently, dedupes pending loads, and adopts once in closure order', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const dependencySheet = {} as CSSStyleSheet;
    const componentSheet = {} as CSSStyleSheet;
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        dependency: { kind: 'module', specifier: 'dependency', css: '.dependency{}' },
        component: { kind: 'module', specifier: 'component', css: '.component{}' },
      },
      closures: { component: ['dependency', 'component'] },
    }, document);

    let adopted: CSSStyleSheet[] = [];
    let assignments = 0;
    Object.defineProperty(root, 'adoptedStyleSheets', {
      get: () => adopted,
      set: (value: CSSStyleSheet[]) => {
        assignments++;
        adopted = value;
      },
      configurable: true,
    });
    const loaded: string[] = [];
    const resolvers = new Map<
      string,
      (module: { default: CSSStyleSheet }) => void
    >();
    setCssModuleLoaderForTests((specifier) => {
      loaded.push(specifier);
      return new Promise(resolve => {
        resolvers.set(specifier, resolve);
      });
    });

    const firstInstall = installComponentStyles('component', root);
    const duplicateInstall = installComponentStyles('component', root);
    assert.ok(firstInstall);
    assert.ok(duplicateInstall);
    assert.deepEqual(loaded, ['dependency', 'component']);

    const resolveComponent = resolvers.get('component');
    const resolveDependency = resolvers.get('dependency');
    assert.ok(resolveComponent);
    assert.ok(resolveDependency);
    resolveComponent({ default: componentSheet });
    await Promise.resolve();
    assert.deepEqual(adopted, []);
    resolveDependency({ default: dependencySheet });

    await Promise.all([firstInstall, duplicateInstall]);
    setCssModuleLoaderForTests();

    assert.deepEqual(adopted, [dependencySheet, componentSheet]);
    assert.equal(assignments, 1);
    assert.equal(installComponentStyles('component', root), undefined);
  });

  test('shares one Module load and import map across roots in a Document', async () => {
    const document = fakeDocument();
    const firstRoot = fakeShadow(document);
    const secondRoot = fakeShadow(document);
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        first: { kind: 'module', specifier: 'shared-specifier', css: 'body{}' },
        second: { kind: 'module', specifier: 'shared-specifier', css: 'body{}' },
      },
      closures: { first: ['first'], second: ['second'] },
    }, document);
    const sheet = {} as CSSStyleSheet;
    let loads = 0;
    setCssModuleLoaderForTests(() => {
      loads++;
      return Promise.resolve({ default: sheet });
    });

    try {
      await Promise.all([
        installComponentStyles('first', firstRoot),
        installComponentStyles('second', secondRoot),
      ]);
      const laterRoot = fakeShadow(document);
      await installComponentStyles('second', laterRoot);
      assert.equal(loads, 1);
      for (const root of [firstRoot, secondRoot, laterRoot]) {
        assert.deepEqual(root.adoptedStyleSheets, [sheet]);
      }
    } finally {
      setCssModuleLoaderForTests();
    }

    const importMaps = (document.head as unknown as FakeParent).children.filter(
      (child) => (child as unknown as { type: string }).type === 'importmap',
    );
    assert.equal(importMaps.length, 1);
    assert.equal(
      (importMaps[0] as unknown as { textContent: string }).textContent,
      '{"imports":{"shared-specifier":"data:text/css,body%7B%7D"}}',
    );
  });

  test('applies the owning Document nonce to the module import map', async () => {
    const document = fakeDocument('document-nonce');
    const root = fakeShadow(document);
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        themed: { kind: 'module', specifier: 'themed-specifier', css: '.themed{}' },
      },
      closures: { root: ['themed'] },
    }, document);
    setCssModuleLoaderForTests(() => Promise.resolve({ default: {} as CSSStyleSheet }));

    await installComponentStyles('root', root);
    setCssModuleLoaderForTests();

    const importMap = (document.head as unknown as FakeParent).children.find(
      (child) => (child as unknown as { type: string }).type === 'importmap',
    );
    assert.equal((importMap as unknown as { nonce: string } | undefined)?.nonce, 'document-nonce');
  });

  test('does not redefine module specifiers already seeded by the SSR bootstrap', async () => {
    const document = fakeDocument();
    (document as unknown as { defaultView: { __webui: { styles: string[] } } }).defaultView = {
      __webui: { styles: ['seeded-specifier'] },
    };
    const root = fakeShadow(document);
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: {
        seeded: { kind: 'module', specifier: 'seeded-specifier', css: 'body{}' },
      },
      closures: { root: ['seeded'] },
    }, document);
    setCssModuleLoaderForTests(() => Promise.resolve({ default: {} as CSSStyleSheet }));

    await installComponentStyles('root', root);
    setCssModuleLoaderForTests();

    const importMaps = (document.head as unknown as FakeParent).children.filter(
      (child) => (child as unknown as { type: string }).type === 'importmap',
    );
    assert.equal(importMaps.length, 0);
  });

  test('remembers every closure completed in one target', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    registerComponentStyles(styles({ first: ['first'], second: ['second'] }), document);

    await installComponentStyles('first', root);
    await installComponentStyles('second', root);
    (root as unknown as FakeParent).children[0].remove();
    await installComponentStyles('first', root);
    await installComponentStyles('second', root);

    assert.deepEqual(
      (root as unknown as FakeParent).children.map(child =>
        child.getAttribute('data-webui-resource')
      ),
      ['second'],
      'completed closures must not reinstall a resource removed afterward',
    );
  });
});

describe('shared component link sheets', () => {
  const BASE = 'https://example.test/app/';
  type GlobalName = 'CSSStyleSheet' | 'ShadowRoot' | 'document';

  /** A `<link>` whose sheet is readable only while connected and enabled. */
  class FakeLink {
    readonly localName = 'link';
    rel = '';
    type = '';
    disabled = false;
    relListReads = 0;
    parent?: FakeParent;
    private resolvedHref = '';
    private readonly attributes = new Map<string, string>();

    constructor(private readonly owner: { readonly baseURI: string }) {}

    get href(): string {
      return this.resolvedHref;
    }

    set href(value: string) {
      // Like a native link, resolve against the owner's current base URL.
      this.resolvedHref = new URL(value, this.owner.baseURI).href;
      this.attributes.set('href', value);
    }

    get relList(): { contains(token: string): boolean } {
      this.relListReads++;
      return { contains: token => this.rel.split(' ').includes(token) };
    }

    get sheet(): { cssRules: Array<{ cssText: string; type: number }> } | null {
      if (this.disabled || !this.parent) return null;
      return { cssRules: [{ cssText: '.card { color: red; }', type: 1 }] };
    }

    setAttribute(name: string, value: string): void {
      this.attributes.set(name, value);
    }

    getAttribute(name: string): string | null {
      return this.attributes.get(name) ?? null;
    }

    hasAttribute(name: string): boolean {
      return this.attributes.has(name);
    }

    remove(): void {
      this.parent?.detach(this as unknown as FakeElement);
    }
  }

  class FakeConstructedSheet {
    cssText = '';

    replaceSync(cssText: string): void {
      this.cssText = cssText;
    }
  }

  class FakeShadowRoot {}

  function linkDocument(): Document {
    const document = fakeDocument();
    Object.assign(document, {
      baseURI: BASE,
      createElement: (name: string) =>
        name === 'link' ? new FakeLink(document) : new FakeElement(name),
    });
    return document;
  }

  function linkStyles(href = '/card.css'): ComponentStyles {
    return {
      version: 1,
      strategy: 'link',
      resources: { card: { kind: 'link', href } },
      closures: { card: ['card'] },
    };
  }

  /** One unredirected, non-service-worker native load inside every mount window. */
  const AUTHORIZED_LOAD = {
    initiatorType: 'link',
    redirectEnd: 0,
    redirectStart: 0,
    responseStatus: 200,
    startTime: Number.MAX_SAFE_INTEGER,
    workerStart: 0,
  };
  let timingLookups = 0;

  function withBrowserGlobals(run: () => void, load: object = AUTHORIZED_LOAD): void {
    const previous = new Map<GlobalName, PropertyDescriptor | undefined>();
    const define = (name: GlobalName, value: unknown): void => {
      previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
      Object.defineProperty(globalThis, name, { configurable: true, value, writable: true });
    };
    Object.defineProperty(FakeShadowRoot.prototype, 'adoptedStyleSheets', {
      configurable: true,
      value: [],
      writable: true,
    });
    define('CSSStyleSheet', FakeConstructedSheet);
    define('ShadowRoot', FakeShadowRoot);
    define('document', {
      baseURI: BASE,
      head: {},
      createElement() {
        throw new Error('a promoted or native-loaded root must not install a guard');
      },
    });
    timingLookups = 0;
    Object.defineProperty(performance, 'getEntriesByName', {
      configurable: true,
      value: () => {
        timingLookups += 1;
        return [load];
      },
    });
    try {
      run();
    } finally {
      Reflect.deleteProperty(performance, 'getEntriesByName');
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    }
  }

  function links(root: ShadowRoot): FakeLink[] {
    return (root as unknown as FakeParent).children as unknown as FakeLink[];
  }

  test('keeps the first root native and shares one promoted sheet after it', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;

      const first = fakeShadow(document);
      installComponentStyles('card', first, host);
      assert.equal(links(first).length, 1);
      assert.equal(links(first)[0].disabled, false);
      assert.deepEqual(first.adoptedStyleSheets, []);

      const second = fakeShadow(document);
      const third = fakeShadow(document);
      installComponentStyles('card', second, host);
      installComponentStyles('card', third, host);
      assert.equal(links(second).length, 0, 'later roots need no link of their own');
      assert.equal(links(third).length, 0);
      assert.equal(second.adoptedStyleSheets.length, 1);
      assert.equal(third.adoptedStyleSheets[0], second.adoptedStyleSheets[0]);
      assert.equal(
        (second.adoptedStyleSheets[0] as unknown as FakeConstructedSheet).cssText,
        '.card { color: red; }',
      );
      assert.equal(links(first)[0].disabled, false, 'a visible root is never switched');
    });
  });

  test('promotes from a later root after the first root is removed', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;
      const first = fakeShadow(document);
      installComponentStyles('card', first, host);
      links(first)[0].remove();

      const second = fakeShadow(document);
      installComponentStyles('card', second, host);
      assert.equal(links(second).length, 1);
      assert.equal(links(second)[0].disabled, true);
      assert.equal(second.adoptedStyleSheets.length, 1);

      const third = fakeShadow(document);
      installComponentStyles('card', third, host);
      assert.equal(links(third).length, 0);
      assert.equal(third.adoptedStyleSheets[0], second.adoptedStyleSheets[0]);
    });
  });

  test('promotes eagerly when the root has other author styles', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;

      const styled = fakeShadow(document);
      installMountedComponentStyles('card', styled, host, COMPONENT_LINKS_EAGER);
      assert.equal(links(styled).length, 1);
      assert.equal(links(styled)[0].disabled, true, 'the first eager root adopts too');
      assert.equal(styled.adoptedStyleSheets.length, 1);

      const plain = fakeShadow(document);
      installComponentStyles('card', plain, host);
      assert.equal(links(plain).length, 0);
      assert.equal(plain.adoptedStyleSheets[0], styled.adoptedStyleSheets[0]);
    });
  });

  test('adopts into a root attached in this mount without reading its sheets', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;
      installComponentStyles('card', fakeShadow(document), host);

      const fresh = fakeShadow(document);
      let reads = 0;
      let assigned: CSSStyleSheet[] = [];
      Object.defineProperty(fresh, 'adoptedStyleSheets', {
        configurable: true,
        get() {
          reads += 1;
          return assigned;
        },
        set(value: CSSStyleSheet[]) {
          assigned = value;
        },
      });
      installMountedComponentStyles('card', fresh, host, COMPONENT_ROOT_FRESH);
      assert.equal(reads, 0, 'a read would materialize a per-root wrapper');
      assert.equal(assigned.length, 1);
      assert.equal(links(fresh).length, 0);
    });
  });

  test('keeps sheets a root already adopted', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;
      installComponentStyles('card', fakeShadow(document), host);

      const root = fakeShadow(document);
      const author = new FakeConstructedSheet() as unknown as CSSStyleSheet;
      root.adoptedStyleSheets = [author];
      installComponentStyles('card', root, host);
      assert.equal(root.adoptedStyleSheets.length, 2);
      assert.equal(root.adoptedStyleSheets[1], author);
    });
  });

  test('checks resource timing once for a response that cannot be promoted', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;
      const roots = [fakeShadow(document), fakeShadow(document), fakeShadow(document)];
      for (const root of roots) installComponentStyles('card', root, host);

      assert.equal(timingLookups, 1);
      for (const root of roots) {
        assert.equal(links(root).length, 1);
        assert.equal(links(root)[0].disabled, false);
        assert.deepEqual(root.adoptedStyleSheets, []);
      }
    }, { ...AUTHORIZED_LOAD, redirectEnd: 2, redirectStart: 1 });
  });

  test('a fresh root keeps its loaded native Link without checking promotion again', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      const first = fakeShadow(document);
      const fresh = fakeShadow(document);
      Object.defineProperty(fresh, 'firstChild', { get: () => null });
      registerComponentStyles(linkStyles(), document);
      const host = {} as HTMLElement;

      installComponentStyles('card', first, host);
      installMountedComponentStyles('card', fresh, host, COMPONENT_ROOT_FRESH);
      const [link] = links(fresh);
      assert.equal(timingLookups, 1);
      assert.equal(link.relListReads, 0, 'a loaded native-only link needs no load check');
      assert.equal(link.disabled, false);
      assert.equal(link.getAttribute('data-webui-resource'), 'card');
      assert.deepEqual(fresh.adoptedStyleSheets, []);
      assert.equal(installComponentStyles('card', fresh, host), undefined);
      assert.equal(links(fresh).length, 1);
    }, { ...AUTHORIZED_LOAD, redirectEnd: 2, redirectStart: 1 });
  });

  test('re-resolves catalog hrefs when the Document base URL changes', () => {
    withBrowserGlobals(() => {
      const document = linkDocument();
      registerComponentStyles(linkStyles('card.css'), document);
      const host = {} as HTMLElement;
      installComponentStyles('card', fakeShadow(document), host);
      const shared = fakeShadow(document);
      installComponentStyles('card', shared, host);
      assert.equal(links(shared).length, 0);

      (document as { baseURI: string }).baseURI = 'https://example.test/other/';
      const moved = fakeShadow(document);
      installComponentStyles('card', moved, host);
      assert.equal(links(moved).length, 1, 'a different stylesheet URL is a first use');
      assert.equal(links(moved)[0].href, 'https://example.test/other/card.css');
      assert.deepEqual(moved.adoptedStyleSheets, []);
    });
  });

  test('shares promoted sheets only within one Document', () => {
    withBrowserGlobals(() => {
      const host = {} as HTMLElement;
      const document = linkDocument();
      registerComponentStyles(linkStyles(), document);
      installComponentStyles('card', fakeShadow(document), host);
      installComponentStyles('card', fakeShadow(document), host);

      const other = linkDocument();
      registerComponentStyles(linkStyles(), other);
      const first = fakeShadow(other);
      installComponentStyles('card', first, host);
      assert.equal(links(first).length, 1);
      assert.deepEqual(first.adoptedStyleSheets, []);
    });
  });

  test('matches promotion to the effective asset base of a new native link', () => {
    withBrowserGlobals(() => {
      const owner = linkDocument();
      const runtime = { assetBase: BASE };
      Object.defineProperty(owner, 'defaultView', { value: { __webui: runtime } });
      registerComponentStyles(linkStyles('card.css'), owner);
      const host = {} as HTMLElement;
      const mount = () => {
        const root = fakeShadow(owner);
        installComponentStyles('card', root, host);
        return root;
      };

      mount();
      const original = mount().adoptedStyleSheets[0];
      assert.ok(original);

      runtime.assetBase = 'https://example.test/other-assets/';
      const moved = mount();
      assert.equal(links(moved)[0]?.href, `${runtime.assetBase}card.css`);
      assert.deepEqual(moved.adoptedStyleSheets, []);
      const shared = mount();
      assert.equal(links(shared).length, 0);
      assert.equal(shared.adoptedStyleSheets.length, 1);
      assert.notEqual(shared.adoptedStyleSheets[0], original);
    });
  });

  test('notifies link guard hooks without Promises for unsettled fresh native-only links and ignores settled links', () => {
    const previous = new Map<GlobalName | 'window', PropertyDescriptor | undefined>();
    const define = (name: GlobalName | 'window', value: unknown): void => {
      previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
      Object.defineProperty(globalThis, name, { configurable: true, value, writable: true });
    };
    Object.defineProperty(FakeShadowRoot.prototype, 'adoptedStyleSheets', {
      configurable: true,
      value: [],
      writable: true,
    });
    const guards: Array<{ removed: boolean }> = [];
    const events: string[] = [];
    define('CSSStyleSheet', FakeConstructedSheet);
    define('ShadowRoot', FakeShadowRoot);
    define('window', {});
    define('document', {
      baseURI: BASE,
      head: {},
      createElement() {
        const style = {
          nonce: '',
          textContent: '',
          removed: false,
          sheet: { cssRules: [{}] },
          remove() { this.removed = true; },
        };
        guards.push(style);
        return style;
      },
    });
    Object.defineProperty(performance, 'getEntriesByName', {
      configurable: true,
      value: () => [{ ...AUTHORIZED_LOAD, redirectStart: 1, redirectEnd: 2 }],
    });
    setLinkGuardHook((_host, state, error) => {
      if (!state) events.push('start');
      else events.push(error ? `err:${state > 1}` : `end:${state > 1}`);
    });

    try {
      const owner = linkDocument();
      let nextLoaded = true;
      Object.assign(owner, {
        createElement(name: string) {
          if (name !== 'link') return new FakeElement(name);
          const link = new FakeLink(owner) as FakeLink & {
            _loaded: boolean;
            _listeners: Map<string, Set<EventListener>>;
            addEventListener(type: string, listener: EventListener): void;
            removeEventListener(type: string, listener: EventListener): void;
            dispatch(type: 'load' | 'error'): void;
          };
          link._loaded = nextLoaded;
          link._listeners = new Map();
          Object.defineProperty(link, 'sheet', {
            get() { return this._loaded && !this.disabled && this.parent ? { cssRules: [] } : null; },
          });
          link.addEventListener = (type, listener) => {
            let set = link._listeners.get(type);
            if (!set) link._listeners.set(type, set = new Set());
            set.add(listener);
          };
          link.removeEventListener = (type, listener) => {
            link._listeners.get(type)?.delete(listener);
          };
          link.dispatch = (type) => {
            if (type === 'load') link._loaded = true;
            for (const listener of [...(link._listeners.get(type) ?? [])]) listener({ type } as Event);
          };
          return link;
        },
      });
      registerComponentStyles(linkStyles(), owner);
      const host = { localName: 'card' } as HTMLElement;

      assert.equal(installComponentStyles('card', fakeShadow(owner), host), undefined);
      assert.deepEqual(events, []);

      const settledFresh = fakeShadow(owner);
      Object.defineProperty(settledFresh, 'firstChild', { get: () => null });
      assert.equal(installMountedComponentStyles('card', settledFresh, host, COMPONENT_ROOT_FRESH), undefined);
      assert.deepEqual(events, []);

      nextLoaded = false;
      const pendingFresh = fakeShadow(owner);
      Object.defineProperty(pendingFresh, 'firstChild', { get: () => null });
      (pendingFresh as unknown as { prepend(node: unknown): void }).prepend = () => {};
      assert.equal(installMountedComponentStyles('card', pendingFresh, host, COMPONENT_ROOT_FRESH), undefined);
      assert.equal(guards.length, 1);
      assert.equal(guards[0].removed, false);
      assert.deepEqual(events, ['start']);
      const pendingLink = links(pendingFresh)[0] as unknown as { dispatch(type: 'load'): void };
      pendingLink.dispatch('load');
      assert.equal(guards[0].removed, true);
      assert.deepEqual(events, ['start', 'end:true']);
    } finally {
      setLinkGuardHook();
      Reflect.deleteProperty(performance, 'getEntriesByName');
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    }
  });
});
describe('route style readiness and reconciliation', () => {
  test('nested route descendant styles are tracked as route-owned (not permanent)', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    (globalThis as { document?: Document }).document = document;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          a: { kind: 'link', href: '/a.css' },
          nested: { kind: 'link', href: '/nested.css' },
          b: { kind: 'link', href: '/b.css' },
        },
        closures: {
          routeA: ['a'],
          nested: ['nested'],
          routeB: ['b'],
        },
      }, document);

      const prepareA = prepareRouteStyles(['routeA'], { timeoutMs: 1000 });
      const head = document.head as unknown as FakeParent;
      const aLink = head.children[0] as unknown as FakeElement;
      aLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      aLink.dispatchEvent(new Event('load'));
      assert.equal(await prepareA, true);
      activateRouteStyles(['routeA']);

      const routeA = { localName: 'webui-route' } as unknown as HTMLElement;
      const pageA = { localName: 'page-a', parentElement: routeA } as unknown as HTMLElement;
      const nestedHost = { localName: 'nested-child', parentElement: pageA } as unknown as HTMLElement;

      installComponentStyles('nested', document, nestedHost);
      const nestedLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'nested') as unknown as FakeElement;
      assert.ok(nestedLink, 'nested descendant style should be installed');
      nestedLink.sheet = { disabled: false } as unknown as CSSStyleSheet;

      const prepareB = prepareRouteStyles(['routeB'], { timeoutMs: 1000 });
      const bLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'b') as unknown as FakeElement;
      assert.ok(bLink);
      bLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      bLink.dispatchEvent(new Event('load'));
      assert.equal(await prepareB, true);

      activateRouteStyles(['routeB']);

      assert.equal((nestedLink.sheet as unknown as { disabled: boolean }).disabled, true,
        'nested route-descendant stylesheet must not leak as permanent after route exit');
      assert.equal((aLink.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal((bLink.sheet as unknown as { disabled: boolean }).disabled, false);
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
    }
  });

  test('disconnected route hosts are pruned without a later mount or activation', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    const prevWindow = (globalThis as { window?: Window & typeof globalThis }).window;
    (globalThis as { document?: Document }).document = document;
    (globalThis as { window?: Window & typeof globalThis }).window = { document } as unknown as Window & typeof globalThis;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          a: { kind: 'link', href: '/a.css' },
          lazy: { kind: 'link', href: '/lazy.css' },
        },
        closures: { routeA: ['a'], lazy: ['lazy'] },
      }, document);

      const head = document.head as unknown as FakeParent;
      const prepareA = prepareRouteStyles(['routeA'], { timeoutMs: 10 });
      const aLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'a') as unknown as FakeElement;
      aLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      aLink.dispatchEvent(new Event('load'));
      assert.equal(await prepareA, true);
      activateRouteStyles(['routeA']);

      const routeA = { localName: 'webui-route', isConnected: true } as unknown as HTMLElement;
      const pageA = { localName: 'page-a', parentElement: routeA, isConnected: true } as unknown as HTMLElement;
      const lazyHost = { localName: 'lazy-comp', parentElement: pageA, isConnected: true } as unknown as HTMLElement;
      installComponentStyles('lazy', document, lazyHost);
      const lazyLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'lazy') as unknown as FakeElement;
      assert.ok(lazyLink);
      lazyLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      activateRouteStyles(['routeA']);
      assert.equal((lazyLink.sheet as unknown as { disabled: boolean }).disabled, false);

      (lazyHost as unknown as { isConnected: boolean }).isConnected = false;
      // No further route activation/mount/style install; deferred prune should run.
      await Promise.resolve();
      await Promise.resolve();
      assert.equal((lazyLink.sheet as unknown as { disabled: boolean }).disabled, true,
        'disconnected host should not keep route-only stylesheet enabled');
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
      if (prevWindow === undefined) delete (globalThis as { window?: Window & typeof globalThis }).window;
      else (globalThis as { window?: Window & typeof globalThis }).window = prevWindow;
    }
  });

  test('route mount recording keeps connected lazy hosts across owner changes and prunes disconnected hosts', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    const prevWindow = (globalThis as { window?: Window & typeof globalThis }).window;
    (globalThis as { document?: Document }).document = document;
    (globalThis as { window?: Window & typeof globalThis }).window = { document } as unknown as Window & typeof globalThis;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          a: { kind: 'link', href: '/a.css' },
          lazy: { kind: 'link', href: '/lazy.css' },
          b: { kind: 'link', href: '/b.css' },
        },
        closures: { routeA: ['a'], lazy: ['lazy'], routeB: ['b'] },
      }, document);

      const head = document.head as unknown as FakeParent;
      const prepareA = prepareRouteStyles(['routeA'], { timeoutMs: 10 });
      const aLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'a') as unknown as FakeElement;
      aLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      aLink.dispatchEvent(new Event('load'));
      assert.equal(await prepareA, true);
      activateRouteStyles(['routeA']);

      const routeA = { localName: 'webui-route', isConnected: true } as unknown as HTMLElement;
      const pageA = { localName: 'page-a', parentElement: routeA, isConnected: true } as unknown as HTMLElement;
      const lazyHost = { localName: 'lazy-comp', parentElement: pageA, isConnected: true } as unknown as HTMLElement;
      installComponentStyles('lazy', document, lazyHost);
      const lazyLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'lazy') as unknown as FakeElement;
      assert.ok(lazyLink);
      lazyLink.sheet = { disabled: false } as unknown as CSSStyleSheet;

      // Keep-alive: connected host survives route owner change.
      activateRouteStyles(['routeB']);
      const bLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'b') as unknown as FakeElement;
      if (bLink) {
        bLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
        bLink.dispatchEvent(new Event('load'));
      }
      assert.equal((lazyLink.sheet as unknown as { disabled: boolean }).disabled, false,
        'connected keep-alive lazy host styles should survive owner change');

      // Disconnected host is pruned.
      (lazyHost as unknown as { isConnected: boolean }).isConnected = false;
      activateRouteStyles(['routeA']);
      assert.equal((lazyLink.sheet as unknown as { disabled: boolean }).disabled, true,
        'disconnected lazy host styles should be prunable after route reconciliation');
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
      if (prevWindow === undefined) delete (globalThis as { window?: Window & typeof globalThis }).window;
      else (globalThis as { window?: Window & typeof globalThis }).window = prevWindow;
    }
  });

  test('prepares route links as non-applying media and activates shared A->B->C links by resource ID', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    (globalThis as { document?: Document }).document = document;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          a: { kind: 'link', href: '/a.css' },
          b: { kind: 'link', href: '/b.css' },
          c: { kind: 'link', href: '/c.css' },
          shared: { kind: 'link', href: '/shared.css' },
        },
        closures: {
          routeA: ['a', 'shared'],
          routeB: ['b'],
          routeC: ['c', 'shared'],
        },
      }, document);

      const prepareA = prepareRouteStyles(['routeA'], { timeoutMs: 1000 });
      const head = document.head as unknown as FakeParent;
      assert.deepEqual(head.children.map(link => link.getAttribute('data-webui-resource')), ['a', 'shared']);
      assert.deepEqual(head.children.map(link => link.getAttribute('media')), ['not all', 'not all']);
      assert.deepEqual(head.children.map(link => (link as unknown as FakeElement).media), ['not all', 'not all']);

      for (const child of head.children) {
        child.sheet = { disabled: false } as unknown as CSSStyleSheet;
        child.dispatchEvent(new Event('load'));
      }
      assert.equal(await prepareA, true);

      activateRouteStyles(['routeA']);
      assert.deepEqual(head.children.map(link => link.getAttribute('media')), ['all', 'all']);
      assert.deepEqual(head.children.map(link => ((link.sheet as unknown as { disabled: boolean }).disabled)), [false, false]);

      const prepareB = prepareRouteStyles(['routeB'], { timeoutMs: 1000 });
      // shared/a already exist and are settled; b is new.
      assert.deepEqual(head.children.map(link => link.getAttribute('data-webui-resource')), ['a', 'shared', 'b']);
      const bLink = head.children[2] as unknown as FakeElement;
      assert.equal(bLink.getAttribute('media'), 'not all');
      bLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      bLink.dispatchEvent(new Event('load'));
      assert.equal(await prepareB, true);

      activateRouteStyles(['routeB']);
      const [aLink, sharedLink, bLinkActive] = head.children as unknown as FakeElement[];
      assert.equal((aLink.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal((sharedLink.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal((bLinkActive.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal(aLink.disabled, false);
      assert.equal(sharedLink.disabled, false);
      assert.equal(bLinkActive.disabled, false);
      assert.equal(aLink.getAttribute('media'), 'all');
      assert.equal(bLinkActive.getAttribute('media'), 'all');

      const prepareC = prepareRouteStyles(['routeC'], { timeoutMs: 1000 });
      const cLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'c') as unknown as FakeElement;
      assert.ok(cLink);
      assert.equal(head.children.length, 4);
      assert.equal(cLink.getAttribute('media'), 'not all');
      cLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      cLink.dispatchEvent(new Event('load'));
      assert.equal(await prepareC, true);

      activateRouteStyles(['routeC']);
      const aAfterC = head.children.find(child => child.getAttribute('data-webui-resource') === 'a') as unknown as FakeElement;
      const sharedAfterC = head.children.find(child => child.getAttribute('data-webui-resource') === 'shared') as unknown as FakeElement;
      const bAfterC = head.children.find(child => child.getAttribute('data-webui-resource') === 'b') as unknown as FakeElement;
      const cAfterC = head.children.find(child => child.getAttribute('data-webui-resource') === 'c') as unknown as FakeElement;
      assert.equal((sharedAfterC.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal((cAfterC.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal((aAfterC.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal((bAfterC.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal(sharedAfterC.disabled, false);
      assert.equal(cAfterC.disabled, false);
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
    }
  });

  test('warm revisit reuses existing links without reinsertion or load waits', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    (globalThis as { document?: Document }).document = document;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          shell: { kind: 'link', href: '/shell.css' },
          a: { kind: 'link', href: '/a.css' },
          b: { kind: 'link', href: '/b.css' },
        },
        closures: { shell: ['shell'], routeA: ['a'], routeB: ['b'] },
      }, document);

      const initialA = prepareRouteStyles(['shell', 'routeA'], { timeoutMs: 1000 });
      const head = document.head as unknown as FakeParent;
      for (const child of head.children) {
        child.sheet = { disabled: false } as unknown as CSSStyleSheet;
        child.dispatchEvent(new Event('load'));
      }
      assert.equal(await initialA, true);
      activateRouteStyles(['shell', 'routeA']);

      const initialB = prepareRouteStyles(['shell', 'routeB'], { timeoutMs: 1000 });
      const bLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'b') as unknown as FakeElement;
      bLink.sheet = { disabled: false } as unknown as CSSStyleSheet;
      bLink.dispatchEvent(new Event('load'));
      assert.equal(await initialB, true);
      activateRouteStyles(['shell', 'routeB']);

      const beforeRevisit = [...head.children] as unknown as FakeElement[];
      const prepareBack = prepareRouteStyles(['shell', 'routeA'], { timeoutMs: 0 });
      assert.equal(await prepareBack, true); // no load waits; settled links
      activateRouteStyles(['shell', 'routeA']);

      assert.deepEqual(head.children, beforeRevisit);
      const shell = beforeRevisit.find(link => link.getAttribute('data-webui-resource') === 'shell') as FakeElement;
      const a = beforeRevisit.find(link => link.getAttribute('data-webui-resource') === 'a') as FakeElement;
      const b = beforeRevisit.find(link => link.getAttribute('data-webui-resource') === 'b') as FakeElement;
      assert.equal((shell.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal((a.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal((b.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal(shell.disabled, false);
      assert.equal(a.disabled, false);
      assert.equal(b.disabled, false);
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
    }
  });

  test('recognizes pre-attached non-applying route links without duplicating them', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    (globalThis as { document?: Document }).document = document;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          route: { kind: 'link', href: '/route.css' },
        },
        closures: { route: ['route'] },
      }, document);

      const existing = new FakeElement('link');
      existing.setAttribute('data-webui-resource', 'route');
      existing.setAttribute('data-webui-strategy', 'link');
      existing.setAttribute('rel', 'stylesheet');
      existing.setAttribute('href', '/route.css');
      existing.setAttribute('media', 'not all');
      existing.media = 'not all';
      (document.head as unknown as FakeParent).appendChild(existing);

      const prepare = prepareRouteStyles(['route'], { timeoutMs: 1000 });
      const head = document.head as unknown as FakeParent;
      assert.equal(head.children.length, 1);
      existing.sheet = { disabled: false } as unknown as CSSStyleSheet;
      existing.dispatchEvent(new Event('load'));
      assert.equal(await prepare, true);
      activateRouteStyles(['route']);
      assert.equal(head.children.length, 1);
      assert.equal(existing.getAttribute('media'), 'all');
      assert.equal((existing.sheet as unknown as { disabled: boolean }).disabled, false);
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
    }
  });

  test('aborted, errored, or timed-out route style preparation does not deadlock', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    (globalThis as { document?: Document }).document = document;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          slow: { kind: 'link', href: '/slow.css' },
          broken: { kind: 'link', href: '/broken.css' },
        },
        closures: { slow: ['slow'], broken: ['broken'] },
      }, document);

      const controller = new AbortController();
      const aborted = prepareRouteStyles(['slow'], { signal: controller.signal, timeoutMs: 1000 });
      controller.abort();
      assert.equal(await aborted, false);

      const timedOut = prepareRouteStyles(['slow'], { timeoutMs: 5 });
      assert.equal(await timedOut, true);

      const errored = prepareRouteStyles(['broken'], { timeoutMs: 1000 });
      const head = document.head as unknown as FakeParent;
      const brokenLink = head.children.find(child => child.getAttribute('data-webui-resource') === 'broken') as unknown as FakeElement;
      assert.ok(brokenLink, 'broken link should be preloaded');
      brokenLink.dispatchEvent(new Event('error'));
      assert.equal(await errored, true);
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
    }
  });

  test('reconciles bundle-member overlaps for active route requirements', async () => {
    const document = fakeDocument();
    const prevDocument = (globalThis as { document?: Document }).document;
    (globalThis as { document?: Document }).document = document;
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          bundleAB: { kind: 'link', href: '/bundle-ab.css', members: ['comp-a', 'comp-shared'] },
          bOnly: { kind: 'link', href: '/b-only.css', members: ['comp-b', 'comp-b2'] },
          cOnly: { kind: 'link', href: '/c-only.css', members: ['comp-c', 'comp-c2'] },
        },
        closures: {
          routeA: ['bundleAB'],
          routeB: ['bundleAB', 'bOnly'],
          routeC: ['bundleAB', 'cOnly'],
        },
      }, document);

      const prepareA = prepareRouteStyles(['routeA'], { timeoutMs: 1000 });
      const head = document.head as unknown as FakeParent;
      for (const child of head.children) {
        child.sheet = { disabled: false } as unknown as CSSStyleSheet;
        child.dispatchEvent(new Event('load'));
      }
      await prepareA;
      activateRouteStyles(['routeA']);

      const prepareB = prepareRouteStyles(['routeB'], { timeoutMs: 1000 });
      for (const child of head.children) {
        if (child.sheet == null) {
          child.sheet = { disabled: false } as unknown as CSSStyleSheet;
          child.dispatchEvent(new Event('load'));
        }
      }
      await prepareB;
      activateRouteStyles(['routeB']);

      const bundle = head.children.find(link => link.getAttribute('data-webui-resource') === 'bundleAB') as unknown as FakeElement;
      const bOnly = head.children.find(link => link.getAttribute('data-webui-resource') === 'bOnly') as unknown as FakeElement;
      assert.equal((bundle.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal((bOnly.sheet as unknown as { disabled: boolean }).disabled, false);

      const prepareC = prepareRouteStyles(['routeC'], { timeoutMs: 1000 });
      for (const child of head.children) {
        if (child.sheet == null) {
          child.sheet = { disabled: false } as unknown as CSSStyleSheet;
          child.dispatchEvent(new Event('load'));
        }
      }
      await prepareC;
      activateRouteStyles(['routeC']);

      const cOnly = head.children.find(link => link.getAttribute('data-webui-resource') === 'cOnly') as unknown as FakeElement;
      assert.equal((bundle.sheet as unknown as { disabled: boolean }).disabled, false);
      assert.equal((bOnly.sheet as unknown as { disabled: boolean }).disabled, true);
      assert.equal((cOnly.sheet as unknown as { disabled: boolean }).disabled, false);
    } finally {
      if (prevDocument === undefined) delete (globalThis as { document?: Document }).document;
      else (globalThis as { document?: Document }).document = prevDocument;
    }
  });
});
