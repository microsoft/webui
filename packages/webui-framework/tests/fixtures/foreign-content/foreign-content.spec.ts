// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { FLUSH_UPDATES } from '../../../src/render-scheduler.js';
import { expect, test } from '@playwright/test';
import type { Page } from '@playwright/test';
import type {} from './element.js';

const HTML = 'http://www.w3.org/1999/xhtml';
const SVG = 'http://www.w3.org/2000/svg';
const MATH = 'http://www.w3.org/1998/Math/MathML';

async function openFixture(page: Page, enforceTrustedTypes = false): Promise<void> {
  if (enforceTrustedTypes) {
    await page.route('**/foreign-content/fixture.html', async route => {
      const response = await route.fetch();
      await route.fulfill({
        response,
        headers: {
          ...response.headers(),
          'content-security-policy': "require-trusted-types-for 'script'; trusted-types webui",
        },
      });
    });
  }
  await page.goto('/foreign-content/fixture.html');
  await page.waitForFunction(() => {
    const hosts = [...document.querySelectorAll('test-foreign-content')];
    return hosts.length === 2 && hosts.every(host => host.ready);
  });
}

for (const enforced of [false, true]) {
  test(`conditional and repeated SVG shapes paint in their native namespace${enforced ? ' under Trusted Types' : ''}`, async ({ page }) => {
    await openFixture(page, enforced);
    const errors: string[] = [];
    page.on('pageerror', error => errors.push(error.message));
    for (let cycle = 0; cycle < 2; cycle++) {
      for (const button of await page.locator('test-foreign-content .toggle').all()) await button.click();
      await expect(page.locator('test-foreign-content .conditional-shape')).toHaveCount(2);
      const shapes = await page.locator('test-foreign-content .conditional-shape, test-foreign-content .nested-shape, test-foreign-content .point')
        .evaluateAll(elements => elements.map(element => ({
          namespace: element.namespaceURI,
          graphics: element instanceof SVGGraphicsElement,
          width: element.getBoundingClientRect().width,
          height: element.getBoundingClientRect().height,
        })));
      expect(shapes).toHaveLength(8);
      for (const shape of shapes) {
        expect(shape.namespace).toBe(SVG);
        expect(shape.graphics).toBe(true);
        expect(shape.width).toBeGreaterThan(0);
        expect(shape.height).toBeGreaterThan(0);
      }
      const reuse = await page.evaluate(() => {
        const host = document.querySelector('test-foreign-content');
        if (!host?.shadowRoot) throw new Error('Missing test host');
        const before = [...host.shadowRoot.querySelectorAll('.point')];
        host.reverseItems();
        host[Symbol.for('microsoft.webui.flushUpdates') as typeof FLUSH_UPDATES]();
        const after = [...host.shadowRoot.querySelectorAll('.point')];
        return before[0] === after[1] && before[1] === after[0];
      });
      expect(reuse).toBe(true);
      for (const button of await page.locator('test-foreign-content .toggle').all()) await button.click();
      await expect(page.locator('test-foreign-content .conditional-shape')).toHaveCount(0);
    }
    expect(errors).toEqual([]);
  });
}

test('one named block can be cloned in HTML and SVG without sharing incompatible cached DOM', async ({ page }) => {
  await openFixture(page);
  for (const button of await page.locator('test-foreign-content .toggle').all()) await button.click();
  await expect(page.locator('test-foreign-content .html-links a')).toHaveCount(2);
  expect(await page.locator('test-foreign-content .html-links a').evaluateAll(elements => elements.map(element => element.namespaceURI)))
    .toEqual([HTML, HTML]);
  expect(await page.locator('test-foreign-content .plot > a').evaluateAll(elements => elements.map(element => element.namespaceURI)))
    .toEqual([SVG, SVG]);
});

test('foreign parsed templates stay inert until their live children are imported', async ({ page }) => {
  await openFixture(page, true);
  for (let cycle = 1; cycle <= 2; cycle++) {
    for (const button of await page.locator('test-foreign-content .toggle').all()) await button.click();
    await expect(page.locator('test-foreign-content test-foreign-child')).toHaveCount(2);
    const constructions = await page.evaluate(() => {
      const child = customElements.get('test-foreign-child');
      if (!child || !('constructions' in child) || typeof child.constructions !== 'number') {
        throw new Error('Missing child constructor count');
      }
      return child.constructions;
    });
    expect(constructions).toBe(cycle * 2);
    for (const button of await page.locator('test-foreign-content .toggle').all()) await button.click();
    await expect(page.locator('test-foreign-content test-foreign-child')).toHaveCount(0);
  }
});

test('foreign integration points retain HTML and MathML children through nested staging and encoding changes', async ({ page }) => {
  await openFixture(page);
  for (const button of await page.locator('test-foreign-content .toggle').all()) await button.click();
  for (const selector of ['.foreign-html', '.math-html']) {
    expect(await page.locator(`test-foreign-content ${selector}`).evaluateAll(elements => elements.map(element => element.namespaceURI)))
      .toEqual([HTML, HTML]);
  }
  for (const selector of ['.math-symbol', '.math-glyph']) {
    expect(await page.locator(`test-foreign-content ${selector}`).evaluateAll(elements => elements.map(element => element.namespaceURI)))
      .toEqual([MATH, MATH]);
  }
  expect(await page.locator('test-foreign-content .math-number').evaluateAll(elements => elements.map(element => element.namespaceURI)))
    .toEqual([MATH, MATH, MATH, MATH]);
  expect(await page.locator('test-foreign-content .annotation-link').evaluateAll(elements => elements.map(element => element.namespaceURI)))
    .toEqual([HTML, MATH]);
  for (const [encoding, expected] of [
    ['APPLICATION/XHTML+XML', HTML], ['text/plain', MATH], ['TEXT/HTML', HTML],
  ]) {
    const namespace = await page.evaluate(next => {
      const host = document.querySelector('test-foreign-content');
      if (!host?.shadowRoot) throw new Error('Missing test host');
      host.show = false;
      host[Symbol.for('microsoft.webui.flushUpdates') as typeof FLUSH_UPDATES]();
      host.encoding = next;
      host.show = true;
      host[Symbol.for('microsoft.webui.flushUpdates') as typeof FLUSH_UPDATES]();
      return host.shadowRoot.querySelector('.annotation-link')?.namespaceURI;
    }, encoding);
    expect(namespace).toBe(expected);
  }
});

test('SVG noscript retains descendants, refs, events, and bindings while foreignObject noscript stays stripped', async ({ page }) => {
  await openFixture(page);
  const compiledHtml = await page.evaluate(() => {
    const webui = Reflect.get(window, '__webui') as
      | { templates?: Record<string, { h?: string }> }
      | undefined;
    return webui?.templates?.['test-foreign-content']?.h ?? '';
  });
  expect(compiledHtml).toContain('<noscript class="svg-noscript">');
  expect(compiledHtml).toContain('<g class="svg-noscript-group">');
  expect(compiledHtml).toContain('<text class="svg-noscript-label"></text>');
  expect(compiledHtml).toContain('<noscript data-foreign-noscript></noscript>');
  expect(compiledHtml).not.toContain('docked');

  const verifyHost = (selector: string) => page.evaluate(async (sel) => {
    const host = document.querySelector(sel) as (HTMLElement & {
      label: string;
      svgNoscriptGroup?: Element;
      svgNoscriptClicks: number;
      $whenRendered(): Promise<void>;
    }) | null;
    const root = host?.shadowRoot;
    if (!host || !root) throw new Error(`Missing host ${sel}`);
    const svgNs = root.querySelector('svg .svg-noscript');
    const group = root.querySelector('svg .svg-noscript-group');
    const text = root.querySelector('svg .svg-noscript-label');
    const foNs = root.querySelector('foreignObject noscript[data-foreign-noscript]');
    group?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    host.label = 'Updated SVG';
    await host.$whenRendered();
    return {
      svgNamespace: svgNs?.namespaceURI,
      groupNamespace: group?.namespaceURI,
      refMatches: host.svgNoscriptGroup === group,
      clicks: host.svgNoscriptClicks,
      updatedText: text?.textContent,
      foreignObjectInputCount: foNs?.querySelectorAll('input').length ?? -1,
    };
  }, selector);

  expect(await verifyHost('#html-encoding')).toEqual({
    svgNamespace: SVG,
    groupNamespace: SVG,
    refMatches: true,
    clicks: 1,
    updatedText: 'Updated SVG',
    foreignObjectInputCount: 0,
  });

  await page.evaluate(() => {
    const created = document.createElement('test-foreign-content');
    created.id = 'client-foreign-content';
    document.body.append(created);
  });
  await expect(page.locator('#client-foreign-content')).toHaveJSProperty('$ready', true);

  expect(await verifyHost('#client-foreign-content')).toEqual({
    svgNamespace: SVG,
    groupNamespace: SVG,
    refMatches: true,
    clicks: 1,
    updatedText: 'Updated SVG',
    foreignObjectInputCount: 0,
  });
});

test('named repeat with noscript and entity-encoded annotation-xml preserve per-use-site namespaces', async ({ page }) => {
  await openFixture(page);

  const metaSummary = await page.evaluate(() => {
    const webui = Reflect.get(window, '__webui') as
      | {
        templates?: Record<string, {
          h?: string;
          p?: (string | string[])[];
          r?: [string | number, string, number, ...unknown[]][];
          b?: { h?: string }[];
        }>;
      }
      | undefined;
    const tpl = webui?.templates?.['test-foreign-content'];
    const pathOf = (ref: string | number) => (typeof ref === 'number' ? tpl?.p?.[ref] : ref);
    const linkBlocks = (tpl?.r ?? []).filter(entry => pathOf(entry[0]) === 'links').map(entry => entry[2]);
    const noscriptBlocks = (tpl?.r ?? [])
      .filter(entry => pathOf(entry[0]) === 'noscriptItems')
      .map(entry => entry[2]);
    return {
      hasEncodedDead: tpl?.h?.includes('encoded-dead') ?? true,
      hasEncodedPlaceholder: tpl?.h?.includes('<noscript data-encoded-annotation-noscript></noscript>') ?? false,
      sharedLinkSameBlock: linkBlocks.length === 2 && linkBlocks[0] === linkBlocks[1],
      sharedNoscriptDistinctBlocks: noscriptBlocks.length === 2 && noscriptBlocks[0] !== noscriptBlocks[1],
    };
  });
  expect(metaSummary).toEqual({
    hasEncodedDead: false,
    hasEncodedPlaceholder: true,
    sharedLinkSameBlock: true,
    sharedNoscriptDistinctBlocks: true,
  });

  const verifySharedNoscript = (selector: string) => page.evaluate(async (sel) => {
    const host = document.querySelector(sel) as (HTMLElement & {
      toggle(): void;
      sharedSvgClicks: string[];
      $whenRendered(): Promise<void>;
    }) | null;
    const root = host?.shadowRoot;
    if (!host || !root) throw new Error(`Missing host ${sel}`);
    host.toggle();
    await host.$whenRendered();
    const svgGroup = root.querySelector('svg .shared-svg-group');
    const svgText = root.querySelector('svg .shared-svg-label');
    const htmlGroupCount = root.querySelectorAll('.html-noscript-items .shared-svg-group').length;
    const htmlNoscriptCount = root.querySelectorAll('.html-noscript-items noscript.shared-noscript-item').length;
    const encodedInputs = root.querySelectorAll('noscript[data-encoded-annotation-noscript] input').length;
    svgGroup?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    return {
      svgGroupNamespace: svgGroup?.namespaceURI,
      svgText: svgText?.textContent,
      clicks: [...host.sharedSvgClicks],
      htmlGroupCount,
      htmlNoscriptCount,
      encodedInputs,
    };
  }, selector);

  expect(await verifySharedNoscript('#html-encoding')).toEqual({
    svgGroupNamespace: SVG,
    svgText: 'Shared SVG noscript',
    clicks: ['n1'],
    htmlGroupCount: 0,
    htmlNoscriptCount: 1,
    encodedInputs: 0,
  });

  await page.evaluate(() => {
    const created = document.createElement('test-foreign-content');
    created.id = 'client-shared-noscript';
    document.body.append(created);
  });
  await expect(page.locator('#client-shared-noscript')).toHaveJSProperty('$ready', true);

  expect(await verifySharedNoscript('#client-shared-noscript')).toEqual({
    svgGroupNamespace: SVG,
    svgText: 'Shared SVG noscript',
    clicks: ['n1'],
    htmlGroupCount: 0,
    htmlNoscriptCount: 1,
    encodedInputs: 0,
  });
});
