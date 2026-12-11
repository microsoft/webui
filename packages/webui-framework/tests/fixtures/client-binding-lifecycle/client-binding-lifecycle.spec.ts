// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';

type ChildSnapshot = {
  value: string | undefined;
  connectedValue: string;
  fallbackApplied: string;
  valueText: string | undefined;
};

function readChildSnapshot(page: Page, selector: string): Promise<ChildSnapshot | null> {
  return page.evaluate((hostSelector) => {
    const host = document.querySelector(hostSelector);
    const child = host?.shadowRoot?.querySelector('test-lifecycle-child') as
      | (HTMLElement & {
        value?: string;
        connectedValue?: string;
        fallbackApplied?: string;
        shadowRoot: ShadowRoot;
      })
      | null;
    if (!child) return null;
    return {
      value: child.value,
      connectedValue: child.connectedValue ?? '',
      fallbackApplied: child.fallbackApplied ?? '',
      valueText: child.shadowRoot?.querySelector('.value')?.textContent ?? undefined,
    };
  }, selector);
}

async function waitForChildValue(page: Page, selector: string, expected: string): Promise<void> {
  await page.waitForFunction(
    ({ hostSelector, value }) => {
      const host = document.querySelector(hostSelector);
      const child = host?.shadowRoot?.querySelector('test-lifecycle-child') as
        | (HTMLElement & { value?: string })
        | null;
      return child?.value === value;
    },
    { hostSelector: selector, value: expected },
  );
}

async function waitForConnectedValue(page: Page, selector: string, expected: string): Promise<void> {
  await page.waitForFunction(
    ({ hostSelector, value }) => {
      const host = document.querySelector(hostSelector);
      const child = host?.shadowRoot?.querySelector('test-lifecycle-child') as
        | (HTMLElement & { connectedValue?: string })
        | null;
      return child?.connectedValue === value;
    },
    { hostSelector: selector, value: expected },
  );
}

function readPositionalNestedSequence(page: Page, selector: string): Promise<string[]> {
  return page.evaluate((hostSelector) => {
    const host = document.querySelector(hostSelector);
    const children = host?.shadowRoot?.children ?? [];
    const sequence: string[] = [];
    for (let i = 0; i < children.length; i++) {
      const child = children[i];
      if (child.classList.contains('group-label')) {
        sequence.push(`group:${child.textContent ?? ''}`);
      } else if (child.classList.contains('section-label')) {
        sequence.push(`section:${child.textContent ?? ''}`);
      } else if (child.localName === 'test-lifecycle-child') {
        sequence.push(`child:${(child as HTMLElement & { value?: string }).value ?? ''}`);
      }
    }
    return sequence;
  }, selector);
}

test.describe('client binding lifecycle', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/client-binding-lifecycle/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('#ssr-parent-seed');
      return (el as HTMLElement & { $ready?: boolean } | null)?.$ready === true;
    });
  });

  test('child fallback from connectedCallback is not clobbered by an initially unset parent binding', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-parent');
      parent.id = 'dynamic-fallback';
      document.querySelector('#mount')?.appendChild(parent);
    });

    await waitForChildValue(page, '#dynamic-fallback', 'set-by-child');

    const snapshot = await readChildSnapshot(page, '#dynamic-fallback');
    expect(snapshot).toEqual({
      value: 'set-by-child',
      connectedValue: '<unset>',
      fallbackApplied: 'yes',
      valueText: 'set-by-child',
    });
  });

  test('initial parent binding is visible during child connectedCallback', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-parent') as HTMLElement & { val?: string };
      parent.id = 'dynamic-bound';
      parent.val = 'set-by-parent-before-connect';
      document.querySelector('#mount')?.appendChild(parent);
    });

    await waitForConnectedValue(page, '#dynamic-bound', 'set-by-parent-before-connect');

    const snapshot = await readChildSnapshot(page, '#dynamic-bound');
    expect(snapshot).toEqual({
      value: 'set-by-parent-before-connect',
      connectedValue: 'set-by-parent-before-connect',
      fallbackApplied: 'no',
      valueText: 'set-by-parent-before-connect',
    });
  });

  test('later parent updates still flow to a child that used its connectedCallback fallback', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-parent');
      parent.id = 'dynamic-live';
      document.querySelector('#mount')?.appendChild(parent);
    });
    await waitForChildValue(page, '#dynamic-live', 'set-by-child');

    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-live') as HTMLElement & {
        setParentValue(value: string): void;
      };
      parent.setParentValue('set-by-parent-after-connect');
    });

    await waitForChildValue(page, '#dynamic-live', 'set-by-parent-after-connect');

    const snapshot = await readChildSnapshot(page, '#dynamic-live');
    expect(snapshot).toEqual({
      value: 'set-by-parent-after-connect',
      connectedValue: '<unset>',
      fallbackApplied: 'yes',
      valueText: 'set-by-parent-after-connect',
    });
  });

  test('conditional-created child fallback is not clobbered by the first binding pass', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-conditional-parent') as HTMLElement & {
        showChild(): void;
      };
      parent.id = 'dynamic-conditional';
      document.querySelector('#mount')?.appendChild(parent);
      parent.showChild();
    });

    await waitForChildValue(page, '#dynamic-conditional', 'set-by-child');

    const snapshot = await readChildSnapshot(page, '#dynamic-conditional');
    expect(snapshot).toEqual({
      value: 'set-by-child',
      connectedValue: '<unset>',
      fallbackApplied: 'yes',
      valueText: 'set-by-child',
    });
  });

  test('repeat-created child fallback is not clobbered by the first binding pass', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-repeat-parent') as HTMLElement & {
        setItems(items: Array<{ id: string; value?: string }>): void;
      };
      parent.id = 'dynamic-repeat';
      document.querySelector('#mount')?.appendChild(parent);
      parent.setItems([{ id: 'missing' }]);
    });

    await waitForChildValue(page, '#dynamic-repeat', 'set-by-child');

    const snapshot = await readChildSnapshot(page, '#dynamic-repeat');
    expect(snapshot).toEqual({
      value: 'set-by-child',
      connectedValue: '<unset>',
      fallbackApplied: 'yes',
      valueText: 'set-by-child',
    });
  });

  test('positional repeat updates value attributes on scriptless custom elements', async ({ page }) => {
    const child = page.locator(
      '#ssr-value-repeat-seed test-lifecycle-value-child',
    );
    await expect(child).toHaveAttribute('value', 'seed');
    await expect(child.locator('.value')).toHaveText('seed');

    await page.evaluate(() => {
      const parent = document.querySelector('#ssr-value-repeat-seed') as HTMLElement & {
        setValues(values: Array<{ value: string }>): void;
      };
      parent.setValues([{ value: 'updated' }]);
    });

    await expect(child).toHaveAttribute('value', 'updated');
    await expect(child.locator('.value')).toHaveText('updated');
    expect(
      await child.evaluate((element) => (
        Object.prototype.hasOwnProperty.call(element, 'value')
      )),
    ).toBe(false);
  });

  test('conditional-created nested repeat children are inserted after detached first update', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-conditional-repeat-parent') as HTMLElement & {
        showItems(items: Array<{ id: string; value?: string }>): void;
      };
      parent.id = 'dynamic-conditional-repeat';
      document.querySelector('#mount')?.appendChild(parent);
      parent.showItems([{ id: 'missing' }]);
    });

    await waitForChildValue(page, '#dynamic-conditional-repeat', 'set-by-child');

    const snapshot = await readChildSnapshot(page, '#dynamic-conditional-repeat');
    expect(snapshot).toEqual({
      value: 'set-by-child',
      connectedValue: '<unset>',
      fallbackApplied: 'yes',
      valueText: 'set-by-child',
    });
  });

  test('repeat-created nested repeat children are inserted after detached first update', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-nested-repeat-parent') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.id = 'dynamic-nested-repeat';
      document.querySelector('#mount')?.appendChild(parent);
      parent.setGroups([{ id: 'group', items: [{ id: 'missing' }] }]);
    });

    await waitForChildValue(page, '#dynamic-nested-repeat', 'set-by-child');

    const snapshot = await readChildSnapshot(page, '#dynamic-nested-repeat');
    expect(snapshot).toEqual({
      value: 'set-by-child',
      connectedValue: '<unset>',
      fallbackApplied: 'yes',
      valueText: 'set-by-child',
    });
  });

  test('keyed groups move with their nested child instances', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-keyed-nested-repeat-parent') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.id = 'dynamic-keyed-nested-repeat';
      document.querySelector('#mount')?.appendChild(parent);
      parent.setGroups([
        { id: 'a', items: [{ id: 'a1', value: 'A1' }] },
        {
          id: 'b',
          items: [
            { id: 'b1', value: 'B1' },
            { id: 'b2', value: 'B2' },
          ],
        },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-repeat');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 3;
    });
    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-repeat');
      const root = parent?.shadowRoot;
      const win = window as unknown as {
        __groupA?: Element;
        __groupB?: Element;
        __childA?: Element;
        __childB1?: Element;
        __childB2?: Element;
      };
      win.__groupA = root?.querySelector('[data-id="a"]') ?? undefined;
      win.__groupB = root?.querySelector('[data-id="b"]') ?? undefined;
      const children = root?.querySelectorAll('test-lifecycle-child');
      win.__childA = children?.[0];
      win.__childB1 = children?.[1];
      win.__childB2 = children?.[2];
    });

    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-repeat') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.setGroups([
        {
          id: 'b',
          items: [
            { id: 'b2', value: 'B2 updated' },
            { id: 'b1', value: 'B1 updated' },
          ],
        },
        { id: 'a', items: [{ id: 'a1', value: 'A1 updated' }] },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-repeat');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 3;
    });
    const result = await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-repeat');
      const root = parent?.shadowRoot;
      const labels = root?.querySelectorAll('.group-label');
      const children = root?.querySelectorAll('test-lifecycle-child');
      const win = window as unknown as {
        __groupA?: Element;
        __groupB?: Element;
        __childA?: Element;
        __childB1?: Element;
        __childB2?: Element;
      };
      return {
        groupBPreserved: win.__groupB === labels?.[0],
        groupAPreserved: win.__groupA === labels?.[1],
        childB2Preserved: win.__childB2 === children?.[0],
        childB1Preserved: win.__childB1 === children?.[1],
        childAPreserved: win.__childA === children?.[2],
      };
    });

    expect(result).toEqual({
      groupBPreserved: true,
      groupAPreserved: true,
      childB2Preserved: true,
      childB1Preserved: true,
      childAPreserved: true,
    });
    const sequence = await readPositionalNestedSequence(
      page,
      '#dynamic-keyed-nested-repeat',
    );
    expect(sequence).toEqual([
      'group:b',
      'child:B2 updated',
      'child:B1 updated',
      'group:a',
      'child:A1 updated',
    ]);
  });

  test('removed nested items are not resurrected when a keyed parent moves', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-keyed-nested-repeat-parent') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.id = 'dynamic-keyed-nested-shrink';
      document.querySelector('#mount')?.appendChild(parent);
      parent.setGroups([
        { id: 'a', items: [{ id: 'a1', value: 'A1' }] },
        {
          id: 'b',
          items: [
            { id: 'b1', value: 'B1' },
            { id: 'b2', value: 'B2' },
          ],
        },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-shrink');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 3;
    });
    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-shrink') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      const children = parent.shadowRoot?.querySelectorAll('test-lifecycle-child');
      (window as unknown as { __removedNestedChild?: Element }).__removedNestedChild = children?.[2];
      parent.setGroups([
        { id: 'a', items: [{ id: 'a1', value: 'A1' }] },
        { id: 'b', items: [{ id: 'b1', value: 'B1' }] },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-shrink');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 2;
    });
    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-shrink') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.setGroups([
        { id: 'b', items: [{ id: 'b1', value: 'B1 updated' }] },
        { id: 'a', items: [{ id: 'a1', value: 'A1 updated' }] },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-keyed-nested-shrink');
      const labels = parent?.shadowRoot?.querySelectorAll('.group-label');
      return labels?.[0]?.textContent === 'b';
    });
    const sequence = await readPositionalNestedSequence(
      page,
      '#dynamic-keyed-nested-shrink',
    );
    const removedConnected = await page.evaluate(
      () => (window as unknown as { __removedNestedChild?: Element })
        .__removedNestedChild?.isConnected,
    );

    expect(sequence).toEqual([
      'group:b',
      'child:B1 updated',
      'group:a',
      'child:A1 updated',
    ]);
    expect(removedConnected).toBe(false);
  });

  test('deep nested removals survive keyed ancestor movement', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement(
        'test-lifecycle-deep-keyed-nested-repeat-parent',
      ) as HTMLElement & {
        setGroups(groups: Array<{
          id: string;
          sections: Array<{
            id: string;
            items: Array<{ id: string; value?: string }>;
          }>;
        }>): void;
      };
      parent.id = 'dynamic-deep-keyed-nested';
      document.querySelector('#mount')?.appendChild(parent);
      parent.setGroups([{
        id: 'g',
        sections: [
          { id: 'a', items: [{ id: 'a1', value: 'A1' }] },
          {
            id: 'b',
            items: [
              { id: 'b1', value: 'B1' },
              { id: 'b2', value: 'B2' },
            ],
          },
        ],
      }]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-deep-keyed-nested');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 3;
    });
    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-deep-keyed-nested') as HTMLElement & {
        setGroups(groups: Array<{
          id: string;
          sections: Array<{
            id: string;
            items: Array<{ id: string; value?: string }>;
          }>;
        }>): void;
      };
      const children = parent.shadowRoot?.querySelectorAll('test-lifecycle-child');
      (window as unknown as { __removedDeepChild?: Element }).__removedDeepChild = children?.[2];
      parent.setGroups([{
        id: 'g',
        sections: [
          { id: 'a', items: [{ id: 'a1', value: 'A1 updated' }] },
          { id: 'b', items: [{ id: 'b1', value: 'B1 updated' }] },
        ],
      }]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-deep-keyed-nested');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 2;
    });
    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-deep-keyed-nested') as HTMLElement & {
        setGroups(groups: Array<{
          id: string;
          sections: Array<{
            id: string;
            items: Array<{ id: string; value?: string }>;
          }>;
        }>): void;
      };
      parent.setGroups([{
        id: 'g',
        sections: [
          { id: 'b', items: [{ id: 'b1', value: 'B1 moved' }] },
          { id: 'a', items: [{ id: 'a1', value: 'A1 moved' }] },
        ],
      }]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-deep-keyed-nested');
      return parent?.shadowRoot?.querySelector('.section-label')?.textContent === 'b';
    });
    const sequence = await readPositionalNestedSequence(
      page,
      '#dynamic-deep-keyed-nested',
    );
    const removedConnected = await page.evaluate(
      () => (window as unknown as { __removedDeepChild?: Element })
        .__removedDeepChild?.isConnected,
    );

    expect(sequence).toEqual([
      'group:g',
      'section:b',
      'child:B1 moved',
      'section:a',
      'child:A1 moved',
    ]);
    expect(removedConnected).toBe(false);
  });

  test('reused positional items update nested repeats in place', async ({ page }) => {
    await page.evaluate(() => {
      const parent = document.createElement('test-lifecycle-positional-nested-repeat-parent') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.id = 'dynamic-positional-nested-repeat';
      document.querySelector('#mount')?.appendChild(parent);
      parent.setGroups([
        { id: 'a', items: [{ id: 'a1', value: 'A1' }] },
        { id: 'b', items: [{ id: 'b1', value: 'B1' }] },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-positional-nested-repeat');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 2;
    });

    await page.evaluate(() => {
      const parent = document.querySelector('#dynamic-positional-nested-repeat') as HTMLElement & {
        setGroups(groups: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      parent.setGroups([
        { id: 'b', items: [{ id: 'b1', value: 'B1' }, { id: 'b2', value: 'B2' }] },
        { id: 'a', items: [{ id: 'a1', value: 'A1' }] },
      ]);
    });

    await page.waitForFunction(() => {
      const parent = document.querySelector('#dynamic-positional-nested-repeat');
      return parent?.shadowRoot?.querySelectorAll('test-lifecycle-child').length === 3;
    });

    const sequence = await readPositionalNestedSequence(
      page,
      '#dynamic-positional-nested-repeat',
    );
    expect(sequence).toEqual(['group:b', 'child:B1', 'child:B2', 'group:a', 'child:A1']);
  });

  test('consecutive nested <for> growth keeps exact DOM order and moves zero existing nodes (positional, keyed, and 3-level deep)', async ({ page }) => {
    const result = await page.evaluate(async () => {
      const flush = () => new Promise<void>((r) => queueMicrotask(() => queueMicrotask(r)));

      function instrument(root: ShadowRoot) {
        let existingMoves = 0;
        let removedFollowing = 0;
        const origInsert = root.insertBefore.bind(root);
        const movable = root as ShadowRoot & { moveBefore?: (node: Node, ref: Node | null) => void };
        const origMove = movable.moveBefore?.bind(root);
        root.insertBefore = function <T extends Node>(node: T, ref: Node | null): T {
          if (node.parentNode === root) existingMoves += 1;
          return origInsert(node, ref);
        };
        if (origMove) {
          movable.moveBefore = function (node: Node, ref: Node | null): void {
            if (node.parentNode === root) existingMoves += 1;
            return origMove(node, ref);
          };
        }
        const observer = new MutationObserver((records) => {
          for (const rec of records) {
            for (const removed of rec.removedNodes) {
              if (removed.nodeType === 1 && (removed as Element).getAttribute('data-id') === 'b') {
                removedFollowing += 1;
              }
            }
          }
        });
        observer.observe(root, { childList: true });
        return {
          read() { return { existingMoves, removedFollowing }; },
          stop() {
            observer.disconnect();
            root.insertBefore = origInsert;
            if (origMove) movable.moveBefore = origMove;
          },
        };
      }

      const mount = document.querySelector('#mount')!;
      const readSeq = (root: ShadowRoot) => Array.from(root.children).map((el) => {
        if (el.classList.contains('group-label')) return `g:${el.textContent}`;
        if (el.classList.contains('section-label')) return `s:${el.textContent}`;
        return `c:${(el as HTMLElement & { value?: string }).value}`;
      });

      // 1. Positional AND keyed outer <for> ending in leaf nested <for>
      const flatResults: Record<string, { existingMoves: number; removedFollowing: number; seqs: string[][] }> = {};
      for (const tag of [
        'test-lifecycle-positional-nested-repeat-parent',
        'test-lifecycle-keyed-nested-repeat-parent',
      ]) {
        const el = document.createElement(tag) as HTMLElement & {
          setGroups(g: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
        };
        mount.appendChild(el);
        el.setGroups([
          { id: 'a', items: [{ id: 'a0', value: 'A0' }] },
          { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
          { id: 'c', items: [{ id: 'c0', value: 'C0' }] },
        ]);
        await flush();

        const probe = instrument(el.shadowRoot!);
        const seqs: string[][] = [];
        // 4 consecutive growth cycles (bug manifested on update #2+!)
        for (let step = 1; step <= 4; step++) {
          el.setGroups([
            {
              id: 'a',
              items: Array.from({ length: step + 1 }, (_, i) => ({ id: `a${i}`, value: `A${i}` })),
            },
            { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
            { id: 'c', items: [{ id: 'c0', value: 'C0' }] },
          ]);
          await flush();
          seqs.push(readSeq(el.shadowRoot!));
        }
        // Shrink row 0 to 0, re-grow, and append outer tail row d
        el.setGroups([
          { id: 'a', items: [] },
          { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
          { id: 'c', items: [{ id: 'c0', value: 'C0' }] },
        ]);
        await flush();
        seqs.push(readSeq(el.shadowRoot!));
        el.setGroups([
          { id: 'a', items: [{ id: 'a9', value: 'A9' }] },
          { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
          { id: 'c', items: [{ id: 'c0', value: 'C0' }, { id: 'c1', value: 'C1' }] },
          { id: 'd', items: [{ id: 'd0', value: 'D0' }] },
        ]);
        await flush();
        seqs.push(readSeq(el.shadowRoot!));

        const counts = probe.read();
        probe.stop();
        flatResults[tag] = { ...counts, seqs };
      }

      // 2. Keyed outer reorder after inner growth + inner reorder (preserves element identity)
      const keyedEl = document.createElement('test-lifecycle-keyed-nested-repeat-parent') as HTMLElement & {
        setGroups(g: Array<{ id: string; items: Array<{ id: string; value?: string }> }>): void;
      };
      mount.appendChild(keyedEl);
      keyedEl.setGroups([
        { id: 'a', items: [{ id: 'a0', value: 'A0' }] },
        { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
      ]);
      await flush();
      keyedEl.setGroups([
        { id: 'a', items: [{ id: 'a0', value: 'A0' }, { id: 'a1', value: 'A1' }, { id: 'a2', value: 'A2' }] },
        { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
      ]);
      await flush();
      keyedEl.setGroups([
        { id: 'a', items: [{ id: 'a2', value: 'A2' }, { id: 'a0', value: 'A0' }, { id: 'a1', value: 'A1' }] },
        { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
      ]);
      await flush();
      const beforeChildren = Array.from(keyedEl.shadowRoot!.querySelectorAll('test-lifecycle-child')) as Array<
        HTMLElement & { connectCalls: number; disconnectCalls: number }
      >;
      const beforeLifecycleTotal = beforeChildren.reduce((sum, c) => sum + c.connectCalls + c.disconnectCalls, 0);
      const hasMoveBefore = typeof (keyedEl.shadowRoot as ShadowRoot & { moveBefore?: unknown }).moveBefore === 'function';
      keyedEl.setGroups([
        { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
        { id: 'a', items: [{ id: 'a2', value: 'A2' }, { id: 'a0', value: 'A0' }, { id: 'a1', value: 'A1' }] },
      ]);
      await flush();
      const afterSwap1 = readSeq(keyedEl.shadowRoot!);
      keyedEl.setGroups([
        { id: 'a', items: [{ id: 'a2', value: 'A2' }, { id: 'a0', value: 'A0' }, { id: 'a1', value: 'A1' }] },
        { id: 'b', items: [{ id: 'b0', value: 'B0' }] },
      ]);
      await flush();
      const afterSwap2 = readSeq(keyedEl.shadowRoot!);
      const afterChildren = Array.from(keyedEl.shadowRoot!.querySelectorAll('test-lifecycle-child')) as Array<
        HTMLElement & { connectCalls: number; disconnectCalls: number }
      >;
      const lifecycleChurn = afterChildren.reduce((sum, c) => sum + c.connectCalls + c.disconnectCalls, 0) - beforeLifecycleTotal;
      const identityPreserved = beforeChildren.length === afterChildren.length
        && beforeChildren.every((node, i) => afterChildren[i] === node);

      // 3. 3-level deep <for><for><for> move-storm shape
      const deep = document.createElement('test-lifecycle-deep-keyed-nested-repeat-parent') as HTMLElement & {
        setGroups(g: Array<{ id: string; sections: Array<{ id: string; items: Array<{ id: string; value?: string }> }> }>): void;
      };
      mount.appendChild(deep);
      const makeDeep = (count: number) => [
        {
          id: 'g0',
          sections: [
            { id: 's0', items: Array.from({ length: count }, (_, i) => ({ id: `i${i}`, value: `I${i}` })) },
            { id: 's1', items: [{ id: 'j0', value: 'J0' }] },
          ],
        },
        {
          id: 'g1',
          sections: [{ id: 's2', items: [{ id: 'k0', value: 'K0' }] }],
        },
      ];
      deep.setGroups(makeDeep(1));
      await flush();
      const deepProbe = instrument(deep.shadowRoot!);
      for (let count = 2; count <= 6; count++) {
        deep.setGroups(makeDeep(count));
        await flush();
      }
      const deepCounts = deepProbe.read();
      deepProbe.stop();
      const deepSeq = readSeq(deep.shadowRoot!);

      return {
        flatResults, afterSwap1, afterSwap2, identityPreserved,
        hasMoveBefore, lifecycleChurn, deepCounts, deepSeq,
      };
    });

    for (const tag of [
      'test-lifecycle-positional-nested-repeat-parent',
      'test-lifecycle-keyed-nested-repeat-parent',
    ]) {
      const r = result.flatResults[tag];
      expect(r.existingMoves).toBe(0);
      expect(r.removedFollowing).toBe(0);
      expect(r.seqs[0]).toEqual(['g:a', 'c:A0', 'c:A1', 'g:b', 'c:B0', 'g:c', 'c:C0']);
      expect(r.seqs[1]).toEqual(['g:a', 'c:A0', 'c:A1', 'c:A2', 'g:b', 'c:B0', 'g:c', 'c:C0']);
      expect(r.seqs[2]).toEqual(['g:a', 'c:A0', 'c:A1', 'c:A2', 'c:A3', 'g:b', 'c:B0', 'g:c', 'c:C0']);
      expect(r.seqs[3]).toEqual(['g:a', 'c:A0', 'c:A1', 'c:A2', 'c:A3', 'c:A4', 'g:b', 'c:B0', 'g:c', 'c:C0']);
      expect(r.seqs[4]).toEqual(['g:a', 'g:b', 'c:B0', 'g:c', 'c:C0']);
      expect(r.seqs[5]).toEqual(['g:a', 'c:A9', 'g:b', 'c:B0', 'g:c', 'c:C0', 'c:C1', 'g:d', 'c:D0']);
    }

    expect(result.afterSwap1).toEqual(['g:b', 'c:B0', 'g:a', 'c:A2', 'c:A0', 'c:A1']);
    expect(result.afterSwap2).toEqual(['g:a', 'c:A2', 'c:A0', 'c:A1', 'g:b', 'c:B0']);
    expect(result.identityPreserved).toBe(true);
    if (result.hasMoveBefore) {
      expect(result.lifecycleChurn).toBe(0);
    }
    expect(result.deepCounts.existingMoves).toBe(0);
    expect(result.deepSeq).toEqual([
      'g:g0', 's:s0', 'c:I0', 'c:I1', 'c:I2', 'c:I3', 'c:I4', 'c:I5',
      's:s1', 'c:J0', 'g:g1', 's:s2', 'c:K0',
    ]);
  });
});
