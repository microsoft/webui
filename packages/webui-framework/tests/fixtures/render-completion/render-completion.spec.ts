// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';

type RenderHost = HTMLElement & {
  value: string;
  $whenRendered(): Promise<void>;
  $whenRendered<T>(callback: () => T): Promise<Awaited<T> | undefined>;
  captureInChanged: boolean;
  throwInChanged: boolean;
  pending: Promise<void> | undefined;
  rows: Array<{ id: string; value: string }>;
  complexRows: Array<{ id: string; value: string }>;
  showUnloaded: boolean;
  note: string;
  html: string;
};

test('a reactive assignment and completion are sufficient to focus a revealed ref', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  await expect(page.getByRole('button', { name: 'Continue', exact: true })).toHaveCount(0);
  await page.getByRole('button', { name: 'Show action', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Continue', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Continue', exact: true })).toBeFocused();
});

test('SSR property seeding does not block completion on a defined scriptless child', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/render-completion/fixture.html');
  await page.evaluate(async () => { await customElements.whenDefined('test-completion-list'); });

  const parent = page.locator('test-completion-notice');
  const items = parent.getByRole('listitem');
  await expect(items).toHaveText(['First', 'Second']);
  await parent.getByRole('button', { name: 'Show notice' }).click();
  await expect(parent.getByRole('status')).toHaveText('Notice');
  await parent.evaluate(async element => {
    const completion = (element as HTMLElement & { completion?: Promise<void> }).completion;
    if (!completion) throw new Error('The click did not request render completion');
    await completion;
  });
  await expect(items).toHaveText(['First', 'Second']);
  expect(errors).toEqual([]);
});

test('the first live property write supersedes scriptless SSR property seeding', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  await page.evaluate(async () => { await customElements.whenDefined('test-completion-list'); });

  const parent = page.locator('test-completion-notice');
  const items = await parent.evaluate(async element => {
    const host = element as HTMLElement & { items: string[]; $whenRendered(): Promise<void> };
    host.items = ['Updated'];
    await host.$whenRendered();
    const list = host.shadowRoot!.querySelector('test-completion-list')!;
    return Array.from(list.shadowRoot!.querySelectorAll('li'), item => item.textContent);
  });
  expect(items).toEqual(['Updated']);
});

test('$whenRendered resolves in hydratedCallback and Changed when a child is defined before its parent', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    type Outcome = { ok: true } | { ok: false; name: string; message: string };
    const parent = document.querySelector<HTMLElement & {
      hydratedCompletion?: Promise<Outcome>;
      $whenRendered(): Promise<void>;
    }>('test-completion-early-parent')!;
    const child = parent.shadowRoot!.querySelector<HTMLElement & {
      label: string;
      hydratedCompletion?: Promise<Outcome>;
      changedCompletion?: Promise<Outcome>;
    }>('test-completion-early-child')!;

    const parentHydrated = await parent.hydratedCompletion;
    const childHydrated = await child.hydratedCompletion;
    const childChanged = await child.changedCompletion;
    return {
      parentHydrated,
      childHydrated,
      childChanged,
      label: child.label,
      text: child.shadowRoot!.querySelector('span')!.textContent,
    };
  });

  expect(result).toEqual({
    parentHydrated: { ok: true },
    childHydrated: { ok: true },
    childChanged: { ok: true },
    label: 'server',
    text: 'server',
  });
  expect(errors).toEqual([]);
});

test('SSR seeding to a lazy child defined before its parent does not block completion, and activation unblocks before hydratedCallback', async ({ page }) => {
  await page.addInitScript(() => {
    type ObserverRecord = {
      callback: IntersectionObserverCallback;
      elements: Set<Element>;
    };
    const records: ObserverRecord[] = [];
    (window as unknown as { __triggerLazyIntersect?: (target: Element) => void }).__triggerLazyIntersect =
      (target: Element) => {
        for (const record of records) {
          if (!record.elements.has(target)) continue;
          record.callback(
            [{
              target,
              isIntersecting: true,
              intersectionRatio: 1,
              time: performance.now(),
            } as IntersectionObserverEntry],
            {} as IntersectionObserver,
          );
        }
      };
    Object.defineProperty(window, 'IntersectionObserver', {
      value: class {
        private readonly record: ObserverRecord;
        constructor(callback: IntersectionObserverCallback) {
          this.record = { callback, elements: new Set() };
          records.push(this.record);
        }
        observe(target: Element): void { this.record.elements.add(target); }
        unobserve(target: Element): void { this.record.elements.delete(target); }
        disconnect(): void { this.record.elements.clear(); }
      },
    });
  });

  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    type Outcome = { ok: true } | { ok: false; name: string; message: string };
    const parent = document.querySelector<HTMLElement & {
      hydratedCompletion?: Promise<Outcome>;
      $whenRendered(): Promise<void>;
    }>('test-completion-early-parent')!;
    const lazy = parent.shadowRoot!.querySelector<HTMLElement & {
      note: string;
      hydratedCompletion?: Promise<Outcome>;
    }>('test-completion-early-lazy')!;

    const parentHydrated = await parent.hydratedCompletion;
    // Dormant lazy child received only SSR seeding, so parent completion resolves.
    await parent.$whenRendered();

    // A genuine live write while dormant still blocks completion.
    lazy.note = 'changed while dormant';
    let blockedWhileDormant = false;
    try {
      await parent.$whenRendered();
    } catch (error) {
      blockedWhileDormant = error instanceof DOMException && error.name === 'InvalidStateError';
    }

    // Activating the lazy child must unblock it before hydratedCallback() runs.
    (window as unknown as { __triggerLazyIntersect(target: Element): void }).__triggerLazyIntersect(lazy);
    const lazyHydrated = await lazy.hydratedCompletion;
    await parent.$whenRendered();

    return {
      parentHydrated,
      blockedWhileDormant,
      lazyHydrated,
      text: (lazy.shadowRoot ?? lazy).querySelector('span')!.textContent,
    };
  });

  expect(result).toEqual({
    parentHydrated: { ok: true },
    blockedWhileDormant: true,
    lazyHydrated: { ok: true },
    text: 'changed while dormant',
  });
  expect(errors).toEqual([]);
});

test('a scriptless child defined before its parent stays dormant through SSR seeding and wakes on live writes', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/render-completion/fixture.html');
  await page.evaluate(async () => {
    await customElements.whenDefined('test-completion-list');
    (window as unknown as { __defineCompletionLateParent(): void }).__defineCompletionLateParent();
  });

  const result = await page.evaluate(async () => {
    const parent = document.querySelector<HTMLElement & {
      items: string[];
      $whenRendered(): Promise<void>;
    }>('test-completion-late-parent')!;
    const list = parent.shadowRoot!.querySelector('test-completion-list')!;
    const dormantBeforeLiveWrite = list.shadowRoot!.innerHTML.includes('<!--/wr-->');

    await parent.$whenRendered();
    parent.items = ['Updated'];
    await parent.$whenRendered();

    return {
      dormantBeforeLiveWrite,
      hydratedAfterLiveWrite: !list.shadowRoot!.innerHTML.includes('<!--/wr-->'),
      items: Array.from(list.shadowRoot!.querySelectorAll('li'), item => item.textContent),
    };
  });

  expect(result).toEqual({
    dormantBeforeLiveWrite: true,
    hydratedAfterLiveWrite: true,
    items: ['Updated'],
  });
  expect(errors).toEqual([]);
});

test('parent hydratedCallback $whenRendered resolves after live writes to a barrier-deferred child, and rejects for a lazy child', async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as unknown as {
      __beforeEarlyParentDefine?: () => void;
      __onEarlyParentHydrated?: (parent: HTMLElement & {
        earlyChild: HTMLElement & { label: string };
        $whenRendered(): Promise<void>;
      }) => Promise<void>;
    };
    win.__beforeEarlyParentDefine = () => {
      const parent = document.querySelector('test-completion-early-parent')!;
      const child = parent.shadowRoot!.querySelector<HTMLElement & { label: string }>('test-completion-early-child')!;
      child.label = 'before-parent-defined';
    };
    win.__onEarlyParentHydrated = (parent) => {
      const wait = parent.$whenRendered();
      parent.earlyChild.label = 'from-parent-hydrated';
      return wait;
    };
  });
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/render-completion/fixture.html');

  const resolved = await page.evaluate(async () => {
    type Outcome = { ok: true } | { ok: false; name: string; message: string };
    const parent = document.querySelector<HTMLElement & {
      hydratedCompletion?: Promise<Outcome>;
      hookCompletion?: Promise<Outcome>;
    }>('test-completion-early-parent')!;
    const child = parent.shadowRoot!.querySelector<HTMLElement & { label: string }>('test-completion-early-child')!;
    return {
      hookCompletion: await parent.hookCompletion,
      hydratedCompletion: await parent.hydratedCompletion,
      label: child.label,
      text: child.shadowRoot!.querySelector('span')!.textContent,
    };
  });
  expect(resolved).toEqual({
    hookCompletion: { ok: true },
    hydratedCompletion: { ok: true },
    label: 'from-parent-hydrated',
    text: 'from-parent-hydrated',
  });
  expect(errors).toEqual([]);

  // Now verify a live write to a lazy child inside parent.hydratedCallback still rejects.
  const lazyPage = await page.context().newPage();
  try {
    await lazyPage.addInitScript(() => {
      Object.defineProperty(window, 'IntersectionObserver', {
        value: class { observe(): void {} unobserve(): void {} disconnect(): void {} },
      });
      const win = window as unknown as {
        __onEarlyParentHydrated?: (parent: HTMLElement & {
          earlyLazy: HTMLElement & { note: string };
          $whenRendered(): Promise<void>;
        }) => Promise<void>;
      };
      win.__onEarlyParentHydrated = (parent) => {
        const wait = parent.$whenRendered();
        parent.earlyLazy.note = 'lazy-write-in-hydrated';
        return wait;
      };
    });
    await lazyPage.goto('/render-completion/fixture.html');
    const lazyResult = await lazyPage.evaluate(async () => {
      type Outcome = { ok: true } | { ok: false; name: string; message: string };
      const parent = document.querySelector<HTMLElement & {
        hydratedCompletion?: Promise<Outcome>;
        hookCompletion?: Promise<Outcome>;
      }>('test-completion-early-parent')!;
      return {
        hook: await parent.hookCompletion,
        hydrated: await parent.hydratedCompletion,
      };
    });
    expect(lazyResult).toMatchObject({
      hook: { ok: false, name: 'InvalidStateError' },
      hydrated: { ok: false, name: 'InvalidStateError' },
    });
  } finally {
    await lazyPage.close();
  }
});

test('a live write before a scriptless static host upgrades activates it and unblocks completion', async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as unknown as { __afterStartRuntime?: () => void };
    win.__afterStartRuntime = () => {
      const notice = document.querySelector<HTMLElement & { items: string[] }>('test-completion-notice')!;
      notice.items = ['Early live update'];
    };
  });
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/render-completion/fixture.html');
  await page.evaluate(async () => { await customElements.whenDefined('test-completion-list'); });

  const result = await page.evaluate(async () => {
    const notice = document.querySelector<HTMLElement & {
      $whenRendered(): Promise<void>;
    }>('test-completion-notice')!;
    const list = notice.shadowRoot!.querySelector('test-completion-list')!;
    await notice.$whenRendered();
    return {
      hydrated: !list.shadowRoot!.innerHTML.includes('<!--/wr-->'),
      items: Array.from(list.shadowRoot!.querySelectorAll('li'), item => item.textContent),
    };
  });
  expect(result).toEqual({
    hydrated: true,
    items: ['Early live update'],
  });
  expect(errors).toEqual([]);
});

test('only completion is exposed as a public rendering control', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const controls = await page.evaluate(() => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    return {
      completion: typeof root.$whenRendered,
      update: '$update' in root,
      flush: '$flushUpdates' in root,
    };
  });
  expect(controls).toEqual({ completion: 'function', update: false, flush: false });
});

test('one completion includes affected nested Shadow and Light updates', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.value = '7';
    await root.$whenRendered();
    const child = root.shadowRoot!.querySelector('test-completion-child')!;
    return {
      child: child.shadowRoot!.querySelector('.value')!.textContent,
      leaf: child.shadowRoot!.querySelector('.action')!.textContent,
      disabled: child.shadowRoot!.querySelector<HTMLButtonElement>('.action')!.disabled,
    };
  });
  expect(result).toEqual({ child: '8', leaf: '8', disabled: false });
});

test('a pending descendant is captured even when the root has no update', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const value = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<RenderHost>('test-completion-child')!;
    child.value = '12';
    await root.$whenRendered();
    return child.shadowRoot!.querySelector('.action')!.textContent;
  });
  expect(value).toBe('13');
});

for (const observed of [false, true]) {
  test(`complex parent bindings coalesce into one child render with completion=${observed}`, async ({ page }) => {
    await page.goto('/render-completion/fixture.html');
    const result = await page.evaluate(async observed => {
      const root = document.querySelector<RenderHost>('test-completion-root')!;
      root.rows = [];
      root.complexRows = [{ id: 'complex', value: '1' }];
      await root.$whenRendered();
      const child = root.shadowRoot!.querySelector<RenderHost>('[data-row="complex"]')!;
      let prototype = Object.getPrototypeOf(child) as object | null;
      let render: symbol | undefined;
      while (prototype && !render) {
        render = Object.getOwnPropertySymbols(prototype).find(key => key.description === 'render');
        prototype = Object.getPrototypeOf(prototype) as object | null;
      }
      if (!render) throw new Error('render hook not found');
      const target = child as RenderHost & Record<symbol, () => void>;
      const original = target[render];
      let renders = 0;
      target[render] = function (): void {
        renders++;
        original.call(this);
      };
      try {
        root.complexRows = [{ id: 'complex', value: '7' }];
        if (observed) await root.$whenRendered();
        else {
          await Promise.resolve();
          await Promise.resolve();
          await Promise.resolve();
        }
        return {
          renders,
          label: child.shadowRoot!.querySelector('.label')!.textContent,
          leaf: child.shadowRoot!.querySelector('.action')!.textContent,
        };
      } finally {
        delete target[render];
      }
    }, observed);
    expect(result).toEqual({ renders: 1, label: '7', leaf: '8' });
  });
}

test('a request from Changed includes the setter trailing that callback', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const value = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.captureInChanged = true;
    root.value = '20';
    await root.pending;
    const child = root.shadowRoot!.querySelector('test-completion-child')!;
    return child.shadowRoot!.querySelector('.action')!.textContent;
  });
  expect(value).toBe('21');
});

test('the first boundary can open inside an otherwise unobserved parent render', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const value = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<RenderHost>('test-completion-child')!;
    child.captureInChanged = true;
    root.value = '50';
    await Promise.resolve();
    if (!child.pending) throw new Error('the parent render did not open a child boundary');
    await child.pending;
    return child.shadowRoot!.querySelector('.action')!.textContent;
  });
  expect(value).toBe('51');
});

test('callback failure rejects a requested boundary without swallowing the error', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.captureInChanged = true;
    root.throwInChanged = true;
    let thrown: unknown;
    try { root.value = '20'; } catch (error) { thrown = error; }
    try {
      await root.pending;
      return false;
    } catch (error) {
      return error === thrown && error instanceof Error && error.message === 'test callback failed';
    }
  });
  expect(result).toBe(true);
});

test('slotted descendant updates are included', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const child = document.createElement('test-completion-child') as RenderHost;
    root.appendChild(child);
    child.value = '30';
    await root.$whenRendered();
    return {
      slotted: child.assignedSlot !== null,
      value: child.shadowRoot!.querySelector('.action')!.textContent,
    };
  });
  expect(result).toEqual({ slotted: true, value: '31' });
});

for (const mode of ['open', 'closed'] as const) {
  test(`a late ${mode} shadow root participates in overlapping completion scopes`, async ({ page }) => {
    await page.goto('/render-completion/fixture.html');
    const result = await page.evaluate(async mode => {
      const host = document.createElement('test-completion-leaf') as RenderHost;
      document.body.appendChild(host);
      await host.$whenRendered();
      const outer = host.$whenRendered();
      const shadow = host.attachShadow({ mode });
      const child = document.createElement('test-completion-child') as RenderHost;
      shadow.appendChild(child);
      child.captureInChanged = true;
      child.value = '105';
      const inner = child.$whenRendered();
      await Promise.all([outer, inner, child.pending]);
      const value = child.shadowRoot!.querySelector('.action')!.textContent;
      child.value = '106';
      const moving = host.$whenRendered();
      let settled = false;
      void moving.then(() => { settled = true; }, () => { settled = true; });
      document.body.appendChild(child);
      await child.$whenRendered();
      return { value, settled };
    }, mode);
    expect(result).toEqual({ value: '106', settled: false });
  });
}

test('nested light descendants and slot fallback retain rendered ownership', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const values = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const wrapper = document.createElement('section');
    const child = document.createElement('test-completion-child') as RenderHost;
    wrapper.appendChild(child);
    root.appendChild(wrapper);
    if (!wrapper.assignedSlot || child.assignedSlot) throw new Error('Expected nested slotted light DOM');
    child.value = '60';
    await root.$whenRendered();
    const slotted = child.shadowRoot!.querySelector('.action')!.textContent;
    wrapper.remove();
    root.shadowRoot!.querySelector('slot')!.appendChild(child);
    child.value = '70';
    await root.$whenRendered();
    return [slotted, child.shadowRoot!.querySelector('.action')!.textContent];
  });
  expect(values).toEqual(['61', '71']);
});

test('slot redistribution abandons changed ownership without disconnection', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const settled = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const outer = document.createElement('section');
    document.body.appendChild(outer);
    outer.attachShadow({ mode: 'open' }).appendChild(root);
    const slot = document.createElement('slot');
    root.appendChild(slot);
    const child = document.createElement('test-completion-child') as RenderHost;
    outer.appendChild(child);
    if (child.assignedSlot !== slot) throw new Error('Expected an outer-owned slot inside the scope');
    child.value = '80';
    const waiting = root.$whenRendered();
    let settled = false;
    void waiting.then(() => { settled = true; }, () => { settled = true; });
    slot.name = 'elsewhere';
    if (!child.isConnected || child.assignedSlot) throw new Error('Expected redistribution without removal');
    await child.$whenRendered();
    return settled;
  });
  expect(settled).toBe(false);
});

test('completion follows adopted components through an iframe document', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const value = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const frame = document.createElement('iframe');
    document.body.appendChild(frame);
    frame.contentDocument!.body.appendChild(root);
    root.value = '90';
    await root.$whenRendered();
    return root.shadowRoot!.querySelector('test-completion-child')!
      .shadowRoot!.querySelector('.action')!.textContent;
  });
  expect(value).toBe('91');
});

test('list removal permits application-selected focus after descendant completion', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const removed = root.shadowRoot!.querySelector<RenderHost>('[data-row="b"]')!;
    removed.shadowRoot!.querySelector<HTMLButtonElement>('.action')!.focus();
    removed.value = '40';
    root.rows = [{ id: 'a', value: '1' }, { id: 'c', value: '5' }];
    await root.$whenRendered();
    const target = root.shadowRoot!.querySelector('[data-row="c"]')!;
    const button = target.shadowRoot!.querySelector<HTMLButtonElement>('.action')!;
    button.focus();
    return {
      ids: Array.from(root.shadowRoot!.querySelectorAll('[data-row]'), el => el.getAttribute('data-row')),
      value: button.textContent,
      focused: target.shadowRoot!.activeElement === button,
    };
  });
  expect(result).toEqual({ ids: ['a', 'c'], value: '6', focused: true });
});

test('completion does not move focus that the user moved elsewhere', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const focused = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.rows = [{ id: 'c', value: '5' }];
    const waiting = root.$whenRendered();
    const outside = document.querySelector<HTMLButtonElement>('#outside')!;
    outside.focus();
    await waiting;
    return document.activeElement === outside;
  });
  expect(focused).toBe(true);
});

test('raw HTML disposal retires captured WebUI work', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const removed = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.html = '<test-completion-child value="2"></test-completion-child>';
    await root.$whenRendered();
    const child = root.shadowRoot!.querySelector<RenderHost>('.raw test-completion-child')!;
    root.html = '';
    child.value = '10';
    await root.$whenRendered();
    return !child.isConnected && root.shadowRoot!.querySelector('.raw')!.textContent === '';
  });
  expect(removed).toBe(true);
});

for (const reconnect of ['same-turn', 'after-teardown'] as const) {
  test(`plain await is abandoned on disconnect and a new wait works on ${reconnect} reconnect`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', error => { errors.push(error.message); });
    await page.goto('/render-completion/fixture.html');
    const result = await page.evaluate(async reconnect => {
      const root = document.querySelector<RenderHost>('test-completion-root')!;
      let staleEffects = 0;
      // Intentionally no catch: ordinary teardown must not reject an async caller.
      void (async () => {
        root.value = '2';
        await root.$whenRendered();
        staleEffects++;
        document.querySelector<HTMLButtonElement>('#outside')!.focus();
      })();
      root.remove();
      if (reconnect === 'after-teardown') {
        await new Promise(resolve => setTimeout(resolve, 0));
      }
      document.body.appendChild(root);
      root.value = '9';
      await root.$whenRendered();
      await new Promise(resolve => setTimeout(resolve, 0));
      return {
        staleEffects,
        leaf: root.shadowRoot!.querySelector('test-completion-child')!
          .shadowRoot!.querySelector('.action')!.textContent,
      };
    }, reconnect);
    expect(result).toEqual({ staleEffects: 0, leaf: '10' });
    expect(errors).toEqual([]);
  });
}

test('a removed child abandons its own wait while the parent completes structural disposal', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<RenderHost>('[data-row="b"]')!;
    let staleEffects = 0;
    root.rows = [{ id: 'a', value: '7' }];
    void (async () => {
      child.value = '42';
      await child.$whenRendered();
      staleEffects++;
    })();
    await root.$whenRendered();
    await new Promise(resolve => setTimeout(resolve, 0));
    return {
      staleEffects,
      rows: root.shadowRoot!.querySelectorAll('[data-row]').length,
      removed: !child.isConnected,
    };
  });
  expect(result).toEqual({ staleEffects: 0, rows: 1, removed: true });
  expect(errors).toEqual([]);
});

test('plain await while detached cannot resume after reconnect', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');
  const staleEffects = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.remove();
    let effects = 0;
    void (async () => {
      await root.$whenRendered();
      effects++;
    })();
    document.body.appendChild(root);
    await root.$whenRendered();
    await new Promise(resolve => setTimeout(resolve, 0));
    return effects;
  });
  expect(staleEffects).toBe(0);
  expect(errors).toEqual([]);
});

test('newly affected unloaded work rejects, and a later ready boundary succeeds', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.showUnloaded = true;
    let rejected = false;
    try { await root.$whenRendered(); } catch (error) {
      rejected = error instanceof DOMException && error.name === 'InvalidStateError';
    }
    window.__defineCompletionUnloaded!();
    await root.$whenRendered();
    return {
      rejected,
      text: root.shadowRoot!.querySelector('test-completion-unloaded span')!.textContent,
    };
  });
  expect(result).toEqual({ rejected: true, text: 'loaded' });
});

test('untouched lazy descendants do not wait; retained affected writes reject', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, 'IntersectionObserver', {
      value: class {
        observe(): void {}
        unobserve(): void {}
        disconnect(): void {}
      },
    });
  });
  await page.goto('/render-completion/fixture.html');
  const rejected = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    await root.$whenRendered();
    const lazy = root.shadowRoot!.querySelector<RenderHost>('test-completion-lazy')!;
    lazy.note = 'changed while dormant';
    try {
      await root.$whenRendered();
      return false;
    } catch (error) {
      return error instanceof DOMException && error.name === 'InvalidStateError';
    }
  });
  expect(rejected).toBe(true);
});

async function guardStyles(page: Page): Promise<void> {
  await page.route('**/css-link/fixture.html', async route => {
    const response = await route.fetch();
    await route.fulfill({
      response,
      headers: {
        ...response.headers(),
        'content-security-policy':
          "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'",
      },
    });
  });
}

test('teardown abandons plain await while a descendant mount is waiting for styles', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await guardStyles(page);
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  await page.route('**/child.css', async route => {
    await gate;
    await route.continue();
  });
  await page.goto('/css-link/fixture.html', { waitUntil: 'domcontentloaded' });
  await page.evaluate(() => {
    const root = document.querySelector<RenderHost>('test-link-host')!;
    root.shadowRoot!.querySelector('.slot')!.appendChild(document.createElement('test-link-child'));
    const state = window as unknown as { staleEffects: number };
    state.staleEffects = 0;
    void (async () => {
      await root.$whenRendered();
      state.staleEffects++;
    })();
    root.remove();
  });
  release();
  await page.evaluate(async () => {
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  expect(await page.evaluate(() => (window as unknown as { staleEffects: number }).staleEffects)).toBe(0);
  expect(errors).toEqual([]);
});

for (const failed of [false, true]) {
  test(`started stylesheet-gated mounts ${failed ? 'reject failures' : 'wait for DOM insertion'}`, async ({ page }) => {
    await guardStyles(page);
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    await page.route('**/child.css', async route => {
      await gate;
      if (failed) await route.fulfill({ status: 404, body: 'not found' });
      else await route.continue();
    });
    await page.goto('/css-link/fixture.html', { waitUntil: 'domcontentloaded' });
    await page.evaluate(() => {
      const root = document.querySelector<RenderHost>('test-link-host')!;
      root.shadowRoot!.querySelector('.slot')!.appendChild(document.createElement('test-link-child'));
      const state = window as unknown as {
        completionFinished: boolean;
        completionResult: Promise<{ failed: boolean; hasContent: boolean }>;
      };
      state.completionFinished = false;
      state.completionResult = root.$whenRendered().then(
        () => {
          state.completionFinished = true;
          const child = root.shadowRoot!.querySelector('test-link-child')!;
          return { failed: false, hasContent: child.shadowRoot!.querySelector('.child-label') !== null };
        },
        () => {
          state.completionFinished = true;
          return { failed: true, hasContent: false };
        },
      );
    });
    expect(await page.evaluate(() => (window as unknown as { completionFinished: boolean }).completionFinished)).toBe(false);
    release();
    const result = await page.evaluate(() => (window as unknown as {
      completionResult: Promise<{ failed: boolean; hasContent: boolean }>;
    }).completionResult);
    expect(result).toEqual({ failed, hasContent: !failed });
  });
}

for (const failed of [false, true]) {
  test(`effective shadow-guarded template links ${failed ? 'reject failures visibly' : 'wait until visible and focusable'}`, async ({ page }) => {
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    await page.route('**/child.css', async route => {
      await gate;
      if (failed) await route.fulfill({ status: 404, body: 'not found' });
      else await route.continue();
    });
    await page.goto('/css-link/fixture.html', { waitUntil: 'domcontentloaded' });
    await page.evaluate(() => {
      const root = document.querySelector<RenderHost>('test-link-host')!;
      const child = document.createElement('test-link-child') as RenderHost;
      child.tabIndex = 0;
      root.shadowRoot!.querySelector('.slot')!.appendChild(child);
      const state = window as unknown as {
        parentFinished: boolean;
        childFinished: boolean;
        hiddenWhilePending: boolean;
        result: Promise<{
          parentFailed: boolean;
          childFailed: boolean;
          visibility: string;
          focused: boolean;
        }>;
      };
      state.parentFinished = false;
      state.childFinished = false;
      state.hiddenWhilePending = getComputedStyle(child).visibility === 'hidden';
      const parentDone = root.$whenRendered().then(
        () => { state.parentFinished = true; return false; },
        () => { state.parentFinished = true; return true; },
      );
      const childDone = child.$whenRendered().then(
        () => { state.childFinished = true; return false; },
        () => { state.childFinished = true; return true; },
      );
      state.result = Promise.all([parentDone, childDone]).then(([parentFailed, childFailed]) => {
        child.focus();
        return {
          parentFailed,
          childFailed,
          visibility: getComputedStyle(child).visibility,
          focused: root.shadowRoot!.activeElement === child,
        };
      });
    });

    await page.evaluate(async () => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
    });
    const pendingState = await page.evaluate(() => {
      const state = window as unknown as {
        parentFinished: boolean;
        childFinished: boolean;
        hiddenWhilePending: boolean;
      };
      return {
        parentFinished: state.parentFinished,
        childFinished: state.childFinished,
        hiddenWhilePending: state.hiddenWhilePending,
      };
    });
    expect(pendingState).toEqual({
      parentFinished: false,
      childFinished: false,
      hiddenWhilePending: true,
    });

    release();
    const result = await page.evaluate(() => (window as unknown as {
      result: Promise<{
        parentFailed: boolean;
        childFailed: boolean;
        visibility: string;
        focused: boolean;
      }>;
    }).result);
    expect(result).toEqual({
      parentFailed: failed,
      childFailed: failed,
      visibility: 'visible',
      focused: true,
    });
  });
}

test('teardown abandons plain await while an effective shadow-guarded template link is pending', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  await page.route('**/child.css', async route => {
    await gate;
    await route.continue();
  });
  await page.goto('/css-link/fixture.html', { waitUntil: 'domcontentloaded' });
  await page.evaluate(() => {
    const root = document.querySelector<RenderHost>('test-link-host')!;
    root.shadowRoot!.querySelector('.slot')!.appendChild(document.createElement('test-link-child'));
    const state = window as unknown as { staleEffects: number };
    state.staleEffects = 0;
    void (async () => {
      await root.$whenRendered();
      state.staleEffects++;
    })();
    root.remove();
  });
  release();
  await page.evaluate(async () => {
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  expect(await page.evaluate(() => (window as unknown as { staleEffects: number }).staleEffects)).toBe(0);
  expect(errors).toEqual([]);
});

for (const reconnect of ['same-turn', 'after-teardown'] as const) {
  test(`guarded callback skips on disconnect and runs cleanup across ${reconnect} reconnect`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', error => { errors.push(error.message); });
    await page.goto('/render-completion/fixture.html');
    const result = await page.evaluate(async reconnect => {
      const root = document.querySelector<RenderHost>('test-completion-root')!;
      let plainEffects = 0;
      let staleCallbackRuns = 0;
      let cleanedUp = false;
      void (async () => {
        await root.$whenRendered();
        plainEffects++;
      })();
      const cancelled = (async () => {
        try {
          root.value = '2';
          return await root.$whenRendered(() => {
            staleCallbackRuns++;
            return true;
          });
        } finally {
          cleanedUp = true;
        }
      })();
      root.remove();
      const whileDetached = await root.$whenRendered(() => {
        staleCallbackRuns++;
        return true;
      });
      const cancelledOutcome = await cancelled;
      if (reconnect === 'after-teardown') {
        await new Promise(resolve => setTimeout(resolve, 0));
      }
      document.body.appendChild(root);
      root.value = '9';
      const afterReconnect = await root.$whenRendered(() => ({
        connected: root.isConnected,
        leaf: root.shadowRoot!.querySelector('test-completion-child')!
          .shadowRoot!.querySelector('.action')!.textContent,
      }));
      await new Promise(resolve => setTimeout(resolve, 0));
      return {
        plainEffects,
        staleCallbackRuns,
        cleanedUp,
        whileDetached: whileDetached ?? null,
        cancelledOutcome: cancelledOutcome ?? null,
        afterReconnect,
      };
    }, reconnect);
    expect(result).toEqual({
      plainEffects: 0,
      staleCallbackRuns: 0,
      cleanedUp: true,
      whileDetached: null,
      cancelledOutcome: null,
      afterReconnect: { connected: true, leaf: '10' },
    });
    expect(errors).toEqual([]);
  });
}

test('guarded callback skips when a sibling microtask disconnects and reconnects before delivery', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    let ran = 0;
    const waited = root.$whenRendered(() => {
      ran++;
      return 'ran';
    });
    queueMicrotask(() => {
      root.remove();
      document.body.appendChild(root);
    });
    const outcome = await waited;
    const fresh = await root.$whenRendered(() => root.isConnected);
    return { ran, outcome: outcome ?? null, fresh };
  });
  expect(result).toEqual({ ran: 0, outcome: null, fresh: true });
  expect(errors).toEqual([]);
});

test('guarded callback runs on parent repeat updates and skips on genuine failures', async ({ page }) => {
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.rows = [{ id: 'c', value: '5' }, { id: 'a', value: '1' }];
    const ids = await root.$whenRendered(() =>
      Array.from(root.shadowRoot!.querySelectorAll('[data-row]'), el => el.getAttribute('data-row')),
    );
    root.showUnloaded = true;
    let ranOnError = false;
    let rejected = false;
    try {
      await root.$whenRendered(() => { ranOnError = true; });
    } catch (error) {
      rejected = error instanceof DOMException && error.name === 'InvalidStateError';
    }
    return { ids, ranOnError, rejected };
  });
  expect(result).toEqual({ ids: ['c', 'a'], ranOnError: false, rejected: true });
});

test('guarded callback skips immediately when disconnected during a stylesheet-gated mount', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await guardStyles(page);
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  await page.route('**/child.css', async route => {
    await gate;
    await route.continue();
  });
  await page.goto('/css-link/fixture.html', { waitUntil: 'domcontentloaded' });
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-link-host')!;
    root.shadowRoot!.querySelector('.slot')!.appendChild(document.createElement('test-link-child'));
    let ran = false;
    const waiting = root.$whenRendered(() => {
      ran = true;
      return true;
    });
    root.remove();
    return { ran, outcome: (await waiting) ?? null };
  });
  expect(result).toEqual({ ran: false, outcome: null });
  release();
  await page.evaluate(async () => {
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  expect(errors).toEqual([]);
});

test('synchronous insertBefore moves preserve $whenRendered waits including <for> fallback without moveBefore', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.rows = [
      { id: 'a', value: '1' },
      { id: 'b', value: '2' },
      { id: 'c', value: '3' },
    ];
    await root.$whenRendered();

    // 1. Direct synchronous insertBefore reorder on a connected child keeps its waits alive.
    const rowA = root.shadowRoot!.querySelector<RenderHost>('[data-row="a"]')!;
    const container = rowA.parentNode!;
    rowA.value = '10';
    let plainSettled = false;
    const plainWait = rowA.$whenRendered().then(() => { plainSettled = true; });
    const cbWait = rowA.$whenRendered(() => rowA.shadowRoot!.querySelector('.action')!.textContent);
    container.insertBefore(rowA, null);
    await plainWait;
    const directMoveText = await cbWait;

    // 2. <for> keyed reorder with moveBefore disabled on both Element and DocumentFragment
    // (ShadowRoot inherits moveBefore from DocumentFragment.prototype) falls back to insertBefore
    // while preserving child waits.
    const elProto = Element.prototype as unknown as { moveBefore?: unknown };
    const fragProto = DocumentFragment.prototype as unknown as { moveBefore?: unknown };
    const savedElMoveBefore = Object.getOwnPropertyDescriptor(Element.prototype, 'moveBefore');
    const savedFragMoveBefore = Object.getOwnPropertyDescriptor(DocumentFragment.prototype, 'moveBefore');
    Object.defineProperty(Element.prototype, 'moveBefore', { value: undefined, configurable: true });
    Object.defineProperty(DocumentFragment.prototype, 'moveBefore', { value: undefined, configurable: true });
    let fallbackText: string | null | undefined;
    let fallbackIds: (string | null)[] = [];
    try {
      if (typeof (root.shadowRoot as unknown as { moveBefore?: unknown }).moveBefore === 'function') {
        throw new Error('Expected ShadowRoot.moveBefore to be disabled for fallback test');
      }
      const rowB = root.shadowRoot!.querySelector<RenderHost>('[data-row="b"]')!;
      rowB.value = '20';
      const childWait = rowB.$whenRendered(() => rowB.shadowRoot!.querySelector('.action')!.textContent);
      root.rows = [
        { id: 'c', value: '3' },
        { id: 'b', value: '20' },
        { id: 'a', value: '10' },
      ];
      await root.$whenRendered();
      fallbackText = await childWait;
      fallbackIds = Array.from(root.shadowRoot!.querySelectorAll('[data-row]'), el => el.getAttribute('data-row'));
    } finally {
      if (savedElMoveBefore) Object.defineProperty(Element.prototype, 'moveBefore', savedElMoveBefore);
      else delete elProto.moveBefore;
      if (savedFragMoveBefore) Object.defineProperty(DocumentFragment.prototype, 'moveBefore', savedFragMoveBefore);
      else delete fragProto.moveBefore;
    }

    // 3. Synchronous reparent out of root abandons root's wait while child's own wait still completes.
    const escaped = document.createElement('test-completion-child') as RenderHost;
    root.appendChild(escaped);
    await root.$whenRendered();
    escaped.value = '30';
    let parentSettled = false;
    void root.$whenRendered().then(() => { parentSettled = true; }, () => { parentSettled = true; });
    const escapedWait = escaped.$whenRendered(() => escaped.shadowRoot!.querySelector('.action')!.textContent);
    document.body.insertBefore(escaped, null);
    const escapedText = await escapedWait;
    await new Promise(resolve => setTimeout(resolve, 0));
    escaped.remove();

    return {
      plainSettled,
      directMoveText,
      fallbackText,
      fallbackIds,
      parentSettled,
      escapedText,
    };
  });

  expect(result).toEqual({
    plainSettled: true,
    directMoveText: '11',
    fallbackText: '21',
    fallbackIds: ['c', 'b', 'a'],
    parentSettled: false,
    escapedText: '31',
  });
  expect(errors).toEqual([]);
});

test('400 concurrent sibling $whenRendered waits scale in O(depth) without quadratic contains scans', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');
  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    root.rows = Array.from({ length: 400 }, (_, i) => ({ id: String(i), value: '1' }));
    await root.$whenRendered();

    const rows = Array.from(root.shadowRoot!.querySelectorAll<RenderHost>('[data-row]'));
    const origContains = Node.prototype.contains;
    let containsCalls = 0;
    Node.prototype.contains = function (other: Node | null) {
      containsCalls++;
      return origContains.call(this, other);
    };
    try {
      const waits: Promise<string | null | undefined>[] = [];
      for (let i = 0; i < rows.length; i++) {
        rows[i].value = String(i + 10);
        waits.push(rows[i].$whenRendered(() => rows[i].shadowRoot!.querySelector('.action')!.textContent));
      }
      const values = await Promise.all(waits);
      return {
        count: values.length,
        first: values[0],
        last: values[values.length - 1],
        containsCalls,
      };
    } finally {
      Node.prototype.contains = origContains;
    }
  });

  expect(result.count).toBe(400);
  expect(result.first).toBe('11');
  expect(result.last).toBe('410');
  expect(result.containsCalls).toBeLessThan(10_000);
  expect(errors).toEqual([]);
});

test('whenHydrated resolves across real browser late upgrades, lazy/interaction deferral, and streaming commits', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.addInitScript(() => {
    const callbacks: Array<() => void> = [];
    (window as unknown as { __triggerLazyIntersect?: () => void }).__triggerLazyIntersect = () => {
      for (const fn of callbacks.splice(0)) fn();
    };
    Object.defineProperty(window, 'IntersectionObserver', {
      value: class {
        private cb: IntersectionObserverCallback;
        constructor(cb: IntersectionObserverCallback) { this.cb = cb; }
        observe(target: Element): void {
          callbacks.push(() => {
            this.cb([{ isIntersecting: true, target } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
          });
        }
        unobserve(): void {}
        disconnect(): void {}
      },
    });
  });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    const h = window.__hydrationFixture!;

    // 1. Late customElements.define() upgrade.
    const lateEl = document.createElement('test-completion-unloaded');
    document.body.appendChild(lateEl);
    let lateSettled = false;
    const lateWait = h.whenHydrated(lateEl, () => {
      lateSettled = true;
      return lateEl.matches(':defined');
    });
    await Promise.resolve();
    const settledBeforeDefine = lateSettled;
    window.__defineCompletionUnloaded!();
    const lateDefined = await lateWait;
    lateEl.remove();

    // 2. Lazy-hydration deferral waits passively until IntersectionObserver activates it.
    const root = document.querySelector<RenderHost>('test-completion-root')!;
    const lazyEl = root.shadowRoot!.querySelector<RenderHost>('test-completion-lazy')!;
    let lazySettled = false;
    const lazyWait = h.whenHydrated(lazyEl, () => {
      lazySettled = true;
      return (lazyEl as unknown as { $hydrated: boolean }).$hydrated;
    });
    await Promise.resolve();
    await Promise.resolve();
    const lazySettledEarly = lazySettled;
    (window as unknown as { __triggerLazyIntersect: () => void }).__triggerLazyIntersect();
    const lazyHydrated = await lazyWait;

    // 3. Interaction boundary deferral, failure rejection, and reinstall recovery.
    const boundaryRoot = document.createElement('div');
    const interChild = document.createElement('test-inter-child');
    boundaryRoot.appendChild(interChild);
    document.body.appendChild(boundaryRoot);
    const interErr = new Error('interaction bundle failed');
    h.installInteractionHydration({
      root: boundaryRoot,
      load: () => Promise.reject(interErr),
      onError: () => {},
    });
    const interWait = h.whenHydrated(interChild);
    await h.wakeInteractionHydration(boundaryRoot).catch(() => {});
    let interExistingErr = '';
    try { await interWait; } catch (e) { interExistingErr = String(e); }
    let interLateErr = '';
    try { await h.whenHydrated(interChild); } catch (e) { interLateErr = String(e); }
    const disposeRetry = h.installInteractionHydration({
      root: boundaryRoot,
      load: () => {
        customElements.define('test-inter-child', class extends HTMLElement {});
        return Promise.resolve();
      },
    });
    const interRecoveredWait = h.whenHydrated(interChild, () => interChild.matches(':defined'));
    await h.wakeInteractionHydration(boundaryRoot);
    const interRecovered = await interRecoveredWait;
    disposeRetry();
    boundaryRoot.remove();

    // 4. Streaming host waits while data-ws is active and settles on boundary commit.
    const marker = document.createElement('meta');
    marker.name = 'webui-streaming';
    marker.content = '1';
    document.head.appendChild(marker);
    h.resetStreamingModeForTests();
    const streamed = document.createElement('test-completion-notice') as HTMLElement & {
      [k: symbol]: () => unknown;
    };
    streamed.setAttribute('data-ws', '');
    streamed.innerHTML = '<span>streamed</span>';
    document.body.appendChild(streamed);
    let streamedSettled = false;
    const streamedWait = h.whenHydrated(streamed, () => {
      streamedSettled = true;
      return 'stream-committed';
    });
    await Promise.resolve();
    const streamedEarly = streamedSettled;
    streamed.removeAttribute('data-ws');
    streamed[h.activateBoundary]();
    const streamedResult = await streamedWait;
    streamed.remove();
    marker.remove();
    h.resetStreamingModeForTests();

    return {
      settledBeforeDefine,
      lateDefined,
      lazySettledEarly,
      lazyHydrated,
      interExistingErr,
      interLateErr,
      interRecovered,
      streamedEarly,
      streamedResult,
    };
  });

  expect(result.settledBeforeDefine).toBe(false);
  expect(result.lateDefined).toBe(true);
  expect(result.lazySettledEarly).toBe(false);
  expect(result.lazyHydrated).toBe(true);
  expect(result.interExistingErr).toContain('interaction bundle failed');
  expect(result.interLateErr).toContain('interaction bundle failed');
  expect(result.interRecovered).toBe(true);
  expect(result.streamedEarly).toBe(false);
  expect(result.streamedResult).toBe('stream-committed');
  expect(errors).toEqual([]);
});

test('$flush() and flush() synchronously commit multi-level descendants, refs, multi-host FIFO order, errors, and $whenRendered() waits', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.addInitScript(() => {
    Object.defineProperty(window, 'IntersectionObserver', {
      value: class {
        observe(): void {}
        unobserve(): void {}
        disconnect(): void {}
      },
    });
  });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    const { flush } = window.__hydrationFixture as { flush: () => void };
    const root = document.querySelector<RenderHost & {
      showAction: boolean;
      actionButton?: HTMLButtonElement;
      $flush(): void;
    }>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<RenderHost & { $flush(): void }>('test-completion-child')!;

    // 1. Multi-level parent -> child (@attr + valueChanged -> derived) -> leaf commits synchronously,
    // and <if> w-ref is immediately focusable without awaiting a microtask.
    root.value = '41';
    root.showAction = true;
    root.$flush();
    const leafAfterFlush = child.shadowRoot!.querySelector('.action')!.textContent;
    root.actionButton!.focus();
    const focusedImmediately = root.shadowRoot!.activeElement === root.actionButton;

    // 2. Multi-host FIFO flush ordering across siblings via top-level flush().
    root.rows = [
      { id: 'r1', value: '1' },
      { id: 'r2', value: '2' },
    ];
    flush();
    const row1 = root.shadowRoot!.querySelector<RenderHost & { $flush(): void }>('[data-row="r1"]')!;
    const row2 = root.shadowRoot!.querySelector<RenderHost & { $flush(): void }>('[data-row="r2"]')!;
    const leaf1 = row1.shadowRoot!.querySelector('test-completion-leaf')!;
    const leaf2 = row2.shadowRoot!.querySelector('test-completion-leaf')!;
    const origSetAttr = Element.prototype.setAttribute;
    const order: string[] = [];
    leaf1.setAttribute = function (name: string, val: string) {
      order.push('r1');
      return origSetAttr.call(this, name, val);
    };
    leaf2.setAttribute = function (name: string, val: string) {
      order.push('r2');
      return origSetAttr.call(this, name, val);
    };
    row2.value = '20';
    row1.value = '10';
    flush();
    leaf1.setAttribute = origSetAttr;
    leaf2.setAttribute = origSetAttr;
    const multiHostText = [
      row1.shadowRoot!.querySelector('.action')!.textContent,
      row2.shadowRoot!.querySelector('.action')!.textContent,
    ];

    // 3. Error isolation: a throwing target propagates out of $flush(), rejects an active
    // $whenRendered() wait, and does not poison queued siblings.
    leaf1.setAttribute = () => {
      throw new Error('row1 render boom');
    };
    row1.value = '100';
    row2.value = '200';
    const failedWait = row1.$whenRendered();
    let caughtError: string | null = null;
    try {
      row1.$flush();
    } catch (err) {
      caughtError = (err as Error).message;
    } finally {
      leaf1.setAttribute = origSetAttr;
    }
    // Synchronously flush and read the sibling BEFORE any `await` so the
    // scheduled microtask drain cannot satisfy this assertion.
    row2.$flush();
    const siblingAfterRecovery = row2.shadowRoot!.querySelector('.action')!.textContent;
    let rejectedWaitError: string | null = null;
    try {
      await failedWait;
    } catch (err) {
      rejectedWaitError = (err as Error).message;
    }

    // 4. Interaction with $whenRendered(): sync $flush() commits immediately and active wait still resolves.
    root.value = '77';
    const pendingWait = root.$whenRendered(() => child.shadowRoot!.querySelector('.action')!.textContent);
    root.$flush();
    const syncTextDuringWait = child.shadowRoot!.querySelector('.action')!.textContent;
    const awaitedText = await pendingWait;

    // 5. $flush() on a deferred lazy host neither throws nor forces deferred hydration.
    const lazy = root.shadowRoot!.querySelector<HTMLElement & { note: string; $flush(): void }>('test-completion-lazy')!;
    lazy.note = 'still-deferred';
    lazy.$flush();
    const lazyOk = lazy.shadowRoot!.querySelector('span')!.textContent !== 'still-deferred';

    return {
      leafAfterFlush,
      focusedImmediately,
      order,
      multiHostText,
      caughtError,
      rejectedWaitError,
      siblingAfterRecovery,
      syncTextDuringWait,
      awaitedText,
      lazyOk,
    };
  });

  expect(result).toEqual({
    leafAfterFlush: '42',
    focusedImmediately: true,
    order: ['r2', 'r1'],
    multiHostText: ['11', '21'],
    caughtError: 'row1 render boom',
    rejectedWaitError: 'row1 render boom',
    siblingAfterRecovery: '201',
    syncTextDuringWait: '78',
    awaitedText: '78',
    lazyOk: true,
  });
  expect(errors).toEqual([]);
});

test('Changed removing its host skips scheduled DOM/child updates while same-turn reconnect still commits', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    const root = document.querySelector<RenderHost & { valueChanged(): void }>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<RenderHost & { valueChanged(o: unknown, n: string): void }>('test-completion-child')!;

    // 1. Same-turn remove + reconnect inside Changed still commits the write.
    root.valueChanged = function () {
      const parent = this.parentNode!;
      this.remove();
      parent.appendChild(this);
    };
    root.value = '30';
    await root.$whenRendered();
    const afterSameTurnReconnect = child.shadowRoot!.querySelector('.action')!.textContent;

    // 2. Permanent removal inside Changed must skip scheduled DOM/child updates before teardown.
    let childCallbacksAfterRemove = 0;
    const origChildChanged = Object.getPrototypeOf(child).valueChanged as (o: unknown, n: string) => void;
    child.valueChanged = function (o, n) {
      childCallbacksAfterRemove++;
      return origChildChanged.call(this, o, n);
    };
    root.valueChanged = function () {
      this.remove();
    };
    root.value = '99';
    await new Promise(resolve => setTimeout(resolve, 0));
    const leafAfterPermanentRemove = child.shadowRoot!.querySelector('.action')!.textContent;

    delete (root as Partial<typeof root>).valueChanged;
    delete (child as Partial<typeof child>).valueChanged;
    return {
      afterSameTurnReconnect,
      childCallbacksAfterRemove,
      leafAfterPermanentRemove,
    };
  });

  expect(result).toEqual({
    afterSameTurnReconnect: '31',
    childCallbacksAfterRemove: 0,
    leafAfterPermanentRemove: '31',
  });
  expect(errors).toEqual([]);
});

test('re-entrant $flush() from a child callback during SSR replay does not re-enter the hydrating host', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.addInitScript(() => {
    const win = window as unknown as {
      __beforeEarlyParentDefine?: () => void;
    };
    win.__beforeEarlyParentDefine = () => {
      const parent = document.querySelector<HTMLElement & { earlyLabel: string; $flush(): void }>('test-completion-early-parent')!;
      const child = parent.shadowRoot!.querySelector<HTMLElement & {
        label: string;
        labelChanged(): void;
        $flush(): void;
      }>('test-completion-early-child')!;
      const origLabelChanged = Object.getPrototypeOf(child).labelChanged as () => void;
      let parentRenderCalls = 0;
      const hookWin = window as unknown as { __ssrReplayCheck?: { parentRenders: number; childFlushed: boolean } };
      hookWin.__ssrReplayCheck = { parentRenders: 0, childFlushed: false };
      child.labelChanged = function () {
        origLabelChanged.call(this);
        hookWin.__ssrReplayCheck!.childFlushed = true;
        this.$flush();
      };
      // Trigger a pre-upgrade write on parent so SSR mount replays dirty bindings into child.
      parent.earlyLabel = 'replayed-from-parent';
      // Child is already defined (extends WebUIElement -> TemplateElement), so locate [RENDER] on TemplateElement.prototype.
      let proto: object | null = Object.getPrototypeOf(child);
      let renderSym: symbol | undefined;
      while (proto && !renderSym) {
        renderSym = Object.getOwnPropertySymbols(proto).find(s => s.description === 'render');
        if (!renderSym) proto = Object.getPrototypeOf(proto);
      }
      if (proto && renderSym) {
        const rec = proto as Record<symbol, (...args: unknown[]) => void>;
        const origRender = rec[renderSym];
        rec[renderSym] = function (this: Element, ...args: unknown[]) {
          if (this === parent) {
            parentRenderCalls++;
            hookWin.__ssrReplayCheck!.parentRenders = parentRenderCalls;
          }
          return origRender.apply(this, args);
        };
      }
    };
  });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    const parent = document.querySelector<HTMLElement & { $whenRendered(): Promise<void> }>('test-completion-early-parent')!;
    const child = parent.shadowRoot!.querySelector<HTMLElement & { label: string }>('test-completion-early-child')!;
    await parent.$whenRendered();
    const check = (window as unknown as { __ssrReplayCheck?: { parentRenders: number; childFlushed: boolean } }).__ssrReplayCheck;
    return {
      label: child.label,
      text: child.shadowRoot!.querySelector('span')!.textContent,
      childFlushed: check?.childFlushed ?? false,
      parentRenders: check?.parentRenders ?? 0,
    };
  });

  expect(result).toEqual({
    label: 'replayed-from-parent',
    text: 'replayed-from-parent',
    childFlushed: true,
    parentRenders: 1,
  });
  expect(errors).toEqual([]);
});

test('detach -> @attr write -> $flush() -> same-turn reconnect converges attribute and DOM, including ancestor disconnectedCallback window', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(async () => {
    const root = document.querySelector<HTMLElement & {
      count: number;
      value: string;
      $flush(): void;
      $whenRendered(): Promise<void>;
      disconnectedCallback(): void;
    }>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<HTMLElement & {
      value: string;
      valueChanged(o: unknown, n: string): void;
      $flush(): void;
    }>('test-completion-child')!;
    const leaf = child.shadowRoot!.querySelector<HTMLElement>('test-completion-leaf')!;
    const parent = root.parentElement!;

    // 1. Detach -> @attr write -> $flush() -> same-turn reconnect, including calling
    //    $flush() and reading the DOM inside the reconnect Changed callback.
    child.value = '10';
    child.$flush();
    const beforeDetach = { attr: child.getAttribute('value'), leaf: leaf.textContent?.trim() };

    root.remove();
    child.value = '42';
    child.$flush();
    const whileDetached = { attr: child.getAttribute('value'), leaf: leaf.textContent?.trim() };

    const origChildChanged = Object.getPrototypeOf(child).valueChanged as (o: unknown, n: string) => void;
    let leafInsideReconnectChanged: string | undefined;
    child.valueChanged = function (o, n) {
      origChildChanged.call(this, o, n);
      if (n === '42' && leafInsideReconnectChanged === undefined) {
        this.$flush();
        leafInsideReconnectChanged = leaf.textContent?.trim();
      }
    };

    parent.appendChild(root);
    child.$flush();
    delete (child as Partial<typeof child>).valueChanged;
    const afterReconnect = { attr: child.getAttribute('value'), leaf: leaf.textContent?.trim() };

    // 2. Write child @attr and call $flush() inside ancestor's disconnectedCallback
    //    (after isConnected becomes false, BEFORE child.disconnectedCallback runs).
    let leafDuringAncestorDisconnect: string | undefined;
    let ancestorDisconnectRan = false;
    if (!customElements.get('test-ancestor-disconnect-wrapper')) {
      customElements.define('test-ancestor-disconnect-wrapper', class extends HTMLElement {
        onDisconnect?: () => void;
        disconnectedCallback(): void {
          this.onDisconnect?.();
        }
      });
    }
    const wrapper = document.createElement('test-ancestor-disconnect-wrapper') as HTMLElement & {
      onDisconnect?: () => void;
    };
    parent.appendChild(wrapper);
    wrapper.appendChild(root);
    child.$flush();
    wrapper.onDisconnect = () => {
      ancestorDisconnectRan = true;
      child.value = '77';
      child.$flush();
      leafDuringAncestorDisconnect = leaf.textContent?.trim();
    };

    wrapper.remove();
    parent.appendChild(wrapper);
    child.$flush();
    const afterAncestorDisconnectReconnect = {
      attr: child.getAttribute('value'),
      leaf: leaf.textContent?.trim(),
    };

    // 3. Ancestor reattaches ITSELF inside its disconnectedCallback after writing and flushing child.
    let reattachedInsideDisconnect = false;
    wrapper.onDisconnect = () => {
      if (reattachedInsideDisconnect) return;
      reattachedInsideDisconnect = true;
      child.value = '63';
      child.$flush();
      parent.appendChild(wrapper);
    };
    wrapper.remove();
    child.$flush();
    const afterSelfReattachInDisconnect = {
      attr: child.getAttribute('value'),
      leaf: leaf.textContent?.trim(),
    };

    // 4. Both parent AND child change while detached, then same-turn reconnect
    //    (must not ping-pong / overflow when parent attribute reaction precedes child echo).
    wrapper.onDisconnect = undefined;
    wrapper.remove();
    root.value = '88';
    child.value = '44';
    parent.appendChild(wrapper);
    root.$flush();
    const afterBothDetachedReconnect = {
      attr: child.getAttribute('value'),
      prop: child.value,
      leaf: leaf.textContent?.trim(),
    };

    return {
      beforeDetach,
      whileDetached,
      leafInsideReconnectChanged,
      afterReconnect,
      ancestorDisconnectRan,
      leafDuringAncestorDisconnect,
      afterAncestorDisconnectReconnect,
      afterSelfReattachInDisconnect,
      afterBothDetachedReconnect,
    };
  });

  expect(result).toEqual({
    beforeDetach: { attr: '10', leaf: '11' },
    whileDetached: { attr: '10', leaf: '11' },
    leafInsideReconnectChanged: '43',
    afterReconnect: { attr: '42', leaf: '43' },
    ancestorDisconnectRan: true,
    leafDuringAncestorDisconnect: '43',
    afterAncestorDisconnectReconnect: { attr: '77', leaf: '78' },
    afterSelfReattachInDisconnect: { attr: '63', leaf: '64' },
    afterBothDetachedReconnect: {
      attr: result.afterBothDetachedReconnect.prop,
      prop: result.afterBothDetachedReconnect.prop,
      leaf: String(Number(result.afterBothDetachedReconnect.prop) + 1),
    },
  });
  expect(['44', '88']).toContain(result.afterBothDetachedReconnect.prop);
  expect(errors).toEqual([]);
});

test('re-entrant $flush() in @attr attributeChangedCallback does not swallow nested external setAttribute() for the same attribute', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(() => {
    const root = document.querySelector<HTMLElement & { value: string }>('test-completion-root')!;
    const existingChild = root.shadowRoot!.querySelector<HTMLElement & {
      value: string;
      valueChanged(o: unknown, n: string): void;
    }>('test-completion-child')!;
    const ChildCtor = existingChild.constructor as {
      new (): HTMLElement & {
        value: string;
        $flush(): void;
        attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void;
      };
      observedAttributes: string[];
    };

    // Subclass the real @attr component so Chromium invokes our attributeChangedCallback
    // synchronously inside reflectPropertyToAttribute's setAttribute('value', '50').
    if (!customElements.get('test-reentrant-attr-child')) {
      class ReentrantAttrChild extends ChildCtor {
        static override get observedAttributes(): string[] {
          return ChildCtor.observedAttributes;
        }
        override attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
          super.attributeChangedCallback(name, oldVal, newVal);
          if (name === 'value' && newVal === '50') {
            this.$flush();
          }
        }
      }
      // Share test-completion-child's compiled template under the subclass tag.
      const templates = (window as unknown as { __webui?: { templates?: Record<string, unknown> } }).__webui?.templates;
      if (templates?.['test-completion-child']) {
        templates['test-reentrant-attr-child'] = templates['test-completion-child'];
      }
      customElements.define('test-reentrant-attr-child', ReentrantAttrChild);
    }

    const child = document.createElement('test-reentrant-attr-child') as HTMLElement & {
      value: string;
      $flush(): void;
    };
    document.body.appendChild(child);
    const leaf = child.shadowRoot!.querySelector<HTMLElement>('test-completion-leaf')!;

    // Queue a sibling render on root; when child's attributeChangedCallback calls $flush()
    // mid-reflection, existingChild.valueChanged externally calls child.setAttribute('value', '99').
    let nestedTriggered = false;
    const origExistingChanged = Object.getPrototypeOf(existingChild).valueChanged as (o: unknown, n: string) => void;
    existingChild.valueChanged = function (o, n) {
      origExistingChanged.call(this, o, n);
      if (n === '12' && !nestedTriggered) {
        nestedTriggered = true;
        child.setAttribute('value', '99');
      }
    };

    root.value = '12';
    child.value = '50';
    child.$flush();
    return {
      nestedTriggered,
      prop: child.value,
      attr: child.getAttribute('value'),
      leaf: leaf.textContent?.trim(),
    };
  });

  expect(result).toEqual({
    nestedTriggered: true,
    prop: '99',
    attr: '99',
    leaf: '100',
  });
  expect(errors).toEqual([]);
});

test('nested $flush() inside a child callback draining a sibling that removes the parent skips remaining parent paths until same-turn reconnect', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', error => { errors.push(error.message); });
  await page.goto('/render-completion/fixture.html');

  const result = await page.evaluate(() => {
    const root = document.querySelector<HTMLElement & {
      value: string;
      showAction: boolean;
      html: string;
      $flush(): void;
    }>('test-completion-root')!;
    const child = root.shadowRoot!.querySelector<HTMLElement & {
      value: string;
      valueChanged(o: unknown, n: string): void;
      $flush(): void;
    }>('test-completion-child')!;
    const parent = root.parentElement!;

    // Create a sibling <test-completion-root> whose nested child binding is
    // written ONLY during siblingRoot's [RENDER]() (never synchronously inside
    // `siblingRoot.value = '200'`).
    const siblingRoot = document.createElement('test-completion-root') as HTMLElement & {
      value: string;
    };
    parent.appendChild(siblingRoot);
    const siblingChild = siblingRoot.shadowRoot!.querySelector<HTMLElement & {
      value: string;
      valueChanged(o: unknown, n: string): void;
    }>('test-completion-child')!;
    const origChildChanged = Object.getPrototypeOf(child).valueChanged as (o: unknown, n: string) => void;

    let siblingDisconnectedRoot = false;
    let nestedFlushEntered = false;
    siblingChild.valueChanged = function (o, n) {
      origChildChanged.call(this, o, n);
      if (n === '200' && !siblingDisconnectedRoot) {
        siblingDisconnectedRoot = true;
        root.remove();
      }
    };
    child.valueChanged = function (o, n) {
      origChildChanged.call(this, o, n);
      if (n === '55') {
        nestedFlushEntered = true;
        // Re-entrantly drain the queued siblingRoot while root's [RENDER]() still
        // has `showAction` and `html` pending.
        this.$flush();
      }
    };

    // Dirty three paths on root (`value`, `showAction`, `html`) plus a queued siblingRoot update.
    root.showAction = false;
    root.html = '';
    root.$flush();
    root.value = '55';
    root.showAction = true;
    root.html = 'replayed';
    siblingRoot.value = '200';
    // Verify sibling setter did NOT disconnect root prematurely before outer $flush().
    const connectedBeforeOuterFlush = root.isConnected;
    const disconnectedBeforeOuterFlush = siblingDisconnectedRoot;
    root.$flush();

    const buttonsWhileDisconnected = root.shadowRoot!.querySelectorAll('button').length;
    const rawWhileDisconnected = root.shadowRoot!.querySelector('.raw')!.textContent;
    const isConnectedAfterFlush = root.isConnected;

    // Same-turn reconnect must replay both retained paths (`showAction` and `html`).
    parent.appendChild(root);
    root.$flush();
    const buttonsAfterReconnect = root.shadowRoot!.querySelectorAll('button').length;
    const rawAfterReconnect = root.shadowRoot!.querySelector('.raw')!.textContent;

    siblingRoot.remove();
    return {
      connectedBeforeOuterFlush,
      disconnectedBeforeOuterFlush,
      nestedFlushEntered,
      siblingDisconnectedRoot,
      isConnectedAfterFlush,
      buttonsWhileDisconnected,
      rawWhileDisconnected,
      buttonsAfterReconnect,
      rawAfterReconnect,
    };
  });

  expect(result).toEqual({
    connectedBeforeOuterFlush: true,
    disconnectedBeforeOuterFlush: false,
    nestedFlushEntered: true,
    siblingDisconnectedRoot: true,
    isConnectedAfterFlush: false,
    buttonsWhileDisconnected: 1,
    rawWhileDisconnected: '',
    buttonsAfterReconnect: 2,
    rawAfterReconnect: 'replayed',
  });
  expect(errors).toEqual([]);
});

