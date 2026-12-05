// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Regression test: ShadowRoot options (`shadowrootdelegatesfocus` and
 * `shadowrootreferencetarget`) maintain parity between SSR Declarative Shadow
 * DOM and client-created component instances (`document.createElement`, `<if>`,
 * and structural reconnect remounts).
 */

import { chromium, expect, test } from '@playwright/test';

interface ShadowSnapshot {
  hasShadow: boolean;
  delegatesFocus: boolean | undefined;
  referenceTarget: string | null | undefined;
  supportsReferenceTarget: boolean;
}

test.describe('shadowroot-options: SSR and client parity', () => {
  test('SSR HTML preserves shadowroot options and emits compact metadata', async ({ request, page }) => {
    const response = await request.get('/shadowroot-options/fixture.html');
    expect(response.ok()).toBe(true);
    const html = await response.text();

    expect(html).toContain('<template shadowrootmode="open" shadowrootdelegatesfocus>');
    expect(html).toContain(
      '<template shadowrootmode="open" shadowrootdelegatesfocus shadowrootreferencetarget="inner-input">',
    );

    await page.goto('/shadowroot-options/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('#ssr-field') as { $ready?: boolean } | null;
      return el?.$ready === true;
    });

    const meta = await page.evaluate(() => {
      const templates = (window as unknown as {
        __webui?: { templates?: Record<string, { sd?: number; rt?: string }> };
      }).__webui?.templates;
      return {
        delegates: templates?.['test-delegates-field'],
        reftarget: templates?.['test-reftarget-field'],
        plain: templates?.['test-plain-shadow'],
      };
    });

    expect(meta.delegates?.sd).toBe(3);
    expect(meta.delegates?.rt).toBeUndefined();
    expect(meta.reftarget?.sd).toBe(3);
    expect(meta.reftarget?.rt).toBe('inner-input');
    expect(meta.plain?.sd).toBe(1);
    expect(meta.plain?.rt).toBeUndefined();
  });

  test('SSR-hydrated components delegate focus via host.focus() and <label for> with zero JS override', async ({ page }) => {
    await page.goto('/shadowroot-options/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('#ssr-field') as { $ready?: boolean } | null;
      return el?.$ready === true;
    });

    const ssrState = await page.evaluate((): {
      delegates: ShadowSnapshot;
      reftarget: ShadowSnapshot;
      plain: ShadowSnapshot;
    } => {
      const supportsReferenceTarget = 'referenceTarget' in ShadowRoot.prototype;
      const read = (selector: string): ShadowSnapshot => {
        const root = document.querySelector(selector)?.shadowRoot as
          (ShadowRoot & { referenceTarget?: string | null }) | null;
        return {
          hasShadow: !!root,
          delegatesFocus: root?.delegatesFocus,
          referenceTarget: root?.referenceTarget,
          supportsReferenceTarget,
        };
      };
      return {
        delegates: read('#ssr-field'),
        reftarget: read('#ssr-reftarget'),
        plain: read('#ssr-plain'),
      };
    });

    expect(ssrState.delegates.hasShadow).toBe(true);
    expect(ssrState.delegates.delegatesFocus).toBe(true);
    expect(ssrState.reftarget.hasShadow).toBe(true);
    expect(ssrState.reftarget.delegatesFocus).toBe(true);
    expect(ssrState.plain.hasShadow).toBe(true);
    expect(ssrState.plain.delegatesFocus).toBe(false);
    if (ssrState.reftarget.supportsReferenceTarget) {
      expect(ssrState.reftarget.referenceTarget).toBe('inner-input');
      expect(ssrState.delegates.referenceTarget ?? null).toBeNull();
      expect(ssrState.plain.referenceTarget ?? null).toBeNull();
    }

    // host.focus() focuses the inner <input> with no focus() override
    const focusedByHost = await page.evaluate(() => {
      const host = document.querySelector('#ssr-field') as HTMLElement;
      host.focus();
      const input = host.shadowRoot?.querySelector('input');
      return document.activeElement === host && host.shadowRoot?.activeElement === input;
    });
    expect(focusedByHost).toBe(true);

    // Blur and click <label for="ssr-field"> to verify native label focus delegation
    await page.evaluate(() => {
      (document.activeElement as HTMLElement | null)?.blur();
    });
    await page.locator('#ssr-label').click();
    const focusedByLabel = await page.evaluate(() => {
      const host = document.querySelector('#ssr-field') as HTMLElement;
      const input = host.shadowRoot?.querySelector('input');
      return document.activeElement === host && host.shadowRoot?.activeElement === input;
    });
    expect(focusedByLabel).toBe(true);
  });

  test('client-created components (createElement and <if>) forward delegatesFocus and referenceTarget', async ({ page }) => {
    await page.goto('/shadowroot-options/fixture.html');
    await page.waitForFunction(() => {
      const host = document.querySelector('#host') as { $ready?: boolean } | null;
      return host?.$ready === true;
    });

    // Spy on attachShadow to verify the exact ShadowRootInit dictionary forwarded
    // on every client-created component, regardless of runtime feature flags.
    const clientCreated = await page.evaluate(() => {
      const calls: Array<{ tag: string; init: ShadowRootInit & { referenceTarget?: string } }> = [];
      const originalAttachShadow = Element.prototype.attachShadow;
      Element.prototype.attachShadow = function (
        this: Element,
        init: ShadowRootInit,
      ): ShadowRoot {
        calls.push({
          tag: this.localName,
          init: { ...(init as ShadowRootInit & { referenceTarget?: string }) },
        });
        return originalAttachShadow.call(this, init);
      };

      try {
        const mount = document.querySelector('#client-mount')!;
        const delegates = document.createElement('test-delegates-field');
        delegates.id = 'client-field';
        mount.appendChild(delegates);

        const reftarget = document.createElement('test-reftarget-field');
        reftarget.id = 'client-reftarget';
        mount.appendChild(reftarget);

        const plain = document.createElement('test-plain-shadow');
        plain.id = 'client-plain';
        mount.appendChild(plain);

        // Also trigger conditional <if> client instantiation inside <test-options-host>
        const host = document.querySelector('#host') as HTMLElement & { showDynamic: boolean };
        host.showDynamic = true;

        return { calls };
      } finally {
        Element.prototype.attachShadow = originalAttachShadow;
      }
    });

    // Wait for <if> children to render and hydrate
    await page.waitForFunction(() => {
      const host = document.querySelector('#host');
      const ifField = host?.shadowRoot?.querySelector('#if-field') as
        ({ $ready?: boolean } & HTMLElement) | null;
      const ifRef = host?.shadowRoot?.querySelector('#if-reftarget') as
        ({ $ready?: boolean } & HTMLElement) | null;
      return ifField?.$ready === true && ifRef?.$ready === true;
    });

    // Verify attachShadow received the exact expected options for createElement instances
    expect(clientCreated.calls).toEqual([
      {
        tag: 'test-delegates-field',
        init: { mode: 'open', delegatesFocus: true, referenceTarget: undefined },
      },
      {
        tag: 'test-reftarget-field',
        init: { mode: 'open', delegatesFocus: true, referenceTarget: 'inner-input' },
      },
      {
        tag: 'test-plain-shadow',
        init: { mode: 'open', delegatesFocus: false, referenceTarget: undefined },
      },
    ]);

    // Verify live ShadowRoot properties on both createElement and <if> instances
    const snapshots = await page.evaluate(() => {
      const supportsReferenceTarget = 'referenceTarget' in ShadowRoot.prototype;
      const read = (el: Element | null): ShadowSnapshot => {
        const root = el?.shadowRoot as
          (ShadowRoot & { referenceTarget?: string | null }) | null;
        return {
          hasShadow: !!root,
          delegatesFocus: root?.delegatesFocus,
          referenceTarget: root?.referenceTarget,
          supportsReferenceTarget,
        };
      };
      const hostRoot = document.querySelector('#host')!.shadowRoot!;
      return {
        clientField: read(document.querySelector('#client-field')),
        clientRef: read(document.querySelector('#client-reftarget')),
        clientPlain: read(document.querySelector('#client-plain')),
        ifField: read(hostRoot.querySelector('#if-field')),
        ifRef: read(hostRoot.querySelector('#if-reftarget')),
      };
    });

    expect(snapshots.clientField.delegatesFocus).toBe(true);
    expect(snapshots.clientRef.delegatesFocus).toBe(true);
    expect(snapshots.clientPlain.delegatesFocus).toBe(false);
    expect(snapshots.ifField.delegatesFocus).toBe(true);
    expect(snapshots.ifRef.delegatesFocus).toBe(true);

    if (snapshots.clientRef.supportsReferenceTarget) {
      expect(snapshots.clientRef.referenceTarget).toBe('inner-input');
      expect(snapshots.ifRef.referenceTarget).toBe('inner-input');
      expect(snapshots.clientField.referenceTarget ?? null).toBeNull();
      expect(snapshots.clientPlain.referenceTarget ?? null).toBeNull();
    }

    // host.focus() on client-created element delegates focus to inner <input>
    const clientHostFocus = await page.evaluate(() => {
      const field = document.querySelector('#client-field') as HTMLElement;
      field.focus();
      const input = field.shadowRoot?.querySelector('input');
      return document.activeElement === field && field.shadowRoot?.activeElement === input;
    });
    expect(clientHostFocus).toBe(true);

    // Clicking <label for="client-field"> focuses inner <input> with zero JS handler
    await page.evaluate(() => {
      (document.activeElement as HTMLElement | null)?.blur();
    });
    await page.locator('#client-label').click();
    const clientLabelFocus = await page.evaluate(() => {
      const field = document.querySelector('#client-field') as HTMLElement;
      const input = field.shadowRoot?.querySelector('input');
      return document.activeElement === field && field.shadowRoot?.activeElement === input;
    });
    expect(clientLabelFocus).toBe(true);

    // host.focus() and <label for="if-field"> inside <if> shadow tree delegate focus
    const ifHostFocus = await page.evaluate(() => {
      const hostRoot = document.querySelector('#host')!.shadowRoot!;
      const field = hostRoot.querySelector('#if-field') as HTMLElement;
      field.focus();
      const input = field.shadowRoot?.querySelector('input');
      return hostRoot.activeElement === field && field.shadowRoot?.activeElement === input;
    });
    expect(ifHostFocus).toBe(true);

    await page.evaluate(() => {
      const hostRoot = document.querySelector('#host')!.shadowRoot!;
      (hostRoot.activeElement as HTMLElement | null)?.blur();
      (hostRoot.querySelector('#if-label') as HTMLElement).click();
    });
    const ifLabelFocus = await page.evaluate(() => {
      const hostRoot = document.querySelector('#host')!.shadowRoot!;
      const field = hostRoot.querySelector('#if-field') as HTMLElement;
      const input = field.shadowRoot?.querySelector('input');
      return hostRoot.activeElement === field && field.shadowRoot?.activeElement === input;
    });
    expect(ifLabelFocus).toBe(true);
  });

  test('structural reconnect remount preserves delegatesFocus', async ({ page }) => {
    await page.goto('/shadowroot-options/fixture.html');
    await page.waitForFunction(() => {
      const el = document.querySelector('#ssr-field') as { $ready?: boolean } | null;
      return el?.$ready === true;
    });

    // Disconnect and allow delayed cleanup to tear down the structural view,
    // then reconnect so $mountTemplate takes the remountStructuralTemplate path.
    const result = await page.evaluate(async () => {
      const mount = document.querySelector('#client-mount')!;
      const field = document.createElement('test-delegates-field') as HTMLElement & {
        showHint: boolean;
        $ready?: boolean;
      };
      mount.appendChild(field);
      field.showHint = true;
      await Promise.resolve();
      field.remove();
      // Wait for deferred disconnect cleanup (macrotask/timer)
      await new Promise(resolve => setTimeout(resolve, 60));
      mount.appendChild(field);
      await Promise.resolve();
      field.focus();
      const input = field.shadowRoot?.querySelector('input');
      const hint = field.shadowRoot?.querySelector('.hint');
      return {
        delegatesFocus: field.shadowRoot?.delegatesFocus,
        hintText: hint?.textContent,
        focusedInner: document.activeElement === field && field.shadowRoot?.activeElement === input,
      };
    });

    expect(result.delegatesFocus).toBe(true);
    expect(result.hintText).toBe('Hint');
    expect(result.focusedInner).toBe(true);
  });
});

test.describe('shadowroot-options: Blink ShadowRootReferenceTarget parity', () => {
  test('SSR and client-created components expose matching shadowRoot.referenceTarget', async ({ baseURL }) => {
    const refBrowser = await chromium.launch({
      args: [
        '--enable-blink-features=DeclarativeCSSModules,ShadowRootReferenceTarget',
      ],
    });
    try {
      const context = await refBrowser.newContext({ baseURL });
      const page = await context.newPage();
      await page.goto('/shadowroot-options/fixture.html');
      await page.waitForFunction(() => {
        const el = document.querySelector('#ssr-reftarget') as { $ready?: boolean } | null;
        return el?.$ready === true;
      });

      const result = await page.evaluate(() => {
        const supported = 'referenceTarget' in ShadowRoot.prototype;
        const mount = document.querySelector('#client-mount')!;
        const clientRef = document.createElement('test-reftarget-field');
        mount.appendChild(clientRef);
        const clientPlain = document.createElement('test-plain-shadow');
        mount.appendChild(clientPlain);
        const clientDelegates = document.createElement('test-delegates-field');
        mount.appendChild(clientDelegates);

        const readTarget = (el: Element | null) =>
          (el?.shadowRoot as (ShadowRoot & { referenceTarget?: string | null }) | null)
            ?.referenceTarget;

        return {
          supported,
          ssrRef: readTarget(document.querySelector('#ssr-reftarget')),
          clientRef: readTarget(clientRef),
          ssrPlain: readTarget(document.querySelector('#ssr-plain')),
          clientPlain: readTarget(clientPlain),
          clientDelegates: readTarget(clientDelegates),
        };
      });

      expect(result.supported).toBe(true);
      expect(result.ssrRef).toBe('inner-input');
      expect(result.clientRef).toBe('inner-input');
      // Unset `meta.rt` (undefined) must not coerce to `"undefined"`
      expect(result.ssrPlain ?? null).toBeNull();
      expect(result.clientPlain ?? null).toBeNull();
      expect(result.clientDelegates ?? null).toBeNull();
    } finally {
      await refBrowser.close();
    }
  });
});
