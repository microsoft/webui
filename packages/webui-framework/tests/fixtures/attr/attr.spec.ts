// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('attr fixture', () => {
  test('creating an element does not run property effects in the constructor', async ({ page }) => {
    await page.goto('/attr/fixture.html');
    const result = await page.evaluate(() => {
      const host = document.createElement('test-attr');
      const constructorAttributes = host.getAttributeNames();
      const upgraded = host instanceof customElements.get('test-attr')!;
      document.body.appendChild(host);
      return { constructorAttributes, upgraded, role: host.getAttribute('role') };
    });
    expect(result).toEqual({ constructorAttributes: [], upgraded: true, role: 'status' });
  });

  test('reconciles initial properties after refs and internals exist', async ({ page }) => {
    await page.goto('/attr/fixture.html');
    const initial = await page.locator('test-attr').first().evaluate((host) =>
      (host as unknown as { changeLog: { name: string; oldValue: unknown; refReady: boolean; internalsReady: boolean }[] }).changeLog,
    );
    expect(initial.map(({ name }) => name)).toEqual(['label', 'displayValue', 'isActive']);
    for (const change of initial) {
      expect(change).toMatchObject({
        refReady: true,
        internalsReady: true,
      });
      expect(change.oldValue).toBeUndefined();
    }
  });

  test('reflects attributes and invokes each property callback synchronously', async ({ page }) => {
    await page.goto('/attr/fixture.html');
    const result = await page.locator('test-attr').first().evaluate((host) => {
      const el = host as HTMLElement & {
        label: string;
        isActive: boolean;
        changeLog: { name: string; oldValue: unknown; value: unknown; refReady: boolean; internalsReady: boolean }[];
      };
      const initialCount = el.changeLog.length;
      el.label = 'Intermediate';
      el.label = 'Final';
      el.isActive = true;
      return {
        attributeImmediately: el.getAttribute('label'),
        boolImmediately: el.hasAttribute('is-active'),
        newCalls: el.changeLog.slice(initialCount),
      };
    });
    expect(result.attributeImmediately).toBe('Final');
    expect(result.boolImmediately).toBe(true);
    expect(result.newCalls).toEqual([
      { name: 'label', oldValue: 'Status', value: 'Intermediate', refReady: true, internalsReady: true },
      { name: 'label', oldValue: 'Intermediate', value: 'Final', refReady: true, internalsReady: true },
      { name: 'isActive', oldValue: false, value: true, refReady: true, internalsReady: true },
    ]);
  });

  test('invokes reentrant property callbacks without losing writes', async ({ page }) => {
    await page.goto('/attr/fixture.html');
    const result = await page.locator('test-attr').first().evaluate((host) => {
      const el = host as HTMLElement & {
        label: string;
        displayValue: string;
        changeLog: { name: string; oldValue: unknown; value: unknown }[];
        labelChanged(oldValue: unknown, value: string): void;
      };
      const proto = Object.getPrototypeOf(el) as typeof el;
      const original = proto.labelChanged;
      proto.labelChanged = function (oldValue, value) {
        original.call(this, oldValue, value);
        this.displayValue = 'From callback';
      };
      try {
        const initialCount = el.changeLog.length;
        el.label = 'Changed';
        return {
          calls: el.changeLog.slice(initialCount).map(({ name, oldValue, value }) =>
            ({ name, oldValue, value })),
          displayValue: el.displayValue,
        };
      } finally {
        proto.labelChanged = original;
      }
    });
    expect(result).toEqual({
      calls: [
        { name: 'label', oldValue: 'Status', value: 'Changed' },
        { name: 'displayValue', oldValue: 'Ready', value: 'From callback' },
      ],
      displayValue: 'From callback',
    });
  });

  test('does not rerun initial effects on move or lose changes while disconnected', async ({ page }) => {
    await page.goto('/attr/fixture.html');
    const result = await page.locator('test-attr').first().evaluate(async (host) => {
      const el = host as HTMLElement & {
        label: string;
        changeLog: { name: string; oldValue: unknown; value: unknown }[];
      };
      const initial = el.changeLog.length;
      el.remove();
      el.label = 'Detached';
      await new Promise<void>((resolve) => queueMicrotask(resolve));
      const whileDetached = el.changeLog.length;
      document.body.appendChild(el);
      return {
        initial, whileDetached,
        calls: el.changeLog.slice(initial).map(({ name, oldValue, value }) =>
          ({ name, oldValue, value })),
        role: el.getAttribute('role'),
      };
    });
    expect(result.initial).toBe(3);
    expect(result.whileDetached).toBe(3);
    expect(result.calls).toEqual([{ name: 'label', oldValue: 'Status', value: 'Detached' }]);
    expect(result.role).toBe('status');
  });

  test('retains unprocessed disconnected callbacks after an effect throws', async ({ page }) => {
    await page.goto('/attr/fixture.html');
    const result = await page.locator('test-attr').first().evaluate(async (host) => {
      const el = host as HTMLElement & {
        label: string;
        displayValue: string;
        changeLog: { name: string; value: unknown }[];
        labelChanged(oldValue: unknown, value: string): void;
      };
      const initialCount = el.changeLog.length;
      el.remove();
      el.label = 'Rejected';
      el.displayValue = 'Retained';
      const proto = Object.getPrototypeOf(el) as typeof el;
      const original = proto.labelChanged;
      proto.labelChanged = () => { throw new Error('reconnect effect failed'); };
      let error: string | undefined;
      try {
        document.body.appendChild(el);
      } catch (caught) {
        error = (caught as Error).message;
      } finally {
        proto.labelChanged = original;
      }
      // Re-attach once the throwing callback is restored; the retained
      // unprocessed `displayValue` callback must flush without re-firing `label`.
      el.remove();
      document.body.appendChild(el);
      await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
      return {
        error,
        calls: el.changeLog.slice(initialCount).map(({ name, value }) => ({ name, value })),
      };
    });
    expect(result.calls).toEqual([{ name: 'displayValue', value: 'Retained' }]);
    if (result.error !== undefined) expect(result.error).toBe('reconnect effect failed');
  });

  test('preserves an own property set before custom-element upgrade', async ({ page }) => {
    await page.addInitScript(() => {
      const host = document.createElement('test-attr') as HTMLElement & { label: string };
      host.label = 'Before upgrade';
      (window as Window & { preUpgradeHost?: HTMLElement }).preUpgradeHost = host;
    });
    await page.goto('/attr/fixture.html');
    const result = await page.evaluate(() => {
      const host = (window as Window & { preUpgradeHost?: HTMLElement }).preUpgradeHost!;
      document.body.appendChild(host);
      return {
        property: (host as HTMLElement & { label: string }).label,
        attribute: host.getAttribute('label'),
        upgraded: host instanceof customElements.get('test-attr')!,
      };
    });
    expect(result).toEqual({
      property: 'Before upgrade', attribute: 'Before upgrade', upgraded: true,
    });
  });

  test.beforeEach(async ({ page }) => {
    await page.goto('/attr/fixture.html');
    await page.waitForSelector('test-attr');
    await page.waitForFunction(() => {
      const el = document.querySelector('test-attr');
      return el && el.matches(':defined');
    });
  });

  test('updates custom attribute names reactively', async ({ page }) => {
    await page.evaluate(() => {
      document.querySelector('test-attr')?.setAttribute('display-value', 'Paused');
    });

    await expect(page.locator('test-attr .display')).toHaveText('Paused');
  });

  test('reflects direct @attr property updates to host attributes', async ({ page }) => {
    await page.evaluate(() => {
      const host = document.querySelector('test-attr') as { label: string; displayValue: string } | null;
      if (host) {
        host.label = 'bob';
        host.displayValue = 'Visible';
      }
    });

    await expect(page.locator('test-attr')).toHaveAttribute('label', 'bob');
    await expect(page.locator('test-attr')).toHaveAttribute('display-value', 'Visible');
    await expect(page.locator('test-attr .label')).toHaveText('bob');
    await expect(page.locator('test-attr .display')).toHaveText('Visible');
  });

  test('reflects @attr values applied through setState', async ({ page }) => {
    await page.evaluate(() => {
      const host = document.querySelector('test-attr') as {
        label: string;
        displayValue: string;
        setState(state: Record<string, unknown>): void;
      } | null;
      host?.setState({ label: 'State Label', displayValue: 'State Value' });
    });

    await expect(page.locator('test-attr')).toHaveAttribute('label', 'State Label');
    await expect(page.locator('test-attr')).toHaveAttribute('display-value', 'State Value');
    await expect(page.locator('test-attr .label')).toHaveText('State Label');
    await expect(page.locator('test-attr .display')).toHaveText('State Value');
  });

  test('reflects @attr property values set before connection', async ({ page }) => {
    await page.evaluate(() => {
      const host = document.createElement('test-attr') as HTMLElement & {
        label: string;
        displayValue: string;
      };
      host.id = 'dynamic-attr';
      host.label = 'Preconnect';
      host.displayValue = 'Before Append';
      document.body.appendChild(host);
    });
    await page.waitForFunction(() => {
      return (document.querySelector('#dynamic-attr'))?.matches(':defined') === true;
    });

    await expect(page.locator('#dynamic-attr')).toHaveAttribute('label', 'Preconnect');
    await expect(page.locator('#dynamic-attr')).toHaveAttribute('display-value', 'Before Append');
    await expect(page.locator('#dynamic-attr .label')).toHaveText('Preconnect');
    await expect(page.locator('#dynamic-attr .display')).toHaveText('Before Append');
  });

  test('keeps event markers from hijacking attr hydration targets', async ({ page }) => {
    await page.evaluate(() => {
      const host = document.querySelector('test-attr') as { ctaHref: string } | null;
      if (host) {
        host.ctaHref = '/cart';
      }
    });

    await expect(page.locator('test-attr .cta')).toHaveAttribute('href', '/cart');
    await expect(page.locator('test-attr .logo')).toHaveAttribute('href', '/');
  });

  test('boolean attr becomes false when attribute is removed', async ({ page }) => {
    await page.evaluate(() => {
      const el = document.querySelector('test-attr')!;
      el.setAttribute('is-active', '');
      el.removeAttribute('is-active');
    });

    const active = await page.evaluate(() => {
      return (document.querySelector('test-attr') as any).isActive;
    });
    expect(active).toBe(false);
  });

  test('boolean attr updates template bindings', async ({ page }) => {
    await expect(page.locator('test-attr .bool-target')).not.toHaveAttribute('data-active');
    await expect(page.locator('test-attr')).not.toHaveAttribute('is-active');

    await page.evaluate(() => {
      (document.querySelector('test-attr') as any).isActive = true;
    });

    await expect(page.locator('test-attr')).toHaveAttribute('is-active', '');
    await expect(page.locator('test-attr .bool-target')).toHaveAttribute('data-active', '');

    await page.evaluate(() => {
      (document.querySelector('test-attr') as any).isActive = false;
    });

    await expect(page.locator('test-attr')).not.toHaveAttribute('is-active');
    await expect(page.locator('test-attr .bool-target')).not.toHaveAttribute('data-active');
  });

  test('boolean attr sets checkbox checked property', async ({ page }) => {
    await expect(page.locator('test-attr .bool-check')).not.toBeChecked();

    await page.evaluate(() => {
      (document.querySelector('test-attr') as any).isActive = true;
    });

    await expect(page.locator('test-attr .bool-check')).toBeChecked();

    await page.evaluate(() => {
      (document.querySelector('test-attr') as any).isActive = false;
    });

    await expect(page.locator('test-attr .bool-check')).not.toBeChecked();
  });

  test('mixed attribute with prefix and suffix', async ({ page }) => {
    await expect(page.locator('test-attr .mixed-class')).toHaveAttribute('data-tag', 'prefix-demo-suffix');

    await page.evaluate(() => {
      (document.querySelector('test-attr') as any).tag = 'live';
    });

    await expect(page.locator('test-attr .mixed-class')).toHaveAttribute('data-tag', 'prefix-live-suffix');
  });

  test('$flush() commits reactive DOM updates synchronously without renderCompletion, including from Changed callbacks', async ({ page }) => {
    const result = await page.locator('test-attr').first().evaluate((host) => {
      const el = host as HTMLElement & {
        label: string;
        displayValue: string;
        $flush(): void;
        labelChanged(oldValue: unknown, value: string): void;
        onAttrChange?: (name: string) => void;
      };
      const labelEl = el.shadowRoot!.querySelector('.label')!;
      const displayEl = el.shadowRoot!.querySelector('.display')!;

      el.label = 'SyncLabel';
      el.displayValue = 'SyncValue';
      const beforeFlush = { label: labelEl.textContent, display: displayEl.textContent };
      el.$flush();
      const afterFlush = { label: labelEl.textContent, display: displayEl.textContent };

      // Re-entrant $flush() inside a <property>Changed callback must commit both
      // the triggering property and any derived property written by the callback.
      const proto = Object.getPrototypeOf(el) as typeof el;
      const original = proto.labelChanged;
      let observedInsideChanged: { label: string | null; display: string | null } | undefined;
      proto.labelChanged = function (oldValue, value) {
        original.call(this, oldValue, value);
        this.displayValue = `${value}:derived`;
        this.$flush();
        observedInsideChanged = {
          label: labelEl.textContent,
          display: displayEl.textContent,
        };
      };
      try {
        el.label = 'Reentrant';
      } finally {
        proto.labelChanged = original;
      }

      // Calling $flush() inside attributeChangedCallback triggered by @attr reflection
      // must also observe the written property already queued and committed.
      let observedInACB: string | null = null;
      el.onAttrChange = (name: string) => {
        if (name === 'label') {
          el.$flush();
          observedInACB = labelEl.textContent;
        }
      };
      try {
        el.label = 'ReflectedSync';
      } finally {
        el.onAttrChange = undefined;
      }

      return { beforeFlush, afterFlush, observedInsideChanged, observedInACB };
    });

    expect(result).toEqual({
      beforeFlush: { label: 'Status', display: 'Ready' },
      afterFlush: { label: 'SyncLabel', display: 'SyncValue' },
      observedInsideChanged: { label: 'Reentrant', display: 'Reentrant:derived' },
      observedInACB: 'ReflectedSync',
    });
  });
});

