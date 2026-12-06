// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { TestOptionalState } from './element.js';

test.describe('optional template state fixture', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/optional-template-state/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-optional-state');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });
  });

  test('hydrates template-only bindings without public observables', async ({ page }) => {
    await expect(page.locator('test-optional-state .heading')).toHaveText('Server heading');
    await expect(page.locator('test-optional-state .count')).toHaveText('Count: 2');
    await expect(page.locator('test-optional-state .selected')).toHaveText('Selected: off');
    await expect(page.locator('test-optional-state .details-link')).toHaveAttribute('href', '/items/42');
    await expect(page.locator('test-optional-state .item')).toHaveText(['Ada', 'Grace']);
    await expect(page.locator('test-optional-state .details')).toHaveCount(0);

    const exposesTemplateOnlyState = await page.evaluate(() => {
      const host = document.querySelector('test-optional-state') as unknown as Record<string, unknown>;
      return Object.prototype.hasOwnProperty.call(host, 'heading') ||
        Object.prototype.hasOwnProperty.call(host, 'items') ||
        Object.prototype.hasOwnProperty.call(host, 'showDetails');
    });
    expect(exposesTemplateOnlyState).toBe(false);
  });

  for (const write of ['before', 'during'] as const) {
    test(`same-turn reconnect preserves projected SSR with a write ${write} the move`, async ({ page }) => {
      const result = await page.locator('test-optional-state').evaluate(async (element, write) => {
        const host = element as TestOptionalState;
        const root = host.shadowRoot!;
        const heading = root.querySelector('h1')!;
        const parent = host.parentNode!;
        if (write === 'before') {
          host.toggle();
          await host.$whenRendered();
        }
        host.remove();
        if (write === 'during') host.toggle();
        parent.appendChild(host);
        return {
          retained: root.querySelector('h1') === heading,
          heading: heading.textContent,
          hidden: heading.hidden,
          selected: root.querySelector('.selected')!.textContent,
        };
      }, write);
      expect(result).toEqual({
        retained: true, heading: 'Server heading', hidden: false, selected: 'Selected: on',
      });
    });
  }

  test('updates omitted template bindings through setState', async ({ page }) => {
    await page.evaluate(() => {
      const host = document.querySelector('test-optional-state') as {
        setState(state: Record<string, unknown>): void;
      } | null;
      host?.setState({
        heading: 'Updated heading',
        count: 3,
        selectedId: '99',
        items: [
          { name: 'Linus' },
          { name: 'Radia' },
          { name: 'Margaret' },
        ],
        childPayload: { label: 'Updated child payload' },
        showDetails: true,
        details: 'Loaded from hidden state',
      });
    });

    await expect(page.locator('test-optional-state .heading')).toHaveText('Updated heading');
    await expect(page.locator('test-optional-state .count')).toHaveText('Count: 3');
    await expect(page.locator('test-optional-state .details-link')).toHaveAttribute('href', '/items/99');
    await expect(page.locator('test-optional-state test-nonobservable-child')).toHaveAttribute('data-payload-label', 'Updated child payload');
    await expect(page.locator('test-optional-state .item')).toHaveText(['Linus', 'Radia', 'Margaret']);
    await expect(page.locator('test-optional-state .details')).toHaveText('Loaded from hidden state');
  });

  test('updates omitted template bindings when host attributes change', async ({ page }) => {
    await page.evaluate(() => {
      const host = document.querySelector('test-optional-state');
      host?.setAttribute('heading', 'Attribute heading');
      host?.setAttribute('selected-id', '123');
    });

    await expect(page.locator('test-optional-state .heading')).toHaveText('Attribute heading');
    await expect(page.locator('test-optional-state .details-link')).toHaveAttribute('href', '/items/123');
  });

  test('retains template-only strings for initially inactive reactive <if> branches without leaking static or unused siblings', async ({ page }) => {
    const warnings: string[] = [];
    page.on('console', msg => {
      if (msg.type() === 'warning' || msg.type() === 'error') warnings.push(msg.text());
    });
    await page.reload();
    await page.waitForFunction(() => {
      const el = document.querySelector('test-conditional-localized');
      return el && (el as unknown as { $ready?: boolean }).$ready === true;
    });

    const response = await page.request.get('/optional-template-state/fixture.html');
    expect(response.ok()).toBe(true);
    const html = await response.text();
    const match = html.match(/<script type="application\/json" id="webui-data">([\s\S]*?)<\/script>/);
    expect(match).not.toBeNull();
    const bootstrap = JSON.parse(match![1]) as { state: Record<string, unknown> };
    expect(bootstrap.state).toEqual({
      selected: 'off',
      visible: false,
      picked: '',
      partialRows: [{ id: 'r1' }, { id: 'r2' }],
      strings: {
        close: 'Localized Close',
        confirm: 'Localized Confirm',
        tip: 'Localized Tip',
      },
    });

    const host = page.locator('test-conditional-localized');
    await expect(host.locator('.static-title')).toHaveText('Static SSR Heading');
    await expect(host.locator('.static-row')).toHaveText(['Static One', 'Static Two']);
    await expect(host.locator('.row-title')).toHaveText(['SSR Row One', 'SSR Row Two']);
    await expect(host.locator('.cond-row-title')).toHaveText(['SSR Row One', 'SSR Row Two']);
    await expect(host.locator('.close-btn')).toHaveCount(0);
    await expect(host.locator('test-scriptless-tip .tip-btn')).toHaveCount(0);

    // Event args inside partial repeat work while repeat reconciliation preserves
    // SSR-only row.title both directly and inside an already-active <if>.
    await host.locator('.pick-row').nth(1).click();
    await expect(host.locator('.picked')).toHaveText('r2');
    await host.evaluate((el) => {
      const req = Symbol.for('microsoft.webui.requestUpdate');
      const flush = Symbol.for('microsoft.webui.flushUpdates');
      const target = el as unknown as Record<symbol, (p?: string) => void>;
      target[req]('partialRows');
      target[flush]();
    });
    await expect(host.locator('.row-title')).toHaveText(['SSR Row One', 'SSR Row Two']);
    await expect(host.locator('.cond-row-title')).toHaveText(['SSR Row One', 'SSR Row Two']);

    // Verify window.__webui.state is already cleared before mounting inactive <if> descendants.
    const bootstrapStillPresent = await page.evaluate(
      () => (window as unknown as { __webui?: { state?: unknown } }).__webui?.state !== undefined,
    );
    expect(bootstrapStillPresent).toBe(false);

    await host.locator('.toggle-dialog').click();
    await expect(host.locator('.close-btn')).toHaveCount(1);
    await expect(host.locator('.close-btn')).toHaveAttribute('aria-label', 'Localized Close');
    await expect(host.locator('test-localized-dialog .confirm-btn')).toHaveAttribute('aria-label', 'Localized Confirm');
    await expect(host.locator('test-localized-dialog .confirm-btn')).toHaveText('Custom');
    await expect(host.locator('test-scriptless-tip .tip-btn')).toHaveAttribute('aria-label', 'Localized Tip');
    await expect(host.locator('.static-title')).toHaveText('Static SSR Heading');
    await expect(host.locator('.static-row')).toHaveText(['Static One', 'Static Two']);

    // Verify toggling off and back on still preserves localized labels, child state, and static SSR DOM.
    await host.locator('.toggle-dialog').click();
    await expect(host.locator('.close-btn')).toHaveCount(0);
    await expect(host.locator('test-scriptless-tip .tip-btn')).toHaveCount(0);
    await host.locator('.toggle-dialog').click();
    await expect(host.locator('.close-btn')).toHaveAttribute('aria-label', 'Localized Close');
    await expect(host.locator('test-localized-dialog .confirm-btn')).toHaveAttribute('aria-label', 'Localized Confirm');
    await expect(host.locator('test-localized-dialog .confirm-btn')).toHaveText('Custom');
    await expect(host.locator('test-scriptless-tip .tip-btn')).toHaveAttribute('aria-label', 'Localized Tip');

    // Authoritative setState clears deleted keys on partial roots and updates partial repeats.
    await host.evaluate((el) => {
      const target = el as HTMLElement & { setState(s: Record<string, unknown>): void };
      target.setState({
        strings: {},
        partialRows: [{ id: 'r1', title: 'Updated Row One' }],
      });
    });
    await expect(host.locator('.close-btn')).not.toHaveAttribute('aria-label');
    await expect(host.locator('.row-title')).toHaveText(['Updated Row One']);
    await expect(host.locator('.cond-row-title')).toHaveText(['Updated Row One']);
    expect(warnings).toEqual([]);
  });

});
