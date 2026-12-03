// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';

const SHARED_TAG = 'test-shared-link-card';
const SHARED_COLOR = 'rgb(11, 22, 33)';

async function openFixture(page: Page): Promise<void> {
  await page.goto('/component-link-sharing/fixture.html');
  await page.waitForFunction(() => typeof window.__inspectLinkCards === 'function');
}

async function register(page: Page, tag: string, prepare: boolean): Promise<void> {
  await page.evaluate(
    ([name, warm]) => window.__registerLinkCards?.(name, warm),
    [tag, prepare] as const,
  );
}

/** Mount and inspect in one task, before any frame, load event, or microtask. */
async function mountNow(page: Page, tag: string, count: number) {
  return page.evaluate(([name, total]) => {
    window.__mountLinkCards?.(name, total);
    return window.__inspectLinkCards?.(name);
  }, [tag, count] as const);
}

async function inspect(page: Page, tag: string) {
  return page.evaluate(name => window.__inspectLinkCards?.(name), tag);
}

test.describe('component link sharing', () => {
  test('shares one sheet across a prepared mount pass after one native link', async ({
    page,
  }) => {
    let requests = 0;
    page.on('request', request => {
      if (new URL(request.url()).pathname === '/component-link-sharing/shared.css') {
        requests += 1;
      }
    });
    await openFixture(page);
    await register(page, SHARED_TAG, true);

    // The first root keeps its native link. The second promotes that link's
    // authorized CSSOM once, and every later root adopts the shared sheet
    // without a link, guard, or load wait.
    await expect(mountNow(page, SHARED_TAG, 20)).resolves.toEqual({
      activeLinks: 1,
      adopted: 19,
      cards: 20,
      colors: [SHARED_COLOR],
      distinctSheets: 1,
      guards: 0,
      hidden: 0,
      links: 1,
      sameSheetAsFirstBatch: true,
    });
    expect(requests).toBe(1);
  });

  test('keeps adopting the shared sheet after the preload is released', async ({
    page,
  }) => {
    await openFixture(page);
    await register(page, SHARED_TAG, true);
    await mountNow(page, SHARED_TAG, 2);
    await expect.poll(() => page.evaluate(() => {
      return document.head.querySelectorAll('link[rel="preload"]').length;
    })).toBe(0);

    // A later root's native load is a memory cache hit with no new resource
    // timing entry, so only the shared sheet can style it without a guard.
    const report = await page.evaluate(name => {
      window.__removeLinkCards?.(name);
      window.__mountLinkCards?.(name, 20);
      return window.__inspectLinkCards?.(name);
    }, SHARED_TAG);
    expect(report).toEqual({
      activeLinks: 0,
      adopted: 20,
      cards: 20,
      colors: [SHARED_COLOR],
      distinctSheets: 1,
      guards: 0,
      hidden: 0,
      links: 0,
      sameSheetAsFirstBatch: true,
    });
  });

  test('promotes on the second use after a lone first mount', async ({ page }) => {
    await openFixture(page);
    await register(page, SHARED_TAG, true);

    // A component used once costs no more than its native link.
    await expect(mountNow(page, SHARED_TAG, 1)).resolves.toEqual({
      activeLinks: 1,
      adopted: 0,
      cards: 1,
      colors: [SHARED_COLOR],
      distinctSheets: 0,
      guards: 0,
      hidden: 0,
      links: 1,
      sameSheetAsFirstBatch: true,
    });

    // Later roots promote the first root's loaded link once, using the
    // authorization recorded for the Document's response. The visible first
    // root is never switched.
    await expect(mountNow(page, SHARED_TAG, 2)).resolves.toEqual({
      activeLinks: 1,
      adopted: 2,
      cards: 3,
      colors: [SHARED_COLOR],
      distinctSheets: 1,
      guards: 0,
      hidden: 0,
      links: 1,
      sameSheetAsFirstBatch: true,
    });
  });

  test('promotes from a later root when the first root is gone', async ({ page }) => {
    await openFixture(page);
    await register(page, SHARED_TAG, true);
    await mountNow(page, SHARED_TAG, 1);

    await page.evaluate(name => {
      window.__removeLinkCards?.(name);
      window.__mountLinkCards?.(name, 3);
    }, SHARED_TAG);
    await expect.poll(() => inspect(page, SHARED_TAG)).toMatchObject({
      activeLinks: 0,
      adopted: 3,
      cards: 3,
      colors: [SHARED_COLOR],
      distinctSheets: 1,
      guards: 0,
      hidden: 0,
    });
  });

  test('releases a removed first root when no later root needs its stylesheet', async ({
    page,
  }) => {
    await openFixture(page);
    await register(page, SHARED_TAG, true);
    // The lone first root's loaded link becomes the Document's promotion source.
    await expect(mountNow(page, SHARED_TAG, 1)).resolves.toMatchObject({
      activeLinks: 1,
      adopted: 0,
      cards: 1,
    });

    // The Document-lifetime record must not keep that link, and with it the
    // removed root and host, reachable.
    await page.evaluate(name => {
      const card = document.querySelector(name);
      if (!card) throw new Error(`Missing <${name}>`);
      window.__removedLinkCard = new WeakRef(card);
      window.__removeLinkCards?.(name);
    }, SHARED_TAG);
    const cdp = await page.context().newCDPSession(page);
    await expect.poll(async () => {
      await cdp.send('HeapProfiler.collectGarbage');
      return page.evaluate(() => window.__removedLinkCard?.deref() === undefined);
    }).toBe(true);
  });

  for (const insertionDelay of [0, 20]) {
    test(`shares one sheet among guarded cold mounts once they load${insertionDelay ? ' after slow insertion' : ''}`, async ({ page }) => {
      let releaseStylesheet!: () => void;
      let stylesheetRequested!: () => void;
      const stylesheetGate = new Promise<void>(resolve => {
        releaseStylesheet = resolve;
      });
      const requestSeen = new Promise<void>(resolve => {
        stylesheetRequested = resolve;
      });
      await page.route('**/component-link-sharing/cold.css', async route => {
        stylesheetRequested();
        await stylesheetGate;
        await route.continue();
      });
      await openFixture(page);
      await register(page, 'test-cold-link-card', false);
      if (insertionDelay) {
        await page.evaluate(delay => {
          const insertBefore = Node.prototype.insertBefore;
          Node.prototype.insertBefore = function <T extends Node>(node: T, child: Node | null): T {
            insertBefore.call(this, node, child);
            if (this instanceof ShadowRoot && node instanceof HTMLLinkElement) {
              const end = performance.now() + delay;
              while (performance.now() < end) { /* Model preemption during native insertion. */ }
            }
            return node;
          };
        }, insertionDelay);
      }

      await mountNow(page, 'test-cold-link-card', 5);
      await requestSeen;
      await expect(page.evaluate(async name => {
        await new Promise<void>(resolve =>
          requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
        );
        return window.__inspectLinkCards?.(name);
      }, 'test-cold-link-card')).resolves.toMatchObject({
        activeLinks: 5,
        adopted: 0,
        guards: 5,
        hidden: 5,
      });

      // Every root waits for its own native link. Only roots still hidden by
      // their guard switch to the shared sheet; the first root stays native.
      releaseStylesheet();
      await expect.poll(() => inspect(page, 'test-cold-link-card')).toEqual({
        activeLinks: 1,
        adopted: 4,
        cards: 5,
        colors: ['rgb(44, 55, 66)'],
        distinctSheets: 1,
        guards: 0,
        hidden: 0,
        links: 5,
        sameSheetAsFirstBatch: true,
      });
    });
  }

  test('uses one listener per pending link and removes it on load or error', async ({ page }) => {
    const stylesheetGate = Promise.withResolvers<void>();
    await page.route('**/component-link-sharing/cold.css', async route => {
      await stylesheetGate.promise;
      await route.continue();
    });
    await openFixture(page);
    await register(page, 'test-cold-link-card', false);

    try {
      const observed = await page.evaluate(async () => {
        const prototype = HTMLLinkElement.prototype;
        const add = prototype.addEventListener;
        const remove = prototype.removeEventListener;
        const ownAdd = Object.getOwnPropertyDescriptor(prototype, 'addEventListener');
        const ownRemove = Object.getOwnPropertyDescriptor(prototype, 'removeEventListener');
        const listeners = new Map<HTMLLinkElement, {
          added: Map<string, EventListenerOrEventListenerObject>;
          removed: Set<string>;
        }>();
        Object.defineProperty(prototype, 'addEventListener', {
          configurable: true,
          value(this: HTMLLinkElement, type: string, listener: EventListenerOrEventListenerObject | null,
            options?: boolean | AddEventListenerOptions): void {
            if (!listener) return;
            if (type === 'load' || type === 'error') {
              let record = listeners.get(this);
              if (!record) {
                record = { added: new Map(), removed: new Set() };
                listeners.set(this, record);
              }
              record.added.set(type, listener);
            }
            add.call(this, type, listener, options);
          },
        });
        Object.defineProperty(prototype, 'removeEventListener', {
          configurable: true,
          value(this: HTMLLinkElement, type: string, listener: EventListenerOrEventListenerObject | null,
            options?: boolean | EventListenerOptions): void {
            if (!listener) return;
            listeners.get(this)?.removed.add(type);
            remove.call(this, type, listener, options);
          },
        });
        try {
          window.__mountLinkCards?.('test-cold-link-card', 2);
          const cards = [...document.querySelectorAll('test-cold-link-card')];
          const links = cards.map(card => card.shadowRoot?.querySelector('link'));
          if (links.length !== 2 || !links[0] || !links[1]) {
            throw new Error('Expected two pending stylesheet links');
          }
          links[0].dispatchEvent(new Event('load'));
          links[1].dispatchEvent(new Event('error'));
          await Promise.resolve();
          return links.map((link, index) => {
            const record = link && listeners.get(link);
            return {
              shared: !!record?.added.get('load') &&
                record.added.get('load') === record.added.get('error'),
              removed: [...(record?.removed ?? [])].sort(),
              guarded: cards[index].shadowRoot?.querySelector('style') !== null,
            };
          });
        } finally {
          if (ownAdd) Object.defineProperty(prototype, 'addEventListener', ownAdd);
          else Reflect.deleteProperty(prototype, 'addEventListener');
          if (ownRemove) Object.defineProperty(prototype, 'removeEventListener', ownRemove);
          else Reflect.deleteProperty(prototype, 'removeEventListener');
        }
      });
      expect(observed).toEqual([
        { shared: true, removed: ['error', 'load'], guarded: false },
        { shared: true, removed: ['error', 'load'], guarded: false },
      ]);
    } finally {
      stylesheetGate.resolve();
    }
  });

  test('keeps native links when the stylesheet cannot be promoted', async ({ page }) => {
    await openFixture(page);
    await register(page, 'test-import-link-card', true);

    // Later links for the same URL may load after this task, so each root is
    // guarded until its own native link is ready, then stays native.
    const native = {
      adopted: 0,
      colors: ['rgb(77, 88, 99)'],
      distinctSheets: 0,
      guards: 0,
      hidden: 0,
    };
    await mountNow(page, 'test-import-link-card', 3);
    await expect.poll(() => inspect(page, 'test-import-link-card')).toMatchObject({
      ...native,
      activeLinks: 3,
      links: 3,
    });
    await mountNow(page, 'test-import-link-card', 2);
    await expect.poll(() => inspect(page, 'test-import-link-card')).toMatchObject({
      ...native,
      activeLinks: 5,
      links: 5,
    });
    await expect.poll(() => page.evaluate(() => {
      const card = document.querySelector('test-import-link-card');
      const label = card?.shadowRoot?.querySelector('.label');
      return label ? getComputedStyle(label).fontStyle : null;
    })).toBe('italic');
  });

  test('promotes eagerly for components with their own template styles', async ({
    page,
  }) => {
    await openFixture(page);
    await register(page, 'test-styled-link-card', true);

    // The adopted catalog sheet cascades after the template's <style>, so the
    // first instance adopts it too and every instance keeps the same order.
    await mountNow(page, 'test-styled-link-card', 3);
    await expect.poll(() => inspect(page, 'test-styled-link-card')).toEqual({
      activeLinks: 0,
      adopted: 3,
      cards: 3,
      colors: ['rgb(101, 102, 103)'],
      distinctSheets: 1,
      guards: 0,
      hidden: 0,
      links: 1,
      sameSheetAsFirstBatch: true,
    });
  });

  test('waits for cold component Link guards before $whenRendered() resolves so newly mounted items can receive focus', async ({
    page,
  }) => {
    const stylesheetGate = Promise.withResolvers<void>();
    const requestSeen = Promise.withResolvers<void>();
    await page.route('**/component-link-sharing/cold.css', async route => {
      requestSeen.resolve();
      await stylesheetGate.promise;
      await route.continue();
    });
    await openFixture(page);
    await register(page, 'test-cold-link-card', false);

    await page.evaluate(() => {
      const textarea = document.createElement('textarea');
      textarea.id = 'composer';
      const menu = document.createElement('test-link-menu') as HTMLElement & {
        coldItems: Array<{ id: string }>;
        $whenRendered(): Promise<void>;
      };
      document.body.append(textarea, menu);
      textarea.focus();
      const state = window as unknown as {
        rendered: boolean;
        focusCheck: Promise<{
          visibilities: string[];
          guards: number;
          focusedTag: string | null;
          focusedId: string | null;
          textareaStillFocused: boolean;
        }>;
      };
      state.rendered = false;
      menu.coldItems = [{ id: 'first' }, { id: 'second' }, { id: 'third' }];
      state.focusCheck = menu.$whenRendered().then(() => {
        state.rendered = true;
        const items = [...menu.shadowRoot!.querySelectorAll<HTMLElement>('test-cold-link-card')];
        const first = items[0];
        first.focus();
        return {
          visibilities: items.map(item => getComputedStyle(item).visibility),
          guards: items.reduce(
            (count, item) => count + item.shadowRoot!.querySelectorAll('style').length,
            0,
          ),
          focusedTag: menu.shadowRoot!.activeElement?.localName ?? null,
          focusedId: menu.shadowRoot!.activeElement?.getAttribute('data-id') ?? null,
          textareaStillFocused: document.activeElement === textarea,
        };
      });
    });

    await requestSeen.promise;
    await page.evaluate(async () => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
    });
    expect(await page.evaluate(() => (window as unknown as { rendered: boolean }).rendered)).toBe(false);

    stylesheetGate.resolve();
    const result = await page.evaluate(() => (window as unknown as {
      focusCheck: Promise<{
        visibilities: string[];
        guards: number;
        focusedTag: string | null;
        focusedId: string | null;
        textareaStillFocused: boolean;
      }>;
    }).focusCheck);
    expect(result).toEqual({
      visibilities: ['visible', 'visible', 'visible'],
      guards: 0,
      focusedTag: 'test-cold-link-card',
      focusedId: 'first',
      textareaStillFocused: false,
    });
  });

  test('waits for unpromotable native-only Link guards on reopen/filter before $whenRendered() resolves', async ({
    page,
  }) => {
    let holdRequests = false;
    let releaseSecondBatch!: () => void;
    let secondBatchRequested!: () => void;
    const secondBatchGate = new Promise<void>(resolve => { releaseSecondBatch = resolve; });
    const secondBatchSeen = new Promise<void>(resolve => { secondBatchRequested = resolve; });
    await page.route('**/component-link-sharing/import.css', async route => {
      if (holdRequests) {
        secondBatchRequested();
        await secondBatchGate;
      }
      const response = await route.fetch();
      await route.fulfill({
        response,
        headers: {
          ...response.headers(),
          'cache-control': 'no-store',
        },
      });
    });
    await openFixture(page);
    await register(page, 'test-import-link-card', false);

    // Mount once so import.css (@import) is classified as unpromotable (native-only).
    await page.evaluate(async () => {
      const textarea = document.createElement('textarea');
      textarea.id = 'composer';
      const menu = document.createElement('test-link-menu') as HTMLElement & {
        importItems: Array<{ id: string }>;
        $whenRendered(): Promise<void>;
      };
      document.body.append(textarea, menu);
      menu.importItems = [{ id: 'seed' }];
      await menu.$whenRendered();
      menu.importItems = [];
      await menu.$whenRendered();
    });

    holdRequests = true;
    await page.evaluate(() => {
      const textarea = document.getElementById('composer') as HTMLTextAreaElement;
      const menu = document.querySelector('test-link-menu') as HTMLElement & {
        importItems: Array<{ id: string }>;
        $whenRendered(): Promise<void>;
      };
      textarea.focus();
      const state = window as unknown as {
        rendered: boolean;
        focusCheck: Promise<{ visibility: string; focusedId: string | null }>;
      };
      state.rendered = false;
      menu.importItems = [{ id: 'filtered-1' }, { id: 'filtered-2' }];
      state.focusCheck = menu.$whenRendered().then(() => {
        state.rendered = true;
        const first = menu.shadowRoot!.querySelector<HTMLElement>('test-import-link-card')!;
        first.focus();
        return {
          visibility: getComputedStyle(first).visibility,
          focusedId: menu.shadowRoot!.activeElement?.getAttribute('data-id') ?? null,
        };
      });
    });

    await secondBatchSeen;
    await page.evaluate(async () => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
    });
    expect(await page.evaluate(() => (window as unknown as { rendered: boolean }).rendered)).toBe(false);

    releaseSecondBatch();
    const result = await page.evaluate(() => (window as unknown as {
      focusCheck: Promise<{ visibility: string; focusedId: string | null }>;
    }).focusCheck);
    expect(result).toEqual({ visibility: 'visible', focusedId: 'filtered-1' });
  });

  test('rejects $whenRendered() on component Link load failure while releasing the guard visibly', async ({
    page,
  }) => {
    const stylesheetGate = Promise.withResolvers<void>();
    await page.route('**/component-link-sharing/cold.css', async route => {
      await stylesheetGate.promise;
      await route.fulfill({ status: 404, body: 'not found', contentType: 'text/plain' });
    });
    await openFixture(page);
    await register(page, 'test-cold-link-card', false);

    await page.evaluate(() => {
      const menu = document.createElement('test-link-menu') as HTMLElement & {
        coldItems: Array<{ id: string }>;
        $whenRendered(): Promise<void>;
      };
      document.body.append(menu);
      menu.coldItems = [{ id: 'broken' }];
      const state = window as unknown as {
        outcome: Promise<{
          rejected: boolean;
          message: string;
          visibility: string;
          guards: number;
          laterSucceeded: boolean;
        }>;
      };
      state.outcome = menu.$whenRendered().then(
        () => ({ rejected: false, message: '', visibility: '', guards: -1, laterSucceeded: false }),
        async (error: unknown) => {
          const item = menu.shadowRoot!.querySelector<HTMLElement>('test-cold-link-card')!;
          const visibility = getComputedStyle(item).visibility;
          const guards = item.shadowRoot!.querySelectorAll('style').length;
          await menu.$whenRendered();
          return {
            rejected: true,
            message: error instanceof Error ? error.message : String(error),
            visibility,
            guards,
            laterSucceeded: true,
          };
        },
      );
    });

    stylesheetGate.resolve();
    const outcome = await page.evaluate(() => (window as unknown as {
      outcome: Promise<{
        rejected: boolean;
        message: string;
        visibility: string;
        guards: number;
        laterSucceeded: boolean;
      }>;
    }).outcome);
    expect(outcome.rejected).toBe(true);
    expect(outcome.message).toContain('cold.css');
    expect(outcome.visibility).toBe('visible');
    expect(outcome.guards).toBe(0);
    expect(outcome.laterSucceeded).toBe(true);
  });

  test('retires pending component Link guards on structural removal and abandons on disconnect', async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on('pageerror', error => { errors.push(error.message); });
    const stylesheetGate = Promise.withResolvers<void>();
    await page.route('**/component-link-sharing/cold.css', async route => {
      await stylesheetGate.promise;
      await route.continue();
    });
    await openFixture(page);
    await register(page, 'test-cold-link-card', false);

    try {
      const result = await page.evaluate(async () => {
        const menu = document.createElement('test-link-menu') as HTMLElement & {
          coldItems: Array<{ id: string }>;
          $whenRendered(): Promise<void>;
        };
        document.body.append(menu);
        // 1. Structural removal retires the pending link guard and cleans up its guard/listeners.
        menu.coldItems = [{ id: 'temp' }];
        await Promise.resolve();
        const removedItem = menu.shadowRoot!.querySelector<HTMLElement>('test-cold-link-card')!;
        const hadGuardBeforeRemove = removedItem.shadowRoot!.querySelectorAll('style').length === 1;
        menu.coldItems = [];
        await menu.$whenRendered();
        await Promise.resolve();
        const afterRemovalCount = menu.shadowRoot!.querySelectorAll('test-cold-link-card').length;
        const guardCleanedUpAfterDestroy = removedItem.shadowRoot!.querySelectorAll('style').length === 0;

        // 2. Root disconnect abandons pending await without resuming or rejecting.
        menu.coldItems = [{ id: 'abandoned' }];
        let staleEffects = 0;
        void (async () => {
          await menu.$whenRendered();
          staleEffects++;
        })();
        await Promise.resolve();
        menu.remove();
        await new Promise(resolve => setTimeout(resolve, 0));
        return { afterRemovalCount, hadGuardBeforeRemove, guardCleanedUpAfterDestroy, staleEffects };
      });
      expect(result).toEqual({
        afterRemovalCount: 0,
        hadGuardBeforeRemove: true,
        guardCleanedUpAfterDestroy: true,
        staleEffects: 0,
      });
      expect(errors).toEqual([]);
    } finally {
      stylesheetGate.resolve();
    }
  });

  test('promoted shared component Links stay synchronous without guards on $whenRendered()', async ({
    page,
  }) => {
    await openFixture(page);
    await register(page, 'test-shared-link-card', true);
    await mountNow(page, 'test-shared-link-card', 2);

    const result = await page.evaluate(async () => {
      const menu = document.createElement('test-link-menu') as HTMLElement & {
        sharedItems: Array<{ id: string }>;
        $whenRendered(): Promise<void>;
      };
      document.body.append(menu);
      menu.sharedItems = [{ id: 'a' }, { id: 'b' }];
      await menu.$whenRendered();
      const items = [...menu.shadowRoot!.querySelectorAll<HTMLElement>('test-shared-link-card')];
      items[0].focus();
      return {
        count: items.length,
        guards: items.reduce((n, item) => n + item.shadowRoot!.querySelectorAll('style').length, 0),
        links: items.reduce((n, item) => n + item.shadowRoot!.querySelectorAll('link').length, 0),
        adopted: items.map(item => item.shadowRoot!.adoptedStyleSheets.length),
        visibility: getComputedStyle(items[0]).visibility,
        focusedId: menu.shadowRoot!.activeElement?.getAttribute('data-id') ?? null,
      };
    });
    expect(result).toEqual({
      count: 2,
      guards: 0,
      links: 0,
      adopted: [1, 1],
      visibility: 'visible',
      focusedId: 'a',
    });
  });
});
