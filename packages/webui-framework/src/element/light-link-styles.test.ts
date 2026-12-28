// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import {
  installLightLinkStylesRuntime,
  prepareLightComponentLinks,
  preloadLightLinkStyles,
} from './light-link-styles.js';
import {
  installLazyComponentStyles,
  installMountedComponentStyles,
  registerComponentStyles,
} from './styles.js';
import { componentStyleRuntime } from './style-runtime.js';

class MockLink extends EventTarget {
  readonly nodeType = 1;
  readonly localName = 'link';
  rel = '';
  as = '';
  href = '';
  media = '';
  nonce = '';
  fetchPriority = '';
  disabled = false;
  sheet: CSSStyleSheet | null = null;
  removed = false;
  parent?: MockHead;
  onload: ((event: Event) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  private readonly attrs = new Map<string, string>();

  get parentNode(): MockHead | undefined {
    return this.parent;
  }

  setAttribute(name: string, value: string): void {
    this.attrs.set(name, value);
    if (name === 'href') this.href = value;
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null;
  }

  remove(): void {
    this.removed = true;
    this.parent?.detach(this);
  }

  fire(type: 'load' | 'error'): void {
    if (type === 'load') this.sheet = {} as CSSStyleSheet;
    const ev = new Event(type);
    if (type === 'load') this.onload?.(ev);
    else this.onerror?.(ev);
    this.dispatchEvent(ev);
  }
}

class MockHead {
  readonly children: MockLink[] = [];

  get childElementCount(): number {
    return this.children.length;
  }

  appendChild(child: MockLink): MockLink {
    child.parent?.detach(child);
    this.children.push(child);
    child.parent = this;
    return child;
  }

  insertBefore(child: MockLink, before: MockLink | null): MockLink {
    child.parent?.detach(child);
    const idx = before ? this.children.indexOf(before) : -1;
    if (idx < 0) this.children.push(child);
    else this.children.splice(idx, 0, child);
    child.parent = this;
    return child;
  }

  detach(child: MockLink): void {
    const idx = this.children.indexOf(child);
    if (idx >= 0) this.children.splice(idx, 1);
    child.parent = undefined;
  }

  querySelectorAll(): MockLink[] {
    return this.children.filter(c => c.getAttribute('data-webui-resource') !== null);
  }
}

function createLightDoc(options: {
  baseURI?: string;
  globalNonce?: string;
  metaNonce?: string;
} = {}) {
  const head = new MockHead();
  const created: MockLink[] = [];
  const view = {
    __webui: options.globalNonce ? { nonce: options.globalNonce } : {},
  };
  const doc = {
    nodeType: 9,
    baseURI: options.baseURI ?? 'https://app.example/routes/home',
    head,
    defaultView: view,
    createElement(tag: string) {
      assert.equal(tag, 'link');
      const link = new MockLink();
      created.push(link);
      return link;
    },
    querySelector(selector: string) {
      if (selector === 'meta[name="webui-nonce"]' && options.metaNonce) {
        return { content: options.metaNonce };
      }
      return null;
    },
    querySelectorAll() {
      return head.querySelectorAll();
    },
  };
  return { doc: doc as unknown as Document, head, created, view };
}

function withDocument(doc: Document, win: unknown, fn: () => Promise<void> | void): Promise<void> | void {
  const prevDoc = Object.getOwnPropertyDescriptor(globalThis, 'document');
  const prevWin = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'document', { value: doc, configurable: true, writable: true });
  Object.defineProperty(globalThis, 'window', { value: win, configurable: true, writable: true });
  const restore = () => {
    if (prevDoc) Object.defineProperty(globalThis, 'document', prevDoc);
    else Reflect.deleteProperty(globalThis, 'document');
    if (prevWin) Object.defineProperty(globalThis, 'window', prevWin);
    else Reflect.deleteProperty(globalThis, 'window');
  };
  try {
    const out = fn();
    if (out && typeof (out as Promise<void>).finally === 'function') {
      return (out as Promise<void>).finally(restore);
    }
    restore();
  } catch (err) {
    restore();
    throw err;
  }
}

const flushMicrotasks = (): Promise<void> => new Promise(resolve => setTimeout(resolve, 0));

installLightLinkStylesRuntime();

describe('preloadLightLinkStyles dedupe, warming, and CSP nonce', () => {
  test('propagates link.nonce from window.__webui.nonce and falls back to meta[name="webui-nonce"]', async () => {
    const { doc, created, view } = createLightDoc({ metaNonce: 'meta-csp-1' });
    await withDocument(doc, view, async () => {
      const p1 = preloadLightLinkStyles(['/assets/a.css']);
      assert.equal(created.length, 1);
      assert.equal(created[0].rel, 'preload');
      assert.equal(created[0].as, 'style');
      assert.equal(created[0].nonce, 'meta-csp-1');
      created[0].fire('load');
      await p1;

      (view.__webui as { nonce?: string }).nonce = 'global-csp-2';
      const p2 = preloadLightLinkStyles(['/assets/b.css']);
      assert.equal(created.length, 2);
      assert.equal(created[1].nonce, 'global-csp-2');
      created[1].fire('load');
      await p2;
    });
  });

  test('deduplicates against already-present <head> stylesheets using resolved URLs', async () => {
    const { doc, head, created, view } = createLightDoc({
      baseURI: 'https://app.example/routes/home',
      metaNonce: 'n-dedupe',
    });
    const active = new MockLink();
    active.rel = 'stylesheet';
    active.href = 'https://app.example/assets/loaded.css';
    head.appendChild(active);

    const existingPreload = new MockLink();
    existingPreload.rel = 'preload';
    existingPreload.as = 'style';
    existingPreload.href = '/assets/already-preloading.css';
    head.appendChild(existingPreload);

    // Disabled and media="not all" sheets must NOT suppress active preloads.
    const disabled = new MockLink();
    disabled.rel = 'stylesheet';
    disabled.disabled = true;
    disabled.href = 'https://app.example/assets/disabled.css';
    head.appendChild(disabled);

    const staged = new MockLink();
    staged.rel = 'stylesheet';
    staged.media = 'not all';
    staged.href = 'https://app.example/assets/staged.css';
    head.appendChild(staged);

    await withDocument(doc, view, async () => {
      const p = preloadLightLinkStyles([
        '/assets/loaded.css',
        '../assets/loaded.css',
        '/assets/already-preloading.css',
        '/assets/disabled.css',
        '/assets/staged.css',
        '/assets/fresh.css',
      ]);
      assert.deepEqual(
        created.map(l => l.href),
        [
          'https://app.example/assets/disabled.css',
          'https://app.example/assets/staged.css',
          'https://app.example/assets/fresh.css',
        ],
      );
      for (const l of created) l.fire('load');
      await p;
    });
  });

  test('priority="low" uses same-origin non-matching stylesheet warming and skips cross-origin', async () => {
    const { doc, created, view } = createLightDoc({
      baseURI: 'https://app.example/routes/home',
      metaNonce: 'low-nonce',
    });
    await withDocument(doc, view, async () => {
      const p = preloadLightLinkStyles(
        ['/assets/warm.css', 'https://cdn.other.example/remote.css'],
        'low',
      );
      assert.equal(created.length, 1, 'cross-origin low-priority warming is skipped');
      assert.equal(created[0].rel, 'stylesheet', 'low-priority warming avoids rel=preload warnings');
      assert.equal(created[0].media, 'not all');
      assert.equal(created[0].as, '');
      assert.equal(created[0].fetchPriority, 'low');
      assert.equal(created[0].nonce, 'low-nonce');
      created[0].fire('load');
      await p;
      assert.equal(created[0].removed, true, 'ephemeral warmer is removed once settled');
    });
  });
});

describe('Light-DOM link STYLE_WORK guard and CSP nonce', () => {
  test('propagates link.nonce on installed Light-DOM stylesheets and settles STYLE_WORK on load', async () => {
    const { doc, head, view } = createLightDoc({ metaNonce: 'light-mount-nonce' });
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: { card: { kind: 'link', href: '/assets/card.css' } },
      closures: { card: ['card'] },
    }, doc);

    const events: Array<{ host: HTMLElement; state: number; error?: Error }> = [];
    componentStyleRuntime?.og?.((host, state, error) => { events.push({ host, state, error }); });
    try {
      await withDocument(doc, view, async () => {
        const hostA = { localName: 'card-a' } as HTMLElement;
        const hostB = { localName: 'card-b' } as HTMLElement;

        installMountedComponentStyles('card', doc, hostA, 0);
        assert.equal(head.children.length, 1);
        const link = head.children[0];
        assert.equal(link.nonce, 'light-mount-nonce');
        assert.equal(events.length, 1);
        assert.equal(events[0].host, hostA);
        assert.equal(events[0].state, 0);

        // Concurrent second host mounting while the shared link is still pending also waits.
        installMountedComponentStyles('card', doc, hostB, 0);
        assert.equal(head.children.length, 1, 'shared link is not duplicated');
        assert.equal(events.length, 2);
        assert.equal(events[1].host, hostB);
        assert.equal(events[1].state, 0);

        link.fire('load');
        await flushMicrotasks();
        assert.equal(events.length, 4);
        assert.deepEqual(
          events.slice(2).map(e => [e.host, e.state, e.error]),
          [[hostA, 2, undefined], [hostB, 2, undefined]],
        );

        // Third host mounting after load hits the completed fast path with no STYLE_WORK wait.
        const hostC = { localName: 'card-c' } as HTMLElement;
        installMountedComponentStyles('card', doc, hostC, 0);
        assert.equal(events.length, 4);
      });
    } finally {
      componentStyleRuntime?.og?.(undefined);
    }
  });

  test('settles STYLE_WORK with error on Light-DOM link failure and allows clean retry', async () => {
    const { doc, head, view } = createLightDoc({ metaNonce: 'retry-nonce' });
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: { flaky: { kind: 'link', href: '/assets/flaky.css' } },
      closures: { flaky: ['flaky'] },
    }, doc);

    const events: Array<{ state: number; error?: Error }> = [];
    componentStyleRuntime?.og?.((_host, state, error) => { events.push({ state, error }); });
    try {
      await withDocument(doc, view, async () => {
        const host = { localName: 'flaky-host' } as HTMLElement;
        installMountedComponentStyles('flaky', doc, host, 0);
        assert.equal(head.children.length, 1);
        const firstLink = head.children[0];
        firstLink.fire('error');
        await flushMicrotasks();
        assert.equal(firstLink.removed, true, 'failed link is removed from document.head');
        assert.equal(head.children.length, 0);
        assert.equal(events.length, 2);
        assert.equal(events[1].state, 2);
        assert.ok(events[1].error instanceof Error);

        // Subsequent mount re-inserts the stylesheet and succeeds.
        installMountedComponentStyles('flaky', doc, host, 0);
        assert.equal(head.children.length, 1);
        head.children[0].fire('load');
        await flushMicrotasks();
        assert.equal(events.length, 4);
        assert.equal(events[3].state, 2);
        assert.equal(events[3].error, undefined);
      });
    } finally {
      componentStyleRuntime?.og?.(undefined);
    }
  });

  test('cancelling Light-DOM guard on disconnect suppresses late settlement notifications', async () => {
    const { doc, head, view } = createLightDoc();
    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: { transient: { kind: 'link', href: '/assets/transient.css' } },
      closures: { transient: ['transient'] },
    }, doc);

    const events: number[] = [];
    componentStyleRuntime?.og?.((_host, state) => { events.push(state); });
    try {
      await withDocument(doc, view, async () => {
        const host = { localName: 'transient-host' } as HTMLElement;
        installMountedComponentStyles('transient', doc, host, 0);
        assert.deepEqual(events, [0]);
        assert.equal(componentStyleRuntime?.cm?.(null, host), false);
        head.children[0].fire('load');
        await flushMicrotasks();
        assert.deepEqual(events, [0], 'disconnected host receives no late settlement callback');
      });
    } finally {
      componentStyleRuntime?.og?.(undefined);
    }
  });

  test('does not hang STYLE_WORK on pre-existing SSR Light-DOM links that already failed before hydration', async () => {
    const { doc, head, view } = createLightDoc();
    // Simulate an SSR-emitted <link> that already 404'd before hydration:
    // present in document.head with sheet === null and no future load/error event.
    const ssrLink = new MockLink();
    ssrLink.rel = 'stylesheet';
    ssrLink.href = '/assets/ssr-404.css';
    ssrLink.setAttribute('data-webui-resource', 'ssr-404');
    ssrLink.setAttribute('data-webui-strategy', 'link');
    ssrLink.sheet = null;
    head.appendChild(ssrLink);

    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: { 'ssr-404': { kind: 'link', href: '/assets/ssr-404.css' } },
      closures: { 'ssr-404': ['ssr-404'] },
    }, doc);

    const events: number[] = [];
    componentStyleRuntime?.og?.((_host, state) => { events.push(state); });
    try {
      await withDocument(doc, view, async () => {
        const host = { localName: 'ssr-host' } as HTMLElement;
        installMountedComponentStyles('ssr-404', doc, host, 0);
        assert.equal(head.children.length, 1, 'pre-existing SSR marker is reused, not duplicated');
        assert.deepEqual(
          events,
          [],
          'pre-existing SSR link with sheet === null must not register an unresolvable STYLE_WORK wait',
        );
      });
    } finally {
      componentStyleRuntime?.og?.(undefined);
    }
  });

  test('ordinary Light-DOM mount does not join a lazy waiter created for a pre-failed SSR link, but joins lazy client-inserted links', async () => {
    const { doc, head, view } = createLightDoc();
    const ssrLink = new MockLink();
    ssrLink.rel = 'stylesheet';
    ssrLink.href = '/assets/shared-ssr-404.css';
    ssrLink.setAttribute('data-webui-resource', 'shared-ssr');
    ssrLink.setAttribute('data-webui-strategy', 'link');
    ssrLink.sheet = null;
    head.appendChild(ssrLink);

    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: {
        'shared-ssr': { kind: 'link', href: '/assets/shared-ssr-404.css' },
        'shared-client': { kind: 'link', href: '/assets/shared-client.css' },
      },
      closures: {
        'lazy-ssr': ['shared-ssr'],
        'ordinary-ssr': ['shared-ssr'],
        'lazy-client': ['shared-client'],
        'ordinary-client': ['shared-client'],
      },
    }, doc);

    const events: Array<{ host: HTMLElement; state: number; error?: Error }> = [];
    componentStyleRuntime?.og?.((host, state, error) => { events.push({ host, state, error }); });
    try {
      await withDocument(doc, view, async () => {
        // 1. Lazy region activates first on a pre-failed SSR link; ordinary mount must NOT inherit its pending wait.
        const lazySsrHost = { localName: 'lazy-ssr' } as HTMLElement;
        const lazySsrWait = installLazyComponentStyles('lazy-ssr', doc, lazySsrHost);
        assert.ok(lazySsrWait instanceof Promise, 'lazy region awaits the unsettled SSR link');

        const ordinarySsrHost = { localName: 'ordinary-ssr' } as HTMLElement;
        installMountedComponentStyles('ordinary-ssr', doc, ordinarySsrHost, 0);
        assert.deepEqual(
          [...events],
          [],
          'ordinary mount must not join a lazy waiter created for a pre-existing SSR link',
        );

        // 2. Lazy region inserts a brand-new client link; concurrent ordinary mount DOES join its shared waiter.
        const lazyClientHost = { localName: 'lazy-client' } as HTMLElement;
        const lazyClientWait = installLazyComponentStyles('lazy-client', doc, lazyClientHost);
        assert.ok(lazyClientWait instanceof Promise);
        const insertedLink = head.children[1];
        assert.ok(insertedLink);

        const ordinaryClientHost = { localName: 'ordinary-client' } as HTMLElement;
        installMountedComponentStyles('ordinary-client', doc, ordinaryClientHost, 0);
        assert.equal(events.length, 1);
        assert.equal(events[0].host, ordinaryClientHost);
        assert.equal(events[0].state, 0);

        insertedLink.fire('load');
        await lazyClientWait;
        await flushMicrotasks();
        assert.equal(events.length, 2);
        assert.equal(events[1].host, ordinaryClientHost);
        assert.equal(events[1].state, 2);
        assert.equal(events[1].error, undefined);
      });
    } finally {
      componentStyleRuntime?.og?.(undefined);
    }
  });

  test('prepareLightComponentLinks skips standalone member hrefs already covered by an installed bundled chunk in <head>', async () => {
    const { doc, head, view } = createLightDoc();
    const chunkLink = new MockLink();
    chunkLink.rel = 'stylesheet';
    chunkLink.href = '/_chunk-shell-frame0.abc12345.webui.css';
    chunkLink.setAttribute('data-webui-resource', '_chunk-shell-frame0');
    chunkLink.setAttribute('data-webui-strategy', 'link');
    chunkLink.sheet = {} as CSSStyleSheet;
    head.appendChild(chunkLink);

    registerComponentStyles({
      version: 1,
      strategy: 'link',
      resources: {
        '_chunk-shell-frame0': {
          kind: 'link',
          href: '/_chunk-shell-frame0.abc12345.webui.css',
          members: ['o-button', 'o-divider', 'o-menu-item'],
        },
      },
      closures: { 'mail-app': ['_chunk-shell-frame0'] },
    }, doc);

    await withDocument(doc, view, async () => {
      const pending = prepareLightComponentLinks({
        version: 1,
        strategy: 'link',
        resources: {
          'o-divider': { kind: 'link', href: '/o-divider.11111111.webui.css' },
          'o-menu-item': { kind: 'link', href: '/o-menu-item.22222222.webui.css' },
          'fresh-widget': { kind: 'link', href: '/fresh-widget.33333333.webui.css' },
        },
        closures: {
          'o-ribbon::lazy:@5': ['o-divider', 'o-menu-item', 'fresh-widget'],
        },
      });
      const preloads = head.children.filter((l) => l.rel === 'preload');
      assert.deepEqual(
        preloads.map((l) => l.href),
        ['https://app.example/fresh-widget.33333333.webui.css'],
        'chunk members already installed in <head> must never trigger redundant standalone CSS preloads',
      );
      preloads.forEach((l) => l.fire('load'));
      await pending;
    });
  });
});
