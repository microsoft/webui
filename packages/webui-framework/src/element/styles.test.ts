// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import {
  registerComponentStyleCatalog,
  sameComponentStyleResource,
  setInlineStyleHarvester,
} from './style-catalog.js';
import {
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  COMPONENT_LAZY_OWNER,
  activateSharedStyleRuntime,
  documentLinks,
  enableLazyComponentStyles,
  installComponentStyles,
  installMountedComponentStyles,
  installLazyComponentStyles,
  registerComponentStyles,
  type ComponentStyles,
} from './styles.js';
import { installLinkStylesRuntime } from './link-only-styles.js';
import {
  captureInlineStylesBeforeRemove,
  harvestInlineStyles,
  installInlineStylesRuntime,
} from './inline-styles.js';
import { installModuleStylesRuntime, setCssModuleLoaderForTests } from './module-styles.js';
import { setLinkGuardHook } from './link-styles.js';
import { targetStates } from './style-common.js';

installLinkStylesRuntime();
installInlineStylesRuntime();
installModuleStylesRuntime();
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
  readonly nodeType = 1;
  localName: string;
  type = '';
  rel = '';
  href = '';
  nonce = '';
  disabled = false;
  textContent = '';
  removed = false;
  parent?: FakeParent;
  sheet: CSSStyleSheet | null = null;
  private readonly attributes = new Map<string, string>();

  get relList(): { contains(token: string): boolean } {
    return { contains: (token: string) => this.rel.split(/\s+/).includes(token) };
  }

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

  hasAttribute(name: string): boolean {
    return this.attributes.has(name) || (name === 'href' && this.href !== '');
  }

  get parentNode(): FakeParent | undefined {
    return this.parent;
  }

  get nextElementSibling(): FakeElement | null {
    return this.parent?.nextSiblingOf(this) ?? null;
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

  get firstElementChild(): FakeElement | null {
    return this.childElements[0] ?? null;
  }

  nextSiblingOf(child: FakeElement): FakeElement | null {
    const index = this.childElements.indexOf(child);
    return index >= 0 ? this.childElements[index + 1] ?? null : null;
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

  prepend(child: FakeElement): void {
    this.insertBefore(child, this.childElements[0] ?? null);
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
  const head = Object.assign(new FakeParent(), { nodeType: 1, localName: 'head' });
  return {
    nodeType: 9,
    head,
    createElement: (name: string) => new FakeElement(name),
    defaultView: globalNonce ? { __webui: { nonce: globalNonce } } : null,
    querySelector: () => metaNonce ? { content: metaNonce } : null,
    querySelectorAll: () => head.querySelectorAll(),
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
  test('a claimed single-resource Shadow root stays compact until another closure needs it', () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const host = new FakeElement() as unknown as HTMLElement;
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'first');
    parent.appendChild(marker);
    registerComponentStyles(styles({ first: ['first'], next: ['first', 'second'] }), document);
    installMountedComponentStyles('first', root, host, 0);
    installMountedComponentStyles('first', root, host, 0);
    assert.equal(targetStates.get(root), 'first');
    installComponentStyles('next', root);
    installMountedComponentStyles('first', root, host, 0);
    assert.equal(typeof targetStates.get(root), 'object');
    assert.equal(parent.firstElementChild, marker);
    assert.deepEqual(parent.children.map(el => el.getAttribute('data-webui-resource')), ['first', 'second']);
  });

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

  test('stages both sides of a resident route link without looking up a past-end ID', (t) => {
    const doc = fakeDocument();
    const ids = ['before', 'resident', 'after'];
    registerComponentStyles({
      version: 1, strategy: 'link', closures: {},
      resources: Object.fromEntries(ids.map(id => [id, { kind: 'link', href: `/${id}.css` }])),
    }, doc);
    const links = documentLinks(doc);
    links.install(['resident']);
    const lookup = t.mock.method(links.byId, 'get');
    links.install(ids);
    assert.deepEqual((doc.head as unknown as FakeParent).children.map(el => el.getAttribute('data-webui-resource')), ids);
    assert.ok(lookup.mock.calls.every(call => call.arguments[0] !== undefined));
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

  test('preserves SSR fallback markers and retries when Module adoption fails', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const sheet = {} as CSSStyleSheet;
    const marker = new FakeElement('style');
    marker.setAttribute('data-webui-resource', 'component');
    marker.setAttribute('data-webui-strategy', 'module');
    parent.appendNested(marker);
    let adopted: CSSStyleSheet[] = [];
    let shouldFail = true;
    Object.defineProperty(root, 'adoptedStyleSheets', {
      get: () => adopted,
      set: (value: CSSStyleSheet[]) => {
        if (shouldFail) throw new Error('cross-document sheet');
        adopted = value;
      },
      configurable: true,
    });
    registerComponentStyles({
      version: 1,
      strategy: 'module',
      resources: { component: { kind: 'module', specifier: 'component', css: '.component{}' } },
      closures: { component: ['component'] },
    }, document);
    setCssModuleLoaderForTests(() => Promise.resolve({ default: sheet }));

    try {
      await assert.rejects(
        installComponentStyles('component', root)!,
        /cross-document sheet/,
      );
      assert.equal(marker.removed, false, 'SSR fallback marker must stay when adoption fails');
      assert.deepEqual(adopted, []);

      shouldFail = false;
      await installComponentStyles('component', root);
      assert.equal(marker.removed, true, 'retry adopts and removes the SSR fallback marker');
      assert.deepEqual(adopted, [sheet]);
    } finally {
      setCssModuleLoaderForTests();
    }
  });

  test('preserves SSR fallback markers when target lacks adoptedStyleSheets', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    delete (root as unknown as Record<string, unknown>).adoptedStyleSheets;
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

    try {
      await assert.rejects(
        installComponentStyles('component', root)!,
        /Failed to adopt component module stylesheets/,
      );
      assert.equal(marker.removed, false, 'SSR fallback marker must stay when adoptedStyleSheets is absent');
    } finally {
      setCssModuleLoaderForTests();
    }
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

  test('keeps a Module resource in DOM order when a Link/Style resource follows it in the closure', async () => {
    const document = fakeDocument('nonce-1');
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    let moduleLoads = 0;
    setCssModuleLoaderForTests(() => {
      moduleLoads++;
      return Promise.resolve({ default: {} as CSSStyleSheet });
    });
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: {
        'mod-base': { kind: 'module', specifier: 'mod-base', css: '.base { color: red; }' },
        'link-over': { kind: 'link', href: '/over.css' },
      },
      closures: { mixed: ['mod-base', 'link-over'] },
    }, document);

    try {
      await installComponentStyles('mixed', root);
      assert.equal(moduleLoads, 0, 'module before link must stay in DOM order instead of adopting after link');
      assert.deepEqual(root.adoptedStyleSheets, []);
      assert.deepEqual(
        parent.children.map(child => [
          child.localName,
          child.getAttribute('data-webui-resource'),
          child.getAttribute('data-webui-strategy'),
        ]),
        [
          ['style', 'mod-base', 'module'],
          ['link', 'link-over', 'link'],
        ],
      );
      assert.equal(parent.children[0].nonce, 'nonce-1');
      assert.equal(parent.children[0].textContent, '.base { color: red; }');
    } finally {
      setCssModuleLoaderForTests();
    }
  });

  test('preserves SSR Module fallback marker in DOM order when followed by Link/Style', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const modMarker = new FakeElement('style');
    modMarker.setAttribute('data-webui-resource', 'mod-base');
    modMarker.setAttribute('data-webui-strategy', 'module');
    const linkMarker = new FakeElement('link');
    linkMarker.setAttribute('data-webui-resource', 'link-over');
    linkMarker.setAttribute('data-webui-strategy', 'link');
    parent.appendChild(modMarker);
    parent.appendChild(linkMarker);
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: {
        'mod-base': { kind: 'module', specifier: 'mod-base', css: '.base{}' },
        'link-over': { kind: 'link', href: '/over.css' },
      },
      closures: { mixed: ['mod-base', 'link-over'] },
    }, document);

    await installComponentStyles('mixed', root);

    assert.equal(modMarker.removed, false, 'ordered SSR module marker must stay in DOM before link');
    assert.deepEqual(root.adoptedStyleSheets, []);
    assert.deepEqual(parent.children, [modMarker, linkMarker]);
  });

  test('demotes a previously adopted Module sheet to DOM order when a later closure places it before Link', async () => {
    const document = fakeDocument();
    const root = fakeShadow(document);
    const parent = root as unknown as FakeParent;
    const baseSheet = {} as CSSStyleSheet;
    const trailingSheet = {} as CSSStyleSheet;
    setCssModuleLoaderForTests((specifier) => Promise.resolve({
      default: specifier === 'mod-base' ? baseSheet : trailingSheet,
    }));
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: {
        'mod-base': { kind: 'module', specifier: 'mod-base', css: '.base{}' },
        'link-mid': { kind: 'link', href: '/mid.css' },
        'mod-tail': { kind: 'module', specifier: 'mod-tail', css: '.tail{}' },
      },
      closures: {
        first: ['mod-base'],
        second: ['mod-base', 'link-mid', 'mod-tail'],
      },
    }, document);

    try {
      await installComponentStyles('first', root);
      assert.deepEqual(root.adoptedStyleSheets, [baseSheet]);

      await installComponentStyles('second', root);
      assert.deepEqual(
        parent.children.map(child => child.getAttribute('data-webui-resource')),
        ['mod-base', 'link-mid'],
        'mod-base must be demoted into DOM ahead of link-mid',
      );
      assert.deepEqual(
        root.adoptedStyleSheets,
        [trailingSheet],
        'only modules after the last non-module resource remain adopted',
      );
    } finally {
      setCssModuleLoaderForTests();
    }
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

describe('inline style dedup harvesting', () => {
  test('passively harvests css:null during SSR marker claim and strips leftover data-ws-style', () => {
    const doc = fakeDocument();
    const ssrRoot = fakeShadow(doc);
    const styleEl = new FakeElement('style');
    styleEl.setAttribute('data-webui-resource', 'card');
    styleEl.setAttribute('data-webui-strategy', 'style');
    styleEl.setAttribute('data-ws-style', '');
    styleEl.textContent = ':host{color:rgb(1,2,3)}';
    (ssrRoot as unknown as FakeParent).appendNested(styleEl);

    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { card: { kind: 'style', css: null } },
      closures: { card: ['card'] },
    }, doc);

    const host = {} as HTMLElement;
    installMountedComponentStyles('card', ssrRoot, host, 0);
    assert.equal(styleEl.getAttribute('data-ws-style'), null);

    // Dynamic remount resolves CSS without walking the document.
    const dynamicRoot = fakeShadow(doc);
    Object.defineProperty(dynamicRoot, 'firstChild', { get: () => null });
    installMountedComponentStyles('card', dynamicRoot, host, COMPONENT_ROOT_FRESH);
    const children = (dynamicRoot as unknown as FakeParent).children;
    assert.equal(children.length, 1);
    assert.equal(children[0].textContent, ':host{color:rgb(1,2,3)}');
  });

  test('captureInlineStylesBeforeRemove captures unhydrated SSR styles before teardown', () => {
    const doc = fakeDocument();
    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { dormant: { kind: 'style', css: null } },
      closures: { dormant: ['dormant'] },
    }, doc);

    const styleEl = new FakeElement('style');
    styleEl.setAttribute('data-webui-resource', 'dormant');
    styleEl.setAttribute('data-webui-strategy', 'style');
    styleEl.textContent = ':host{padding:8px}';
    const shadow = {
      nodeType: 11,
      host: {},
      firstElementChild: styleEl,
    };
    const branchEl = {
      nodeType: 1,
      localName: 'dormant-card',
      ownerDocument: doc,
      firstElementChild: null,
      nextElementSibling: null,
      shadowRoot: shadow,
      getAttribute: () => null,
    } as unknown as Node;

    captureInlineStylesBeforeRemove([branchEl]);

    const dynamicRoot = fakeShadow(doc);
    Object.defineProperty(dynamicRoot, 'firstChild', { get: () => null });
    installMountedComponentStyles('dormant', dynamicRoot, {} as HTMLElement, COMPONENT_ROOT_FRESH);
    const children = (dynamicRoot as unknown as FakeParent).children;
    assert.equal(children.length, 1);
    assert.equal(children[0].textContent, ':host{padding:8px}');
  });

  test('lazily harvests css:null from document.head on dynamic mount', () => {
    const doc = fakeDocument();
    const headStyle = new FakeElement('style');
    headStyle.setAttribute('data-webui-resource', 'light-card');
    headStyle.setAttribute('data-webui-strategy', 'style');
    headStyle.textContent = '.light{color:navy}';
    (doc.head as unknown as FakeParent).appendChild(headStyle);

    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { 'light-card': { kind: 'style', css: null } },
      closures: { 'light-card': ['light-card'] },
    }, doc);

    const dynamicRoot = fakeShadow(doc);
    Object.defineProperty(dynamicRoot, 'firstChild', { get: () => null });
    installMountedComponentStyles('light-card', dynamicRoot, {} as HTMLElement, COMPONENT_ROOT_FRESH);
    const children = (dynamicRoot as unknown as FakeParent).children;
    assert.equal(children.length, 1);
    assert.equal(children[0].textContent, '.light{color:navy}');
  });
});

describe('inline style CSSStyleSheet promotion', () => {
  function withInlineConstructableSheets(
    run: (counts: { replaceSync: number }) => void,
    onReplace?: (css: string) => void,
  ): void {
    const counts = { replaceSync: 0 };
    class CountingSheet {
      cssText = '';
      replaceSync(css: string): void {
        counts.replaceSync += 1;
        onReplace?.(css);
        this.cssText = css;
      }
    }
    const previous = new Map<string, PropertyDescriptor | undefined>();
    const define = (name: string, value: unknown): void => {
      previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
      Object.defineProperty(globalThis, name, { configurable: true, value, writable: true });
    };
    const fakeShadowCtor = function FakeShadowRootCtor() {};
    Object.defineProperty(fakeShadowCtor.prototype, 'adoptedStyleSheets', {
      configurable: true,
      value: [],
      writable: true,
    });
    define('CSSStyleSheet', CountingSheet);
    define('ShadowRoot', fakeShadowCtor);
    define('document', { adoptedStyleSheets: [] });
    try {
      run(counts);
    } finally {
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    }
  }

  test('promotes css:style once per Document and shares the CSSStyleSheet across dynamic ShadowRoots', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      const host = {} as HTMLElement;
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: { card: { kind: 'style', css: ':host{color:teal}' } },
        closures: { card: ['card'] },
      }, doc);

      const first = fakeShadow(doc);
      Object.defineProperty(first, 'firstChild', { get: () => null });
      installMountedComponentStyles('card', first, host, COMPONENT_ROOT_FRESH);
      assert.equal((first as unknown as FakeParent).children.length, 0);
      assert.equal(first.adoptedStyleSheets.length, 1);
      assert.equal((first.adoptedStyleSheets[0] as unknown as { cssText: string }).cssText, ':host{color:teal}');
      assert.equal(counts.replaceSync, 1);

      const second = fakeShadow(doc);
      Object.defineProperty(second, 'firstChild', { get: () => null });
      installMountedComponentStyles('card', second, host, COMPONENT_ROOT_FRESH);
      assert.equal((second as unknown as FakeParent).children.length, 0);
      assert.equal(second.adoptedStyleSheets.length, 1);
      assert.equal(second.adoptedStyleSheets[0], first.adoptedStyleSheets[0]);
      assert.equal(counts.replaceSync, 1, 'second mount reuses the cached CSSStyleSheet');
    });
  });

  test('harvests css:null from SSR marker and promotes it to a shared CSSStyleSheet for dynamic mounts', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      const host = {} as HTMLElement;
      const ssrRoot = fakeShadow(doc);
      const styleEl = new FakeElement('style');
      styleEl.setAttribute('data-webui-resource', 'card');
      styleEl.setAttribute('data-webui-strategy', 'style');
      styleEl.textContent = ':host{display:grid}';
      (ssrRoot as unknown as FakeParent).appendNested(styleEl);

      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: { card: { kind: 'style', css: null } },
        closures: { card: ['card'] },
      }, doc);

      installMountedComponentStyles('card', ssrRoot, host, 0);
      assert.equal(counts.replaceSync, 0, 'SSR root keeps its SSR <style> without constructing a sheet');

      const dynamic = fakeShadow(doc);
      Object.defineProperty(dynamic, 'firstChild', { get: () => null });
      installMountedComponentStyles('card', dynamic, host, COMPONENT_ROOT_FRESH);
      assert.equal((dynamic as unknown as FakeParent).children.length, 0);
      assert.equal(dynamic.adoptedStyleSheets.length, 1);
      assert.equal((dynamic.adoptedStyleSheets[0] as unknown as { cssText: string }).cssText, ':host{display:grid}');
      assert.equal(counts.replaceSync, 1);
    });
  });

  test('promotes multi-resource closures in closure order and shares sheets across roots', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      const host = {} as HTMLElement;
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: {
          base: { kind: 'style', css: ':host{margin:0}' },
          card: { kind: 'style', css: ':host{color:coral}' },
        },
        closures: { card: ['base', 'card'] },
      }, doc);

      const first = fakeShadow(doc);
      installMountedComponentStyles('card', first, host, COMPONENT_ROOT_FRESH);
      assert.equal((first as unknown as FakeParent).children.length, 0);
      assert.equal(first.adoptedStyleSheets.length, 2);
      assert.deepEqual(
        first.adoptedStyleSheets.map(s => (s as unknown as { cssText: string }).cssText),
        [':host{margin:0}', ':host{color:coral}'],
      );
      assert.equal(counts.replaceSync, 2);

      const second = fakeShadow(doc);
      installMountedComponentStyles('card', second, host, COMPONENT_ROOT_FRESH);
      assert.equal((second as unknown as FakeParent).children.length, 0);
      assert.equal(second.adoptedStyleSheets[0], first.adoptedStyleSheets[0]);
      assert.equal(second.adoptedStyleSheets[1], first.adoptedStyleSheets[1]);
      assert.equal(counts.replaceSync, 2);
    });
  });

  test('falls back to <style> and caches unpromotable state for @import CSS and replaceSync errors', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      const host = {} as HTMLElement;
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: {
          imported: { kind: 'style', css: '@import url("/extra.css"); :host{color:red}' },
          broken: { kind: 'style', css: 'THROW_ME' },
        },
        closures: { imported: ['imported'], broken: ['broken'] },
      }, doc);

      const r1 = fakeShadow(doc);
      Object.defineProperty(r1, 'firstChild', { get: () => null });
      installMountedComponentStyles('imported', r1, host, COMPONENT_ROOT_FRESH);
      assert.equal(r1.adoptedStyleSheets.length, 0);
      assert.equal((r1 as unknown as FakeParent).children.length, 1);
      assert.equal(counts.replaceSync, 0, '@import skips replaceSync');

      const b1 = fakeShadow(doc);
      Object.defineProperty(b1, 'firstChild', { get: () => null });
      installMountedComponentStyles('broken', b1, host, COMPONENT_ROOT_FRESH);
      assert.equal(b1.adoptedStyleSheets.length, 0);
      assert.equal((b1 as unknown as FakeParent).children.length, 1);
      assert.equal(counts.replaceSync, 1);

      const b2 = fakeShadow(doc);
      Object.defineProperty(b2, 'firstChild', { get: () => null });
      installMountedComponentStyles('broken', b2, host, COMPONENT_ROOT_FRESH);
      assert.equal((b2 as unknown as FakeParent).children.length, 1);
      assert.equal(counts.replaceSync, 1, 'cached failure avoids retrying replaceSync');
    }, (css) => {
      if (css === 'THROW_ME') throw new Error('blocked');
    });
  });

  test('keeps Light DOM document targets on <style> and isolates promoted sheets per Document', () => {
    withInlineConstructableSheets((counts) => {
      const doc1 = fakeDocument();
      const doc2 = fakeDocument();
      const host = {} as HTMLElement;
      const payload: ComponentStyles = {
        version: 1,
        strategy: 'style',
        resources: { card: { kind: 'style', css: '.card{padding:4px}' } },
        closures: { card: ['card'] },
      };
      registerComponentStyles(payload, doc1);
      registerComponentStyles(payload, doc2);

      // Light DOM always uses <style> in <head>.
      installMountedComponentStyles('card', doc1, host, 0);
      assert.equal((doc1.head as unknown as FakeParent).children.length, 1);
      assert.equal(counts.replaceSync, 0);

      // Separate Documents get distinct CSSStyleSheet instances.
      const s1 = fakeShadow(doc1);
      const s2 = fakeShadow(doc2);
      Object.defineProperty(s1, 'firstChild', { get: () => null });
      Object.defineProperty(s2, 'firstChild', { get: () => null });
      installMountedComponentStyles('card', s1, host, COMPONENT_ROOT_FRESH);
      installMountedComponentStyles('card', s2, host, COMPONENT_ROOT_FRESH);
      assert.equal(counts.replaceSync, 2);
      assert.notEqual(s1.adoptedStyleSheets[0], s2.adoptedStyleSheets[0]);
    });
  });

  test('keeps roots with author styles or lazy owners on native <style> to preserve cascade order', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      const host = {} as HTMLElement;
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: { card: { kind: 'style', css: ':host{color:blue}' } },
        closures: { card: ['card'] },
      }, doc);

      const eagerRoot = fakeShadow(doc);
      Object.defineProperty(eagerRoot, 'firstChild', { get: () => null });
      installMountedComponentStyles('card', eagerRoot, host, COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER);
      assert.equal(eagerRoot.adoptedStyleSheets.length, 0);
      assert.equal((eagerRoot as unknown as FakeParent).children.length, 1);

      const lazyRoot = fakeShadow(doc);
      Object.defineProperty(lazyRoot, 'firstChild', { get: () => null });
      installMountedComponentStyles('card', lazyRoot, host, COMPONENT_ROOT_FRESH | COMPONENT_LAZY_OWNER);
      assert.equal(lazyRoot.adoptedStyleSheets.length, 0);
      assert.equal((lazyRoot as unknown as FakeParent).children.length, 1);
      assert.equal(counts.replaceSync, 0, 'neither root should promote ahead of author/lazy styles');
    });
  });

  test('falls back to <style> for CSS-escaped @import rules without blocking escaped selectors in @media', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      const host = {} as HTMLElement;
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: {
          escStart: { kind: 'style', css: '@\\69mport url("/a.css"); :host{color:red}' },
          escMid: { kind: 'style', css: '@i\\6dport url("/b.css"); :host{color:red}' },
          escLate: { kind: 'style', css: '@im\\70ort url("/c.css"); :host{color:red}' },
          mediaEsc: { kind: 'style', css: '@media (min-width: 1px) { .a\\:b { color: green } }' },
        },
        closures: {
          escStart: ['escStart'],
          escMid: ['escMid'],
          escLate: ['escLate'],
          mediaEsc: ['mediaEsc'],
        },
      }, doc);

      for (const name of ['escStart', 'escMid', 'escLate']) {
        const root = fakeShadow(doc);
        Object.defineProperty(root, 'firstChild', { get: () => null });
        installMountedComponentStyles(name, root, host, COMPONENT_ROOT_FRESH);
        assert.equal(root.adoptedStyleSheets.length, 0, `${name} must not promote`);
        assert.equal((root as unknown as FakeParent).children.length, 1);
      }
      assert.equal(counts.replaceSync, 0, 'escaped @import variants must bypass replaceSync');

      const mediaRoot = fakeShadow(doc);
      Object.defineProperty(mediaRoot, 'firstChild', { get: () => null });
      installMountedComponentStyles('mediaEsc', mediaRoot, host, COMPONENT_ROOT_FRESH);
      assert.equal(mediaRoot.adoptedStyleSheets.length, 1);
      assert.equal(counts.replaceSync, 1, 'escaped selectors inside @media still promote');
    });
  });

  test('defers resolving css:null before harvester installation and catches SSR mismatches once installed', () => {
    const prevDoc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    try {
      setInlineStyleHarvester(undefined);
      const doc = fakeDocument();
      const headStyle = new FakeElement('style');
      headStyle.setAttribute('data-webui-resource', 'prestart');
      headStyle.setAttribute('data-webui-strategy', 'style');
      headStyle.textContent = '.prestart{color:red}';
      (doc.head as unknown as FakeParent).appendChild(headStyle);
      Object.defineProperty(globalThis, 'document', { configurable: true, value: doc, writable: true });

      // Simulates getTemplate() loading SSR css:null before startRuntime() installs the harvester.
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { prestart: { kind: 'style', css: null } },
        closures: { prestart: ['prestart'] },
      }, doc);

      // A pre-start non-null registration records expected CSS without resolving css:null yet.
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { prestart: { kind: 'style', css: '.prestart{color:blue}' } },
        closures: { prestart: ['prestart'] },
      }, doc);

      // A second conflicting pre-start registration fails immediately against expected CSS.
      assert.throws(() => registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { prestart: { kind: 'style', css: '.prestart{color:green}' } },
        closures: { prestart: ['prestart'] },
      }, doc), /Conflicting component style resource "prestart"/);

      // Installing the harvester validates deferred expected CSS against the SSR <style> element.
      assert.throws(
        () => setInlineStyleHarvester(harvestInlineStyles),
        /Conflicting component style resource "prestart"/,
      );

      // Pre-start non-null registration on a non-global Document is also caught on harvester install,
      // and an earlier Document still catches SSR mismatches on mount if another Document ran later.
      Object.defineProperty(globalThis, 'document', { configurable: true, value: undefined, writable: true });
      setInlineStyleHarvester(undefined);
      const customDoc = fakeDocument();
      const customStyle = new FakeElement('style');
      customStyle.setAttribute('data-webui-resource', 'iframe-card');
      customStyle.setAttribute('data-webui-strategy', 'style');
      customStyle.textContent = '.iframe-card{color:red}';
      (customDoc.head as unknown as FakeParent).appendChild(customStyle);
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { 'iframe-card': { kind: 'style', css: null } },
        closures: { 'iframe-card': ['iframe-card'] },
      }, customDoc);
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { 'iframe-card': { kind: 'style', css: '.iframe-card{color:blue}' } },
        closures: { 'iframe-card': ['iframe-card'] },
      }, customDoc);
      assert.throws(
        () => setInlineStyleHarvester(harvestInlineStyles),
        /Conflicting component style resource "iframe-card"/,
      );

      // Even if a second Document registers before harvester install, the first still validates on mount.
      setInlineStyleHarvester(undefined);
      const firstDoc = fakeDocument();
      const firstStyle = new FakeElement('style');
      firstStyle.setAttribute('data-webui-resource', 'first-card');
      firstStyle.setAttribute('data-webui-strategy', 'style');
      firstStyle.textContent = '.first-card{color:red}';
      (firstDoc.head as unknown as FakeParent).appendChild(firstStyle);
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { 'first-card': { kind: 'style', css: null } },
        closures: { 'first-card': ['first-card'] },
      }, firstDoc);
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { 'first-card': { kind: 'style', css: '.first-card{color:blue}' } },
        closures: { 'first-card': ['first-card'] },
      }, firstDoc);
      const secondDoc = fakeDocument();
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { 'second-card': { kind: 'style', css: null } },
        closures: { 'second-card': ['second-card'] },
      }, secondDoc);
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { 'second-card': { kind: 'style', css: '.second-card{color:green}' } },
        closures: { 'second-card': ['second-card'] },
      }, secondDoc);
      setInlineStyleHarvester(harvestInlineStyles);
      const firstRoot = fakeShadow(firstDoc);
      Object.defineProperty(firstRoot, 'firstChild', { get: () => null });
      assert.throws(
        () => installMountedComponentStyles('first-card', firstRoot, {} as HTMLElement, COMPONENT_ROOT_FRESH),
        /Conflicting component style resource "first-card"/,
      );

      // Pre-start non-null registration with no SSR <style> still resolves on dynamic mount.
      setInlineStyleHarvester(undefined);
      const noSsrDoc = fakeDocument();
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { dynamicOnly: { kind: 'style', css: null } },
        closures: { dynamicOnly: ['dynamicOnly'] },
      }, noSsrDoc);
      registerComponentStyleCatalog({
        version: 1,
        strategy: 'style',
        resources: { dynamicOnly: { kind: 'style', css: '.dyn{display:block}' } },
        closures: { dynamicOnly: ['dynamicOnly'] },
      }, noSsrDoc);
      setInlineStyleHarvester(harvestInlineStyles);

      const dynRoot = fakeShadow(noSsrDoc);
      Object.defineProperty(dynRoot, 'firstChild', { get: () => null });
      installMountedComponentStyles('dynamicOnly', dynRoot, {} as HTMLElement, COMPONENT_ROOT_FRESH);
      assert.equal((dynRoot as unknown as FakeParent).children[0]?.textContent, '.dyn{display:block}');
    } finally {
      setInlineStyleHarvester(harvestInlineStyles);
      if (prevDoc) Object.defineProperty(globalThis, 'document', prevDoc);
      else Reflect.deleteProperty(globalThis, 'document');
    }
  });

  test('harvests deferred css:null from <head> before scanning <body> and catches conflicts against pending SSR styles', () => {
    const doc = fakeDocument();
    const host = {} as HTMLElement;
    const headStyle = new FakeElement('style');
    headStyle.setAttribute('data-webui-resource', 'head-only');
    headStyle.setAttribute('data-webui-strategy', 'style');
    headStyle.textContent = '.head-only{color:green}';
    (doc.head as unknown as FakeParent).appendChild(headStyle);

    let bodyTouched = false;
    const fakeBody = new FakeElement('body');
    Object.defineProperty(fakeBody, 'firstElementChild', {
      get() {
        bodyTouched = true;
        return null;
      },
    });
    (doc as unknown as { body: FakeElement }).body = fakeBody;

    registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { 'head-only': { kind: 'style', css: null } },
      closures: { 'head-only': ['head-only'] },
    }, doc);

    // Re-registering with conflicting CSS must harvest the pending SSR marker and throw.
    assert.throws(() => registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { 'head-only': { kind: 'style', css: '.head-only{color:red}' } },
      closures: { 'head-only': ['head-only'] },
    }, doc), /Conflicting component style resource/);
    assert.equal(bodyTouched, false, 'head harvest should resolve without walking document.body');

    // Re-registering with identical CSS succeeds once harvested.
    assert.doesNotThrow(() => registerComponentStyles({
      version: 1,
      strategy: 'style',
      resources: { 'head-only': { kind: 'style', css: '.head-only{color:green}' } },
      closures: { 'head-only': ['head-only'] },
    }, doc));
    assert.equal(bodyTouched, false);
    assert.equal(
      (doc.head as unknown as FakeParent).children.length,
      1,
    );
    void host;
  });

  test('shadow mount with mixed module and link closure still applies FOUC guard and link settlement', () => {
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
        const root = fakeShadow(doc);
        Object.defineProperty(root, 'firstChild', { get: () => null });
        const host = fakeHost(doc);
        const modSheet = { cssRules: [] } as unknown as CSSStyleSheet;
        const guardEvents: number[] = [];
        setCssModuleLoaderForTests(() => Promise.resolve({ default: modSheet }));
        setLinkGuardHook((_h, state) => { guardEvents.push(state); });
        try {
          registerComponentStyles({
            version: 1,
            strategy: 'link',
            resources: {
              'mix-mod': { kind: 'module', specifier: '#webui-style/mix-mod', css: '.m{color:green}' },
              'mix-link': { kind: 'link', href: '/mix-link.css' },
            },
            closures: {
              'mix-host': ['mix-mod', 'mix-link'],
            },
          }, doc);
          installMountedComponentStyles('mix-host', root, host, COMPONENT_ROOT_FRESH);
          const children = (root as unknown as FakeParent).children;
          assert.deepEqual(
            children.map((child) => child.getAttribute('data-webui-resource')).filter(Boolean),
            ['mix-mod', 'mix-link'],
            'mixed [module, link] shadow closure must preserve DOM cascade order',
          );
          const shadowLinks = children.filter((child) => child.localName === 'link');
          assert.equal(shadowLinks.length, 1, 'link resource in mixed module+link shadow closure must mount in shadow root');
          assert.equal(
            (doc.head as unknown as FakeParent).children.filter((c) => c.localName === 'link').length,
            0,
            'shadow mixed closure link must not be appended into document.head',
          );
          assert.deepEqual(guardEvents, [0], 'mixed [module, link] shadow mount must invoke opShadow[2] FOUC guard');
          assert.equal(host.style.getPropertyValue('visibility'), 'hidden', 'host stays hidden until shadow link settles');
          assert.equal(host.style.getPropertyValue('transition-property'), 'none', 'host suppresses transitions while guarded');

          shadowLinks[0].sheet = { cssRules: [] } as unknown as CSSStyleSheet;
          shadowLinks[0].dispatchEvent(new Event('load'));
          assert.equal(host.style.getPropertyValue('visibility'), '', 'FOUC guard lifts when shadow link loads');
          assert.equal(host.style.getPropertyValue('transition-property'), '', 'transition guard lifts when shadow link loads');
          assert.ok(guardEvents.includes(2), 'Link load guard reports settlement on load');
        } finally {
          setLinkGuardHook(undefined);
          setCssModuleLoaderForTests(undefined);
        }
      });
    });
  });

  test('preserves Light-DOM SSR cascade order when an SSR module marker precedes a non-module resource marker', async () => {
    const doc = fakeDocument() as Document & { adoptedStyleSheets: CSSStyleSheet[] };
    doc.adoptedStyleSheets = [];
    const head = doc.head as unknown as FakeParent;
    const host = {} as HTMLElement;

    const ssrMod = new FakeElement('style');
    ssrMod.setAttribute('data-webui-resource', 'mod-a');
    ssrMod.setAttribute('data-webui-strategy', 'module');
    ssrMod.textContent = '.a{color:red}';
    head.appendChild(ssrMod);

    const ssrLink = new FakeElement('link');
    ssrLink.setAttribute('rel', 'stylesheet');
    ssrLink.setAttribute('href', 'https://example.test/link-b.css');
    ssrLink.setAttribute('data-webui-resource', 'link-b');
    ssrLink.setAttribute('data-webui-strategy', 'link');
    head.appendChild(ssrLink);

    const sheetA = { cssRules: [] } as unknown as CSSStyleSheet;
    const sheetC = { cssRules: [] } as unknown as CSSStyleSheet;
    setCssModuleLoaderForTests((specifier) => Promise.resolve({
      default: specifier.endsWith('/mod-a') ? sheetA : sheetC,
    }));
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          'mod-a': { kind: 'module', specifier: '#webui-style/mod-a', css: '.a{color:red}' },
          'link-b': { kind: 'link', href: '/link-b.css' },
          'mod-c': { kind: 'module', specifier: '#webui-style/mod-c', css: '.c{color:blue}' },
        },
        closures: {
          'mix-light': ['mod-a', 'link-b', 'mod-c'],
        },
      }, doc);
      await installComponentStyles('mix-light', doc, host);
      const headResources = head.children
        .map((child) => child.getAttribute('data-webui-resource'))
        .filter((id): id is string => id !== null);
      assert.deepEqual(
        headResources,
        ['mod-a', 'link-b'],
        'SSR module marker mod-a must remain in <head> before link-b instead of being promoted after it',
      );
      assert.deepEqual(
        doc.adoptedStyleSheets,
        [sheetC],
        'only trailing module mod-c after link-b should be adopted into document.adoptedStyleSheets',
      );
    } finally {
      setCssModuleLoaderForTests(undefined);
    }
  });

  test('activateSharedStyleRuntime latches window bridge registration across composed engines', () => {
    const prevWin = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const prevDoc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    try {
      const doc = fakeDocument();
      let componentStylesReads = 0;
      const catalog = {
        version: 1,
        strategy: 'style' as const,
        resources: { 'latched-card': { kind: 'style' as const, css: '.l{display:block}' } },
        closures: { 'latched-card': ['latched-card'] },
      };
      const webuiBag: Record<string, unknown> = {};
      Object.defineProperty(webuiBag, 'componentStyles', {
        enumerable: true,
        get() {
          componentStylesReads += 1;
          return catalog;
        },
      });
      const fakeWin = Object.assign(new EventTarget(), { __webui: webuiBag });
      Object.defineProperty(globalThis, 'document', { configurable: true, value: doc, writable: true });
      Object.defineProperty(globalThis, 'window', { configurable: true, value: fakeWin, writable: true });

      activateSharedStyleRuntime();
      const readsAfterFirst = componentStylesReads;
      assert.ok(readsAfterFirst > 0, 'first activation should register initial window.__webui.componentStyles');

      activateSharedStyleRuntime();
      activateSharedStyleRuntime();
      assert.equal(
        componentStylesReads,
        readsAfterFirst,
        'repeated activations must not re-read or re-register window.__webui.componentStyles',
      );
    } finally {
      if (prevWin) Object.defineProperty(globalThis, 'window', prevWin);
      else Reflect.deleteProperty(globalThis, 'window');
      if (prevDoc) Object.defineProperty(globalThis, 'document', prevDoc);
      else Reflect.deleteProperty(globalThis, 'document');
    }
  });

  test('demotes previously adopted inline style sheet when a later non-promotable style mounts in the same shadow root', () => {
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      const root = fakeShadow(doc);
      Object.defineProperty(root, 'firstChild', { get: () => null });
      const host = {} as HTMLElement;
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: {
          'first-inline': { kind: 'style', css: '.a{color:red}' },
          'later-import': { kind: 'style', css: '@import url("/later.css"); .b{color:blue}' },
        },
        closures: {
          'first-comp': ['first-inline'],
          'later-comp': ['later-import'],
        },
      }, doc);

      installMountedComponentStyles('first-comp', root, host, COMPONENT_ROOT_FRESH);
      assert.equal(root.adoptedStyleSheets.length, 1, 'initial inline sheet promotes to adoptedStyleSheets');

      installComponentStyles('later-comp', root, host);
      assert.equal(root.adoptedStyleSheets.length, 0, 'earlier inline sheet must demote before later DOM style');
      const ids = (root as unknown as FakeParent).children.map((c) => c.getAttribute('data-webui-resource'));
      assert.deepEqual(ids, ['first-inline', 'later-import']);
    });
  });

  test('demotes previously adopted module sheet before a later non-module mount in the same target', async () => {
    const doc = fakeDocument();
    const root = fakeShadow(doc);
    const host = {} as HTMLElement;
    const modSheet = { cssRules: [] } as unknown as CSSStyleSheet;
    setCssModuleLoaderForTests(() => Promise.resolve({ default: modSheet }));
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'module',
        resources: {
          'mod-first': { kind: 'module', specifier: '#webui-style/mod-first', css: '.m{color:red}' },
          'style-second': { kind: 'style', css: '.s{color:blue}' },
        },
        closures: {
          'comp-a': ['mod-first'],
          'comp-b': ['style-second'],
        },
      }, doc);

      await installComponentStyles('comp-a', root, host);
      assert.deepEqual(root.adoptedStyleSheets, [modSheet]);

      await installComponentStyles('comp-b', root, host);
      assert.deepEqual(root.adoptedStyleSheets, [], 'previously adopted module sheet must demote before later DOM style');
      const ids = (root as unknown as FakeParent).children.map((c) => c.getAttribute('data-webui-resource'));
      assert.deepEqual(ids, ['mod-first', 'style-second']);
    } finally {
      setCssModuleLoaderForTests(undefined);
    }
  });

  test('lazy mixed link and trailing module closure waits for both before settling', async () => {
    const doc = fakeDocument();
    const root = fakeShadow(doc);
    const host = {} as HTMLElement;
    let resolveMod!: (value: { default: CSSStyleSheet }) => void;
    const modSheet = { cssRules: [] } as unknown as CSSStyleSheet;
    setCssModuleLoaderForTests(() => new Promise((r) => { resolveMod = r; }));
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          'lazy-link': { kind: 'link', href: '/lazy-link.css' },
          'lazy-mod': { kind: 'module', specifier: '#webui-style/lazy-mod', css: '.lm{color:green}' },
        },
        closures: {
          'lazy-mix': ['lazy-link', 'lazy-mod'],
        },
      }, doc);

      let settled = false;
      const pending = installLazyComponentStyles('lazy-mix', root, host)?.then(() => { settled = true; });
      assert.ok(pending, 'lazy mixed closure must return a pending promise');
      const link = (root as unknown as FakeParent).children.find((c) => c.localName === 'link');
      assert.ok(link, 'lazy link must be mounted in shadow root');

      link.dispatchEvent(new Event('load'));
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(settled, false, 'must not settle before trailing module finishes loading');

      resolveMod({ default: modSheet });
      await pending;
      assert.equal(settled, true);
      assert.deepEqual(root.adoptedStyleSheets, [modSheet]);
    } finally {
      setCssModuleLoaderForTests(undefined);
    }
  });

  test('demoting adopted module after existing DOM style preserves [A, B, C] cascade order', async () => {
    const doc = fakeDocument();
    const root = fakeShadow(doc);
    const host = {} as HTMLElement;
    const modSheet = { cssRules: [] } as unknown as CSSStyleSheet;
    setCssModuleLoaderForTests(() => Promise.resolve({ default: modSheet }));
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'style',
        resources: {
          'style-a': { kind: 'style', css: '.a{color:red}' },
          'mod-b': { kind: 'module', specifier: '#webui-style/mod-b', css: '.b{color:green}' },
          'style-c': { kind: 'style', css: '.c{color:blue}' },
        },
        closures: {
          'comp-ab': ['style-a', 'mod-b'],
          'comp-c': ['style-c'],
        },
      }, doc);

      await installComponentStyles('comp-ab', root, host);
      assert.deepEqual(root.adoptedStyleSheets, [modSheet]);
      assert.deepEqual(
        (root as unknown as FakeParent).children.map((c) => c.getAttribute('data-webui-resource')),
        ['style-a'],
      );

      await installComponentStyles('comp-c', root, host);
      assert.deepEqual(root.adoptedStyleSheets, []);
      assert.deepEqual(
        (root as unknown as FakeParent).children.map((c) => c.getAttribute('data-webui-resource')),
        ['style-a', 'mod-b', 'style-c'],
        'demoted mod-b must sit after style-a and before style-c',
      );
    } finally {
      setCssModuleLoaderForTests(undefined);
    }
  });

  function withAuthorizedLinkTiming(doc: Document, run: () => void): void {
    const prevDoc = globalThis.document;
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: Object.assign(doc, { adoptedStyleSheets: [] }),
      writable: true,
    });
    Object.defineProperty(performance, 'getEntriesByName', {
      configurable: true,
      value: () => [{
        initiatorType: 'link',
        redirectEnd: 0,
        redirectStart: 0,
        responseStatus: 200,
        startTime: Number.MAX_SAFE_INTEGER,
        workerStart: 0,
      }],
    });
    try {
      run();
    } finally {
      Reflect.deleteProperty(performance, 'getEntriesByName');
      Object.defineProperty(globalThis, 'document', {
        configurable: true,
        value: prevDoc,
        writable: true,
      });
    }
  }

  function fakeHost(doc: Document): HTMLElement {
    const props = new Map<string, { value: string; priority: string }>();
    return Object.assign(new FakeElement('x-host'), {
      ownerDocument: doc,
      style: {
        getPropertyValue: (name: string) => props.get(name)?.value ?? '',
        getPropertyPriority: (name: string) => props.get(name)?.priority ?? '',
        setProperty: (name: string, value: string, priority = '') => {
          props.set(name, { value, priority });
        },
        removeProperty: (name: string) => {
          const prev = props.get(name)?.value ?? '';
          props.delete(name);
          return prev;
        },
      },
    }) as unknown as HTMLElement;
  }

  test('demoting a promoted link re-enables disabled marker without detaching insertBefore anchor and keeps sheet until settled', () => {
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
      const host = fakeHost(doc);
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          'link-a': { kind: 'link', href: '/a.css' },
          'style-b': { kind: 'style', css: '@import url("/b.css"); .b{color:blue}' },
        },
        closures: {
          'comp-a': ['link-a'],
          'comp-b': ['style-b'],
        },
      }, doc);

      // First root mounts link-a, loads it, and promotes its sheet.
      const sourceRoot = fakeShadow(doc);
      Object.defineProperty(sourceRoot, 'firstChild', { get: () => null });
      // Enforce real DOM insertBefore NotFoundError when anchor is detached.
      const origInsert = (sourceRoot as unknown as FakeParent).insertBefore.bind(sourceRoot);
      (sourceRoot as unknown as FakeParent).insertBefore = (child, before) => {
        if (before && before.parentNode !== (sourceRoot as unknown as FakeParent)) {
          throw new Error('NotFoundError: reference node is not a child of this node');
        }
        return origInsert(child, before);
      };

      installMountedComponentStyles('comp-a', sourceRoot, host, COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER);
      const sourceLink = (sourceRoot as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
      assert.ok(sourceLink);
      sourceLink.sheet = {
        cssRules: [{ cssText: '.a{color:red}' }],
        href: sourceLink.href,
      } as unknown as CSSStyleSheet;
      sourceLink.dispatchEvent(new Event('load'));
      assert.equal(sourceRoot.adoptedStyleSheets.length, 1, 'link-a promoted to adoptedStyleSheets');
      assert.equal((sourceLink as unknown as { disabled: boolean }).disabled, true);

      // Simulate an unloaded state when re-enabling to verify sheet retention until load.
      sourceLink.sheet = null;
      const promotedSheet = sourceRoot.adoptedStyleSheets[0];

      // Mounting comp-b demotes link-a on sourceRoot where disabled link-a is firstElementChild.
      const guardEvents: number[] = [];
      setLinkGuardHook((_h, state) => { guardEvents.push(state); });
      try {
        assert.doesNotThrow(() => {
          installComponentStyles('comp-b', sourceRoot, host);
        });
        assert.equal(sourceLink.removed, false, 'existing disabled <link> marker should be reused in place');
        assert.equal((sourceLink as unknown as { disabled: boolean }).disabled, false);
        assert.deepEqual(
          (sourceRoot as unknown as FakeParent).children
            .map((c) => c.getAttribute('data-webui-resource'))
            .filter(Boolean),
          ['link-a', 'style-b'],
        );
        assert.deepEqual(
          sourceRoot.adoptedStyleSheets,
          [promotedSheet],
          'adopted sheet stays active until the demoted link settles',
        );
        assert.equal(guardEvents[0], 0, 'eager demoted link installs Link load guard');

        sourceLink.sheet = { cssRules: [] } as unknown as CSSStyleSheet;
        sourceLink.dispatchEvent(new Event('load'));
        assert.deepEqual(
          sourceRoot.adoptedStyleSheets,
          [],
          'adopted sheet is removed once the demoted link settles without re-promoting',
        );
        assert.ok(guardEvents.includes(2), 'Link load guard settles when demoted link loads');
      } finally {
        setLinkGuardHook(undefined);
      }
      });
    });
  });

  test('demoted async link outside incoming closure keeps sheet until load, stays guarded, and blocks lazy readiness', async () => {
    let pending: Promise<void> | undefined;
    let lazySettled = false;
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
      const host = fakeHost(doc);
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          'shared-link': { kind: 'link', href: '/shared.css' },
          'later-style': { kind: 'style', css: '@import url("/later.css"); .l{color:blue}' },
        },
        closures: {
          'comp-shared': ['shared-link'],
          'comp-later': ['later-style'],
        },
      }, doc);

      // Prime shared-link promotion via first root.
      const r1 = fakeShadow(doc);
      Object.defineProperty(r1, 'firstChild', { get: () => null });
      installMountedComponentStyles('comp-shared', r1, host, COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER);
      const l1 = (r1 as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
      assert.ok(l1);
      l1.sheet = {
        cssRules: [{ cssText: '.shared{color:teal}' }],
        href: l1.href,
      } as unknown as CSSStyleSheet;
      l1.dispatchEvent(new Event('load'));
      const sharedSheet = r1.adoptedStyleSheets[0];
      assert.ok(sharedSheet, 'first root promotes shared-link');

      // Second fresh root adopts shared-link with zero DOM markers.
      const r2 = fakeShadow(doc);
      Object.defineProperty(r2, 'firstChild', { get: () => null });
      installMountedComponentStyles('comp-shared', r2, host, COMPONENT_ROOT_FRESH);
      assert.equal((r2 as unknown as FakeParent).children.length, 0);
      assert.deepEqual(r2.adoptedStyleSheets, [sharedSheet]);

      // Track lazy readiness during demotion on r2.
      pending = installLazyComponentStyles('comp-later', r2, host)?.then(() => {
        lazySettled = true;
      });
      assert.ok(pending, 'lazy install must wait for demoted async link outside incoming closure');
      const demotedLink = (r2 as unknown as FakeParent).children.find((c) => c.localName === 'link');
      assert.ok(demotedLink, 'demoted link must be recreated in shadow root');
      assert.equal(demotedLink.getAttribute('data-webui-resource'), 'shared-link');
      assert.deepEqual(
        (r2 as unknown as FakeParent).children
          .map((c) => c.getAttribute('data-webui-resource'))
          .filter(Boolean),
        ['shared-link', 'later-style'],
      );
      assert.deepEqual(
        r2.adoptedStyleSheets,
        [sharedSheet],
        'adopted sheet must remain active while replacement link is still loading',
      );
      assert.equal(lazySettled, false);

      demotedLink.sheet = { cssRules: [] } as unknown as CSSStyleSheet;
      demotedLink.dispatchEvent(new Event('load'));
      assert.deepEqual(
        r2.adoptedStyleSheets,
        [],
        'adopted sheet is dropped on load without being re-promoted over later-style',
      );
      });
    });
    await pending;
    assert.equal(lazySettled, true);
  });

  test('demoteAdoptedSheets lookup does not promote an unpromoted link record when sharing is disabled', () => {
    withInlineConstructableSheets((counts) => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
      const host = fakeHost(doc);
      registerComponentStyles({
        version: 1,
        strategy: 'link',
        resources: {
          'no-share-link': { kind: 'link', href: '/noshare.css' },
          'extra-style': { kind: 'style', css: '.e{color:purple}' },
        },
        closures: {
          'comp-ns': ['no-share-link'],
          'comp-e': ['extra-style'],
        },
      }, doc);

      // Mount link on an eager/lazy-owner root so it loads & authorizes its record without promoting a CSSStyleSheet.
      const root = fakeShadow(doc);
      Object.defineProperty(root, 'firstChild', { get: () => null });
      installMountedComponentStyles('comp-ns', root, host, COMPONENT_ROOT_FRESH | COMPONENT_LAZY_OWNER);
      const link = (root as unknown as FakeParent).children[0];
      link.sheet = {
        cssRules: [{ cssText: '.ns{color:orange}' }],
        href: link.href,
      } as unknown as CSSStyleSheet;
      link.dispatchEvent(new Event('load'));
      assert.equal(counts.replaceSync, 0, 'lazy-owner root must not promote link sheet');

      // Mounting an unrelated style when root has an adopted sheet must not trigger promoteSource on no-share-link.
      root.adoptedStyleSheets = [{ cssRules: [] } as unknown as CSSStyleSheet];
      installComponentStyles('comp-e', root, host);
      assert.equal(counts.replaceSync, 0, 'demoteAdoptedSheets must inspect existing promoted sheets only');
      });
    });
  });

  test('demoteAdoptedSheets retains the working adopted sheet if the replacement link fails', async () => {
    let pending: Promise<void> | undefined;
    let sharedSheet: CSSStyleSheet | undefined;
    let r2: ShadowRoot | undefined;
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
        const host = fakeHost(doc);
        registerComponentStyles({
          version: 1,
          strategy: 'link',
          resources: {
            'shared-link': { kind: 'link', href: '/shared-fail.css' },
            'later-style': { kind: 'style', css: '@import url("/later-fail.css"); .l{color:blue}' },
          },
          closures: {
            'comp-shared': ['shared-link'],
            'comp-later': ['later-style'],
          },
        }, doc);

        // Prime shared-link promotion via first root.
        const r1 = fakeShadow(doc);
        Object.defineProperty(r1, 'firstChild', { get: () => null });
        installMountedComponentStyles('comp-shared', r1, host, COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER);
        const l1 = (r1 as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
        l1.sheet = {
          cssRules: [{ cssText: '.shared{color:teal}' }],
          href: l1.href,
        } as unknown as CSSStyleSheet;
        l1.dispatchEvent(new Event('load'));
        sharedSheet = r1.adoptedStyleSheets[0];
        assert.ok(sharedSheet, 'first root promotes shared-link');

        // Second fresh root adopts shared-link.
        r2 = fakeShadow(doc);
        Object.defineProperty(r2, 'firstChild', { get: () => null });
        installMountedComponentStyles('comp-shared', r2, host, COMPONENT_ROOT_FRESH);
        assert.deepEqual(r2.adoptedStyleSheets, [sharedSheet]);

        // Lazy install demotes shared-link to a replacement <link>; simulate load failure.
        pending = installLazyComponentStyles('comp-later', r2, host);
        assert.ok(pending);
        const demotedLink = (r2 as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
        assert.ok(demotedLink);
        demotedLink.dispatchEvent(new Event('error'));
        assert.deepEqual(
          r2.adoptedStyleSheets,
          [sharedSheet],
          'working adopted sheet must remain active when replacement link fails',
        );
        assert.equal(
          (r2 as unknown as FakeParent).children.find((c) => c.localName === 'link'),
          undefined,
          'failed replacement link is removed by lazy error handling',
        );
      });
    });
    await assert.rejects(pending!, /Stylesheet failed to load/);
    assert.deepEqual(r2!.adoptedStyleSheets, [sharedSheet]);
  });

  test('pending shadow link does not promote above a later DOM style or adopted module in the same root', async () => {
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
        const host = fakeHost(doc);
        const modSheet = { cssRules: [] } as unknown as CSSStyleSheet;
        setCssModuleLoaderForTests(() => Promise.resolve({ default: modSheet }));
        try {
          registerComponentStyles({
            version: 1,
            strategy: 'link',
            resources: {
              'early-link': { kind: 'link', href: '/early.css' },
              'early-link-2': { kind: 'link', href: '/early-2.css' },
              'later-style': { kind: 'style', css: '@import url("/later-s.css"); .s{color:blue}' },
              'later-mod': { kind: 'module', specifier: '#webui-style/later-mod', css: '.m{color:green}' },
            },
            closures: {
              'comp-link': ['early-link'],
              'comp-link-2': ['early-link-2'],
              'comp-style': ['later-style'],
              'comp-mod': ['later-mod'],
            },
          }, doc);

          // Case 1: pending eager Link followed by a later non-promotable Style in DOM.
          const rootWithStyle = fakeShadow(doc);
          Object.defineProperty(rootWithStyle, 'firstChild', { get: () => null });
          installMountedComponentStyles('comp-link', rootWithStyle, host, COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER);
          const link1 = (rootWithStyle as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
          assert.ok(link1);

          installComponentStyles('comp-style', rootWithStyle, host);
          link1.sheet = {
            cssRules: [{ cssText: '.early{color:red}' }],
            href: link1.href,
          } as unknown as CSSStyleSheet;
          link1.dispatchEvent(new Event('load'));
          assert.deepEqual(
            rootWithStyle.adoptedStyleSheets,
            [],
            'early-link must not promote to adoptedStyleSheets above later-style',
          );
          assert.equal((link1 as unknown as { disabled: boolean }).disabled, false);
          assert.deepEqual(
            (rootWithStyle as unknown as FakeParent).children
              .map((c) => c.getAttribute('data-webui-resource'))
              .filter(Boolean),
            ['early-link', 'later-style'],
          );

          // Case 2: pending eager Link followed by a later adopted Module.
          const rootWithMod = fakeShadow(doc);
          Object.defineProperty(rootWithMod, 'firstChild', { get: () => null });
          installMountedComponentStyles('comp-link-2', rootWithMod, host, COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER);
          const link2 = (rootWithMod as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
          assert.ok(link2);

          rootWithMod.adoptedStyleSheets = [modSheet];
          link2.sheet = {
            cssRules: [{ cssText: '.early2{color:red}' }],
            href: link2.href,
          } as unknown as CSSStyleSheet;
          link2.dispatchEvent(new Event('load'));
          assert.deepEqual(
            rootWithMod.adoptedStyleSheets,
            [modSheet],
            'early-link-2 must not promote above an already-adopted later module sheet',
          );
          assert.equal((link2 as unknown as { disabled: boolean }).disabled, false);
        } finally {
          setCssModuleLoaderForTests(undefined);
        }
      });
    });

    // Case 3: pending lazy Link followed by an adopted sheet while waiting.
    let lazyDone: Promise<void> | undefined;
    let lazyRoot!: ShadowRoot;
    const lazyModSheet = { cssRules: [] } as unknown as CSSStyleSheet;
    withInlineConstructableSheets(() => {
      const doc = fakeDocument();
      withAuthorizedLinkTiming(doc, () => {
        const host = fakeHost(doc);
        registerComponentStyles({
          version: 1,
          strategy: 'link',
          resources: {
            'lazy-early-link': { kind: 'link', href: '/lazy-early.css' },
          },
          closures: {
            'comp-lazy-link': ['lazy-early-link'],
          },
        }, doc);
        lazyRoot = fakeShadow(doc);
        Object.defineProperty(lazyRoot, 'firstChild', { get: () => null });
        lazyDone = installLazyComponentStyles('comp-lazy-link', lazyRoot, host);
        assert.ok(lazyDone);
        const link3 = (lazyRoot as unknown as FakeParent).children.find((c) => c.localName === 'link')!;
        lazyRoot.adoptedStyleSheets = [lazyModSheet];
        link3.sheet = {
          cssRules: [{ cssText: '.lazy-early{color:red}' }],
          href: link3.href,
        } as unknown as CSSStyleSheet;
        link3.dispatchEvent(new Event('load'));
      });
    });
    await lazyDone;
    assert.deepEqual(
      lazyRoot.adoptedStyleSheets,
      [lazyModSheet],
      'lazy link must not promote above sheets adopted while it was loading',
    );
  });

  test('SSR module marker stays in DOM when followed by a separate head or nested route non-module marker', async () => {
    const sheetA = { cssRules: [] } as unknown as CSSStyleSheet;
    setCssModuleLoaderForTests(() => Promise.resolve({ default: sheetA }));
    try {
      // Case 1: separate non-module link in <head> outside mod-a's own closure.
      const doc1 = fakeDocument() as Document & { adoptedStyleSheets: CSSStyleSheet[] };
      doc1.adoptedStyleSheets = [];
      const head1 = doc1.head as unknown as FakeParent;
      const ssrMod1 = new FakeElement('style');
      ssrMod1.setAttribute('data-webui-resource', 'mod-a');
      ssrMod1.setAttribute('data-webui-strategy', 'module');
      ssrMod1.textContent = '.a{color:red}';
      head1.appendChild(ssrMod1);
      const otherLink = new FakeElement('link');
      otherLink.setAttribute('rel', 'stylesheet');
      otherLink.setAttribute('href', 'https://example.test/other.css');
      otherLink.setAttribute('data-webui-resource', 'other-link');
      otherLink.setAttribute('data-webui-strategy', 'link');
      head1.appendChild(otherLink);

      registerComponentStyles({
        version: 1,
        strategy: 'module',
        resources: {
          'mod-a': { kind: 'module', specifier: '#webui-style/mod-a', css: '.a{color:red}' },
          'other-link': { kind: 'link', href: '/other.css' },
        },
        closures: {
          'comp-a': ['mod-a'],
          'comp-other': ['other-link'],
        },
      }, doc1);
      await installComponentStyles('comp-a', doc1, {} as HTMLElement);
      assert.deepEqual(
        doc1.adoptedStyleSheets,
        [],
        'mod-a must not promote above a later non-module link in <head>',
      );
      assert.deepEqual(
        head1.children.map((c) => c.getAttribute('data-webui-resource')),
        ['mod-a', 'other-link'],
      );

      // Case 2: nested non-module marker (e.g. inside <webui-route> in body) after mod-a in <head>.
      const doc2 = fakeDocument() as Document & { adoptedStyleSheets: CSSStyleSheet[] };
      doc2.adoptedStyleSheets = [];
      const head2 = doc2.head as unknown as FakeParent;
      const ssrMod2 = new FakeElement('style');
      ssrMod2.setAttribute('data-webui-resource', 'mod-a');
      ssrMod2.setAttribute('data-webui-strategy', 'module');
      ssrMod2.textContent = '.a{color:red}';
      head2.appendChild(ssrMod2);
      const nestedRouteLink = new FakeElement('link');
      nestedRouteLink.setAttribute('rel', 'stylesheet');
      nestedRouteLink.setAttribute('href', 'https://example.test/route.css');
      nestedRouteLink.setAttribute('data-webui-resource', 'route-link');
      nestedRouteLink.setAttribute('data-webui-strategy', 'link');
      head2.appendNested(nestedRouteLink);

      registerComponentStyles({
        version: 1,
        strategy: 'module',
        resources: {
          'mod-a': { kind: 'module', specifier: '#webui-style/mod-a', css: '.a{color:red}' },
        },
        closures: {
          'comp-a': ['mod-a'],
        },
      }, doc2);
      await installComponentStyles('comp-a', doc2, {} as HTMLElement);
      assert.deepEqual(
        doc2.adoptedStyleSheets,
        [],
        'mod-a must not promote above a later nested <webui-route> non-module marker',
      );
      assert.deepEqual(
        head2.children.map((c) => c.getAttribute('data-webui-resource')),
        ['mod-a'],
      );
    } finally {
      setCssModuleLoaderForTests(undefined);
    }
  });

  test('demoteAdoptedSheets anchors before a route-preinstalled document link so cascade order stays [A, B, C]', async () => {
    const doc = fakeDocument() as Document & { adoptedStyleSheets: CSSStyleSheet[] };
    doc.adoptedStyleSheets = [];
    const head = doc.head as unknown as FakeParent;
    const modSheet = { cssRules: [] } as unknown as CSSStyleSheet;
    setCssModuleLoaderForTests(() => Promise.resolve({ default: modSheet }));
    try {
      registerComponentStyles({
        version: 1,
        strategy: 'module',
        resources: {
          'mod-a': { kind: 'module', specifier: '#webui-style/mod-a', css: '.a{color:red}' },
          'route-b': { kind: 'link', href: '/route-b.css' },
          'style-c': { kind: 'style', css: '.c{color:blue}' },
        },
        closures: {
          'comp-a': ['mod-a'],
          'comp-c': ['style-c'],
        },
      }, doc);

      // 1. Mount module A (adopted into document.adoptedStyleSheets).
      const host = Object.assign(fakeHost(doc), { closest: () => null }) as unknown as HTMLElement;
      await installComponentStyles('comp-a', doc, host);
      assert.deepEqual(doc.adoptedStyleSheets, [modSheet]);

      // 2. Router preinstalls route link B via documentLinks(doc).install(['route-b']) without demoting A.
      documentLinks(doc).install(['route-b']);

      // 3. Later mount of non-module style C demotes A; A must be inserted BEFORE route-b, not after.
      await installComponentStyles('comp-c', doc, host);
      assert.deepEqual(doc.adoptedStyleSheets, []);
      assert.deepEqual(
        head.children
          .map((c) => c.getAttribute('data-webui-resource'))
          .filter(Boolean),
        ['mod-a', 'route-b', 'style-c'],
        'demoted mod-a must precede route-preinstalled link B and incoming style C',
      );
    } finally {
      setCssModuleLoaderForTests(undefined);
    }
  });
});
