// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test('noscript fallback remains real HTML when scripting is disabled', async ({ browser }) => {
  const context = await browser.newContext({ javaScriptEnabled: false });
  try {
    const page = await context.newPage();
    await page.goto('/light-dom/fixture.html');
    await expect(page.locator('#light-root noscript[data-fallback="density"] input').first()).toHaveValue('docked');
  } finally {
    await context.close();
  }
});

test('SSR-hydrated noscript keeps exact post-noscript bindings without hydration mismatch', async ({ page }) => {
  const warnings: string[] = [];
  const errors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'warning') warnings.push(msg.text());
  });
  page.on('pageerror', (error) => errors.push(error.message));

  await page.goto('/light-dom/fixture.html');
  const child = page.locator('#light-root > .child-boundary > test-light-child').first();
  await expect(child).toHaveJSProperty('$ready', true);

  const compiledHtml = await page.evaluate(() => {
    const webui = Reflect.get(window, '__webui') as
      | { templates?: Record<string, { h?: string }> }
      | undefined;
    return webui?.templates?.['test-light-child']?.h ?? '';
  });
  expect(compiledHtml).toContain('<noscript data-fallback="density"></noscript>');
  expect(compiledHtml).not.toContain('docked');
  expect(compiledHtml).not.toContain('255, 0, 255');

  expect(await child.locator('form').evaluate(form => {
    if (!(form instanceof HTMLFormElement)) throw new Error('Expected form');
    return new FormData(form).getAll('density');
  })).toEqual(['minimal']);
  await expect(child.locator('noscript input')).toHaveCount(0);
  await expect(child.locator('.after-fallback')).toHaveText('After fallback');
  await expect(child.locator('.after-fallback')).not.toHaveCSS('color', 'rgb(255, 0, 255)');
  await expect(child.locator('.after-action')).toHaveText('Count: 0');
  expect(await child.locator('noscript').evaluate(el => el.nextSibling?.textContent?.trim())).toBe('After');

  await child.locator('.after-action').click();
  await expect(child.locator('.after-action')).toHaveText('Count: 1');

  await child.evaluate(async host => {
    const target = host as HTMLElement & {
      afterText: string;
      afterLabel: string;
      $whenRendered(): Promise<void>;
    };
    target.afterText = 'Hydrated sibling';
    target.afterLabel = 'Hydrated label';
    await target.$whenRendered();
  });
  expect(await child.locator('noscript').evaluate(el => el.nextSibling?.textContent?.trim())).toBe('Hydrated sibling');
  await expect(child.locator('.after-fallback')).toHaveText('Hydrated label');

  expect(warnings).toEqual([]);
  expect(errors).toEqual([]);
});

test.describe('light-dom pipeline', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/light-dom/fixture.html');
    await expect(page.locator('#light-root')).toHaveJSProperty('$ready', true);
    await expect(page.locator('#shadow-opt-in')).toHaveJSProperty('$ready', true);
  });

  test('unwrapped component uses Light DOM and applies global CSS', async ({ page }) => {
    await expect(page.locator('test-light-dom .greeting')).toHaveText('Hello');
    await expect(page.locator('test-light-dom .name')).toHaveText('World');
    await expect(page.locator('test-light-dom .greeting')).toHaveCSS(
      'color',
      'rgb(12, 34, 56)',
    );
    await expect(page.locator('test-light-dom .greeting')).toHaveCSS(
      'background-color',
      'rgb(255, 0, 0)',
    );
    await expect(page.locator('test-light-dom .child-boundary')).toHaveCSS(
      'border-top-width',
      '5px',
    );

    const result = await page.locator('#light-root').evaluate((host) => {
      return {
        hasShadow: !!host.shadowRoot,
        hasLightMarker: host.hasAttribute('data-wl'),
        globalCss: Array.from(
          document.head.querySelectorAll('style[data-webui-resource]'),
          style => style.textContent,
        ).some(css => css?.includes('.greeting')),
      };
    });
    expect(result).toEqual({
      hasShadow: false,
      hasLightMarker: false,
      globalCss: true,
    });
  });

  test('installs the Light parent/child closure in order and deduplicates client mounts', async ({ page }) => {
    const resourceIds = () => page.locator(
      'head > [data-webui-resource]',
    ).evaluateAll(elements => elements.map(
      element => element.getAttribute('data-webui-resource'),
    ));

    expect(await resourceIds()).toEqual(['test-light-dom', 'test-light-child']);
    await expect(page.locator('#light-root > .child-boundary > test-light-child')).toHaveCount(2);

    await page.locator('#light-root').evaluate((host) => {
      const spawnChild = Reflect.get(host, 'spawnChild');
      if (typeof spawnChild !== 'function') {
        throw new Error('Missing spawnChild()');
      }
      Reflect.apply(spawnChild, host, []);
    });

    await expect(page.locator('.client-children > test-light-child')).toHaveCount(1);
    await expect(page.locator('.client-children .child-label')).toHaveCSS(
      'color',
      'rgb(34, 139, 34)',
    );
    expect(await resourceIds()).toEqual(['test-light-dom', 'test-light-child']);
  });

  test('client-created noscript fallback does not submit duplicate scalar fields', async ({ page }) => {
    await page.locator('#light-root').evaluate(host => {
      const spawn = Reflect.get(host, 'spawnChild');
      if (typeof spawn !== 'function') throw new Error('Missing spawnChild()');
      Reflect.apply(spawn, host, []);
    });
    const child = page.locator('.client-children > test-light-child');
    await expect(child).toHaveJSProperty('$ready', true);
    expect(await child.locator('form').evaluate(form => {
      if (!(form instanceof HTMLFormElement)) throw new Error('Expected form');
      return new FormData(form).getAll('density');
    })).toEqual(['minimal']);
    await expect(child.locator('noscript input')).toHaveCount(0);
    await expect(child.locator('noscript')).toHaveAttribute('data-fallback', 'density');
    expect(await child.locator('noscript').evaluate(el => el.innerHTML)).toBe('');
    await expect(child.locator('.after-fallback')).toHaveText('After fallback');
    await expect(child.locator('.after-fallback')).not.toHaveCSS('color', 'rgb(255, 0, 255)');
    await expect(child.locator('.after-action')).toHaveText('Count: 0');
    expect(await child.locator('noscript').evaluate(el => el.nextSibling?.textContent?.trim())).toBe('After');

    await child.locator('.after-action').click();
    await expect(child.locator('.after-action')).toHaveText('Count: 1');

    await child.evaluate(async host => {
      const target = host as HTMLElement & {
        afterText: string;
        afterLabel: string;
        $whenRendered(): Promise<void>;
      };
      target.afterText = 'Client sibling';
      target.afterLabel = 'Client label';
      await target.$whenRendered();
    });
    expect(await child.locator('noscript').evaluate(el => el.nextSibling?.textContent?.trim())).toBe('Client sibling');
    await expect(child.locator('.after-fallback')).toHaveText('Client label');
  });

  test('global Light CSS reaches nested Light hosts and internals', async ({ page }) => {
    const child = page.locator('test-light-child').first();

    // The nested host is declared by the parent template, and global CSS
    // applies its host rule normally.
    await expect(child).toHaveCSS('outline-color', 'rgb(1, 2, 3)');
    await expect(child).toHaveCSS('display', 'block');

    // The parent and child both use `.child-label`; the child stylesheet is
    // later in the closure, so its rule wins by normal cascade order.
    await expect(child.locator('.child-label')).toHaveCSS(
      'color',
      'rgb(34, 139, 34)',
    );

    await expect(child).not.toHaveAttribute('data-wl');
    const markerNames = await child.evaluate((host) => [
      ...host.getAttributeNames(),
      ...(host.querySelector('.child-label')?.getAttributeNames() ?? []),
    ].filter(name => name.startsWith('data-wl')));
    expect(markerNames).toEqual([]);
  });

  test('Shadow opt-in cuts the Document closure and projects a native slot', async ({ page }) => {
    const result = await page.locator('#shadow-opt-in').evaluate((host) => {
      const root = host.shadowRoot;
      const slot = root?.querySelector('slot');
      return {
        hasShadow: !!root,
        lightMarker: host.hasAttribute('data-wl'),
        projected: slot instanceof HTMLSlotElement
          ? slot.assignedElements().map(element => element.textContent?.trim())
          : [],
        resourceIds: root
          ? Array.from(root.children)
            .filter(element => element.hasAttribute('data-webui-resource'))
            .map(element => element.getAttribute('data-webui-resource'))
          : [],
        nestedLightMarkerCount: root?.querySelectorAll(
          'test-shadow-light-child[data-wl]',
        ).length ?? 0,
        nestedColor: (() => {
          const label = root?.querySelector('.nested-label');
          return label instanceof HTMLElement ? getComputedStyle(label).color : null;
        })(),
      };
    });

    expect(result).toEqual({
      hasShadow: true,
      lightMarker: false,
      projected: ['Projected label'],
      resourceIds: ['test-shadow-opt-in', 'test-shadow-light-child'],
      nestedLightMarkerCount: 0,
      nestedColor: 'rgb(70, 130, 180)',
    });
    await expect(page.locator('#shadow-opt-in > .projected')).toHaveCSS(
      'color',
      'rgb(128, 0, 128)',
    );

    const documentResources = await page.locator(
      'head > [data-webui-resource]',
    ).evaluateAll(elements => elements.map(
      element => element.getAttribute('data-webui-resource'),
    ));
    expect(documentResources).not.toContain('test-shadow-opt-in');
    expect(documentResources).not.toContain('test-shadow-light-child');
  });
});
