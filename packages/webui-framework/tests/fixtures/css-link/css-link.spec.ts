// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';

test.describe('css link fixture', () => {
  async function openFixture(page: Page): Promise<void> {
    await page.goto('/css-link/fixture.html');
    await page.waitForSelector('test-link-host .spawn');
  }

  test('client-created components apply link stylesheet styles', async ({ page }) => {
    await openFixture(page);

    // Host component should have green text from host.css
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const label = (host.shadowRoot ?? host).querySelector('.host-label');
      return label instanceof HTMLElement ? getComputedStyle(label).color : null;
    })).toBe('rgb(34, 139, 34)');

    // Spawn a client-created child component
    const relativeAsset = page.waitForRequest(request => {
      return new URL(request.url()).pathname === '/css-link/relative-marker.svg';
    });
    await page.locator('test-link-host .spawn').click();
    await relativeAsset;

    // Child component should have purple text from child.css
    // (styles applied via adoptedStyleSheets or <link>, either is correct)
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const label = (child?.shadowRoot ?? child)?.querySelector('.child-label');
      return label instanceof HTMLElement ? getComputedStyle(label).color : null;
    })).toBe('rgb(128, 0, 128)');

    const stylesheets = await page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return {
        adopted: child?.shadowRoot?.adoptedStyleSheets.length ?? 0,
        disabled:
          Array.from(
            child?.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]') ?? [],
          ).filter(link => (link as HTMLLinkElement).disabled).length,
        links: child?.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
      };
    });
    expect(stylesheets.links).toBe(2);
    expect(stylesheets).toMatchObject(
      stylesheets.adopted === 2
        ? { adopted: 2, disabled: 2 }
        : { adopted: 0, disabled: 0 },
    );

    await page.locator('test-link-host').evaluate(async (host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child') as
        | (HTMLElement & { message?: string })
        | null;
      child?.remove();
      await Promise.resolve();
      if (child) document.body.appendChild(child);
      if (child) child.message = 'after reconnect';
    });
    await expect.poll(async () => page.locator('test-link-child').evaluate(child => {
      return child.shadowRoot?.querySelector('.child-label')?.textContent ?? null;
    })).toBe('Child after reconnect');
  });

  test('reuses an attribute-matched preload and removes it after native load', async ({
    page,
  }) => {
    let requests = 0;
    await page.route('**/attributes.css', async route => {
      requests += 1;
      await route.fulfill({
        body: '.attribute-label { color: rgb(12, 34, 56); }\n',
        contentType: 'text/css',
        status: 200,
      });
    });
    await openFixture(page);

    await expect(page.evaluate(() => {
      const preload = Array.from(
        document.head.querySelectorAll<HTMLLinkElement>(
          'link[rel="preload"][as="style"]',
        ),
      ).find(link => new URL(link.href).pathname === '/css-link/attributes.css');
      return preload
        ? {
          as: preload.as,
          crossOrigin: preload.getAttribute('crossorigin'),
          integrity: preload.integrity,
          referrerPolicy: preload.referrerPolicy,
        }
        : null;
    })).resolves.toEqual({
      as: 'style',
      crossOrigin: 'anonymous',
      integrity: 'sha256-vADsiNbfyGjSNTts/BjSlWmFqX43h0n5YRSt1uYYo6U=',
      referrerPolicy: 'no-referrer',
    });

    await page.evaluate(() => {
      document.body.appendChild(
        document.createElement('test-link-attributes-child'),
      );
    });
    await expect.poll(async () => page.evaluate(() => {
      const child = document.querySelector('test-link-attributes-child');
      const label = child?.shadowRoot?.querySelector('.attribute-label');
      const preloads = Array.from(
        document.head.querySelectorAll<HTMLLinkElement>(
          'link[rel="preload"][as="style"]',
        ),
      ).filter(link => {
        return new URL(link.href).pathname === '/css-link/attributes.css';
      }).length;
      return {
        adopted: child?.shadowRoot?.adoptedStyleSheets.length ?? 0,
        color:
          label instanceof HTMLElement ? getComputedStyle(label).color : null,
        preloads,
      };
    })).toEqual({
      adopted: 1,
      color: 'rgb(12, 34, 56)',
      preloads: 0,
    });
    expect(requests).toBe(1);
  });

  test('preserves cascade order for authored and lifecycle style elements', async ({
    page,
  }) => {
    await openFixture(page);
    const warmSource = await page.evaluate(async () => {
      const styleBlock = document.createElement('test-style-block-child');
      const warmSource = document.createElement('test-lifecycle-style-child');
      document.body.append(styleBlock, warmSource);
      const link = warmSource.shadowRoot?.querySelector('link');
      if (link && !link.sheet) {
        await new Promise<void>(resolve => {
          link.addEventListener('load', () => resolve(), { once: true });
          link.addEventListener('error', () => resolve(), { once: true });
        });
      }
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      const lifecycleStyle = document.createElement('test-lifecycle-style-child');
      lifecycleStyle.setAttribute('data-add-style', '');
      document.body.append(lifecycleStyle);
      return {
        adopted: warmSource.shadowRoot?.adoptedStyleSheets.length ?? -1,
        disabled: (link as HTMLLinkElement | null)?.disabled ?? false,
      };
    });
    expect(warmSource).toEqual({ adopted: 1, disabled: true });

    await expect.poll(async () => {
      return await page.evaluate(() => {
        return [
          'test-style-block-child',
          'test-lifecycle-style-child:last-of-type',
        ].map(selector => {
          const child = document.querySelector(selector);
          const label = child?.shadowRoot?.querySelector('.child-label');
          return {
            adopted: child?.shadowRoot?.adoptedStyleSheets.length ?? -1,
            color:
              label instanceof HTMLElement
                ? getComputedStyle(label).color
                : null,
            links:
              child?.shadowRoot?.querySelectorAll('link[rel="stylesheet"]')
                .length ?? -1,
          };
        });
      });
    }).toEqual([
      { adopted: 0, color: 'rgb(0, 128, 0)', links: 1 },
      { adopted: 0, color: 'rgb(255, 0, 0)', links: 1 },
    ]);
  });

  test('constructs from native CSSOM without a generic fetch warmup', async ({
    page,
  }) => {
    let genericFetches = 0;
    page.on('request', request => {
      if (
        new URL(request.url()).pathname === '/css-link/child.css' &&
        request.resourceType() === 'fetch'
      ) {
        genericFetches += 1;
      }
    });
    await openFixture(page);

    await page.locator('test-link-host .spawn').click();
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const label = child?.shadowRoot?.querySelector('.child-label');
      return {
        adopted: child?.shadowRoot?.adoptedStyleSheets.length ?? 0,
        color: label instanceof HTMLElement ? getComputedStyle(label).color : null,
      };
    })).toEqual({ adopted: 2, color: 'rgb(128, 0, 128)' });
    expect(genericFetches).toBe(0);
  });

  test('keeps service-worker-backed stylesheets native', async ({ page }) => {
    await page.goto('/css-link/fixture.html');
    await page.evaluate(async () => {
      await navigator.serviceWorker.register('/css-link/sw-css.js');
      await navigator.serviceWorker.ready;
    });
    await page.reload();
    await page.waitForFunction(() => navigator.serviceWorker.controller !== null);
    await page.waitForSelector('test-link-host .spawn');

    await page.locator('test-link-host .spawn').click();
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const label = child?.shadowRoot?.querySelector('.child-label');
      return {
        adopted: child?.shadowRoot?.adoptedStyleSheets.length ?? -1,
        color:
          label instanceof HTMLElement ? getComputedStyle(label).color : null,
        links:
          child?.shadowRoot?.querySelectorAll('link[rel="stylesheet"]').length ??
          -1,
      };
    })).toEqual({
      adopted: 0,
      color: 'rgb(128, 0, 128)',
      links: 2,
    });
  });

  test('never exposes an unstyled frame while construction is pending', async ({ page }) => {
    await page.addInitScript(() => {
      const original = CSSStyleSheet.prototype.replaceSync;
      const visibilityDuringPromotion: string[] = [];
      Object.defineProperty(window, '__webuiPromotionVisibility', {
        configurable: true,
        value: visibilityDuringPromotion,
      });
      Object.defineProperty(CSSStyleSheet.prototype, 'replaceSync', {
        configurable: true,
        value(this: CSSStyleSheet, cssText: string): void {
          const host = document.querySelector('test-link-host');
          const child = (host?.shadowRoot ?? host)?.querySelector('test-link-child');
          if (child instanceof HTMLElement) {
            visibilityDuringPromotion.push(
              child.style.getPropertyValue('visibility'),
            );
          }
          original.call(this, cssText);
        },
      });
    });
    let releaseLinks!: () => void;
    let cssRequested!: () => void;
    const linkGate = new Promise<void>(resolve => {
      releaseLinks = resolve;
    });
    const requestSeen = new Promise<void>(resolve => {
      cssRequested = resolve;
    });
    await page.route('**/child.css', async route => {
      cssRequested();
      await linkGate;
      await route.continue();
    });
    await page.route('**/styles/relative.css', async route => {
      await linkGate;
      await route.continue();
    });
    await openFixture(page);

    await page.locator('test-link-host .spawn').click();
    await requestSeen;
    const hidden = await page.locator('test-link-host').evaluate(async (host) => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return child ? getComputedStyle(child).visibility : null;
    });
    expect(hidden).toBe('hidden');

    await installFrameObserver(page);
    releaseLinks();
    const result = await readFrameObserver(page);
    expect(result.exposed).toBe(false);
    expect(result.timedOut).toBe(false);
    expect(result.adopted).toBe(2);
    expect(result.links).toBe(2);
    const visibilityDuringPromotion = await page.evaluate(() => {
      return (
        window as typeof window & { __webuiPromotionVisibility?: string[] }
      ).__webuiPromotionVisibility;
    });
    expect(visibilityDuringPromotion?.length).toBeGreaterThan(0);
    expect(visibilityDuringPromotion?.every(value => value === '')).toBe(true);
  });

  test('does not expose an effective shadow guard through host markup', async ({
    page,
  }) => {
    let releaseLinks!: () => void;
    let linkRequested!: () => void;
    const linkGate = new Promise<void>(resolve => {
      releaseLinks = resolve;
    });
    const requestSeen = new Promise<void>(resolve => {
      linkRequested = resolve;
    });
    await page.route('**/*.css', async route => {
      if (
        route.request().resourceType() === 'stylesheet' &&
        (route.request().url().endsWith('/child.css') ||
          route.request().url().endsWith('/styles/relative.css'))
      ) {
        linkRequested();
        await linkGate;
      }
      await route.continue();
    });
    await openFixture(page);

    const authoredMarkup = await page.locator('test-link-host').evaluate((host) => {
      const child = document.createElement('test-link-child');
      child.id = 'serialized-link-child';
      child.style.color = 'red';
      child.style.transitionDuration = '10s';
      const markup = child.outerHTML;
      (host.shadowRoot ?? host).querySelector('.slot')?.appendChild(child);
      return markup;
    });
    await requestSeen;

    await expect(page.locator('#serialized-link-child').evaluate(async child => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      return {
        markup: child.outerHTML,
        visibility: getComputedStyle(child).visibility,
      };
    })).resolves.toEqual({
      markup: authoredMarkup,
      visibility: 'hidden',
    });

    releaseLinks();
    await expect.poll(async () =>
      page.locator('#serialized-link-child').evaluate(child => ({
        markup: child.outerHTML,
        ready: (child as HTMLElement & { $ready?: boolean }).$ready ?? false,
      }))
    ).toEqual({
      markup: authoredMarkup,
      ready: true,
    });
  });

  test('keeps the guard isolated from authored cascade layers', async ({ page }) => {
    let releaseRelative!: () => void;
    const relativeGate = new Promise<void>(resolve => {
      releaseRelative = resolve;
    });
    await page.route('**/child.css', async route => {
      await route.fulfill({
        body:
          '@layer webui-prepaint-guard { :host { visibility: visible !important; } }' +
          '.child-label { color: rgb(128, 0, 128); }',
        contentType: 'text/css',
        status: 200,
      });
    });
    await page.route('**/styles/relative.css', async route => {
      if (route.request().resourceType() === 'stylesheet') {
        await relativeGate;
      }
      await route.continue();
    });
    await openFixture(page);

    await page.locator('test-link-host .spawn').click();
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return !!child?.shadowRoot?.querySelector('link')?.sheet;
    })).toBe(true);
    await expect(page.locator('test-link-host').evaluate(async (host) => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return child ? getComputedStyle(child).visibility : null;
    })).resolves.toBe('hidden');

    releaseRelative();
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return child?.shadowRoot?.adoptedStyleSheets.length ?? 0;
    })).toBe(2);
  });

  test('cancels host visibility transitions while styles are pending', async ({ page }) => {
    let releaseLinks!: () => void;
    let linkRequested!: () => void;
    const linkGate = new Promise<void>(resolve => {
      releaseLinks = resolve;
    });
    const requestSeen = new Promise<void>(resolve => {
      linkRequested = resolve;
    });
    await page.route('**/*.css', async route => {
      if (
        route.request().resourceType() === 'stylesheet' &&
        (route.request().url().endsWith('/child.css') ||
          route.request().url().endsWith('/styles/relative.css'))
      ) {
        linkRequested();
        await linkGate;
      }
      await route.continue();
    });
    await openFixture(page);
    await page.locator('test-link-host').evaluate((host) => {
      const child = document.createElement('test-link-child');
      child.style.setProperty('visibility', 'visible', 'important');
      child.style.setProperty(
        'transition-property',
        'visibility',
        'important',
      );
      child.style.setProperty('transition-duration', '10s');
      (host.shadowRoot ?? host).querySelector('.slot')?.appendChild(child);
    });

    await requestSeen;
    await expect(page.locator('test-link-host').evaluate(async (host) => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const style = child ? getComputedStyle(child) : null;
      return {
        computedTransition: style?.transitionProperty ?? null,
        computedVisibility: style?.visibility ?? null,
        inlineTransition:
          (child as HTMLElement | null)?.style.getPropertyValue(
            'transition-property',
          ) ?? null,
        inlineTransitionPriority:
          (child as HTMLElement | null)?.style.getPropertyPriority(
            'transition-property',
          ) ?? null,
        inlineVisibility:
          (child as HTMLElement | null)?.style.getPropertyValue('visibility') ??
          null,
        inlineVisibilityPriority:
          (child as HTMLElement | null)?.style.getPropertyPriority(
            'visibility',
          ) ?? null,
      };
    })).resolves.toEqual({
      computedTransition: 'none',
      computedVisibility: 'hidden',
      inlineTransition: 'visibility',
      inlineTransitionPriority: 'important',
      inlineVisibility: 'visible',
      inlineVisibilityPriority: 'important',
    });

    releaseLinks();
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector(
        'test-link-child',
      ) as HTMLElement | null;
      const computed = child ? getComputedStyle(child) : null;
      return {
        computedTransition: computed?.transitionProperty ?? null,
        computedVisibility: computed?.visibility ?? null,
        duration: child?.style.getPropertyValue('transition-duration') ?? null,
        priority:
          child?.style.getPropertyPriority('transition-property') ?? null,
        transition:
          child?.style.getPropertyValue('transition-property') ?? null,
        visibility: child?.style.getPropertyValue('visibility') ?? null,
        visibilityPriority:
          child?.style.getPropertyPriority('visibility') ?? null,
      };
    })).toEqual({
      computedTransition: 'visibility',
      computedVisibility: 'visible',
      duration: '10s',
      priority: 'important',
      transition: 'visibility',
      visibility: 'visible',
      visibilityPriority: 'important',
    });
  });

  test('gates the original link fallback until it loads', async ({ page }) => {
    await page.addInitScript(() => {
      Object.defineProperty(CSSStyleSheet.prototype, 'replaceSync', {
        configurable: true,
        value: undefined,
      });
    });
    let releaseLink!: () => void;
    let linkRequested!: () => void;
    const linkGate = new Promise<void>(resolve => {
      releaseLink = resolve;
    });
    const requestSeen = new Promise<void>(resolve => {
      linkRequested = resolve;
    });
    await page.route('**/child.css', async route => {
      linkRequested();
      await linkGate;
      await route.continue();
    });
    await openFixture(page);

    await page.locator('test-link-host .spawn').click();
    await requestSeen;
    const hidden = await page.locator('test-link-host').evaluate(async (host) => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return child ? getComputedStyle(child).visibility : null;
    });
    expect(hidden).toBe('hidden');

    await installFrameObserver(page);
    releaseLink();
    const result = await readFrameObserver(page);
    expect(result.exposed).toBe(false);
    expect(result.timedOut).toBe(false);
    expect(result.adopted).toBe(0);
    expect(result.links).toBe(2);
  });

  test('falls back visibly when native MIME enforcement rejects CSS', async ({
    page,
  }) => {
    await page.route('**/child.css', async route => {
      await route.fulfill({
        body: '.child-label { color: rgb(128, 0, 128); }',
        headers: {
          'content-type': 'text/html',
          'x-content-type-options': 'nosniff',
        },
        status: 200,
      });
    });
    const failed = page.waitForEvent('console', message => {
      return message.type() === 'error' &&
        message.text().includes('[WebUI] Stylesheet') &&
        message.text().includes('failed to load');
    });
    await openFixture(page);

    await page.locator('test-link-host .spawn').click();
    await failed;

    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const instance = child as HTMLElement & {
        $ready?: boolean;
        hydratedCount?: number;
        hydratedHadContent?: boolean;
      } | null;
      return {
        adopted: child?.shadowRoot?.adoptedStyleSheets.length ?? 0,
        hydratedCount: instance?.hydratedCount ?? 0,
        hydratedHadContent: instance?.hydratedHadContent ?? false,
        links: child?.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
        ready: instance?.$ready ?? false,
        visibility: child ? getComputedStyle(child).visibility : null,
      };
    })).toEqual({
      adopted: 0,
      hydratedCount: 1,
      hydratedHadContent: true,
      links: 2,
      ready: true,
      visibility: 'visible',
    });
  });

  test('completes CSP-deferred hydration after a native CSS failure', async ({
    page,
  }) => {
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
    await page.route('**/child.css', async route => {
      await route.fulfill({
        body: 'Not found',
        contentType: 'text/plain',
        status: 404,
      });
    });
    const failed = page.waitForEvent('console', message => {
      return message.type() === 'error' &&
        message.text().includes('[WebUI] Stylesheet') &&
        message.text().includes('failed to load');
    });
    await openFixture(page);

    await page.locator('test-link-host .spawn').click();
    await failed;

    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const label = child?.shadowRoot?.querySelector('.child-label');
      const instance = child as HTMLElement & {
        $ready?: boolean;
        hydratedCount?: number;
        hydratedHadContent?: boolean;
      } | null;
      return {
        hasContent: label !== null,
        hydratedCount: instance?.hydratedCount ?? 0,
        hydratedHadContent: instance?.hydratedHadContent ?? false,
        links: child?.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
        ready: instance?.$ready ?? false,
        visibility: child ? getComputedStyle(child).visibility : null,
      };
    })).toEqual({
      hasContent: true,
      hydratedCount: 1,
      hydratedHadContent: true,
      links: 2,
      ready: true,
      visibility: 'visible',
    });
  });

  test('keeps content detached when CSP blocks the shadow guard', async ({ page }) => {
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
    let releaseLink!: () => void;
    let linkRequested!: () => void;
    const linkGate = new Promise<void>(resolve => {
      releaseLink = resolve;
    });
    const requestSeen = new Promise<void>(resolve => {
      linkRequested = resolve;
    });
    await page.route('**/child.css', async route => {
      linkRequested();
      await linkGate;
      await route.continue();
    });
    await openFixture(page);

    await page.locator('test-link-host').evaluate((host) => {
      const child = document.createElement('test-link-child');
      child.style.setProperty(
        'transition-property',
        'opacity',
        'important',
      );
      child.style.setProperty('visibility', 'visible', 'important');
      (host.shadowRoot ?? host).querySelector('.slot')?.appendChild(child);
    });
    await requestSeen;
    await page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child') as
        | (HTMLElement & { message?: string })
        | null;
      if (child) child.message = 'updated';
    });
    await expect(page.locator('test-link-host').evaluate((host) => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      return {
        hasContent: child?.shadowRoot?.querySelector('.child-label') !== null,
        hydratedCount:
          (child as HTMLElement & { hydratedCount?: number } | null)
            ?.hydratedCount ?? 0,
        links: child?.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
        ready:
          (child as HTMLElement & { $ready?: boolean } | null)?.$ready ?? false,
        transition:
          (child as HTMLElement | null)?.style.getPropertyValue(
            'transition-property',
          ) ?? null,
        transitionPriority:
          (child as HTMLElement | null)?.style.getPropertyPriority(
            'transition-property',
          ) ?? null,
        visibility:
          (child as HTMLElement | null)?.style.getPropertyValue('visibility') ??
          null,
        visibilityPriority:
          (child as HTMLElement | null)?.style.getPropertyPriority(
            'visibility',
          ) ?? null,
      };
    })).resolves.toEqual({
      hasContent: false,
      hydratedCount: 0,
      links: 2,
      ready: false,
      transition: 'none',
      transitionPriority: 'important',
      visibility: 'hidden',
      visibilityPriority: 'important',
    });

    releaseLink();
    await expect.poll(async () => {
      return page.locator('test-link-host').evaluate((host) => {
        const child = (host.shadowRoot ?? host).querySelector('test-link-child');
        const label = child?.shadowRoot?.querySelector('.child-label');
        const instance = child as HTMLElement & {
          $ready?: boolean;
          hydratedCount?: number;
          hydratedHadContent?: boolean;
        } | null;
        return {
          color: label instanceof HTMLElement ? getComputedStyle(label).color : null,
          hydratedCount: instance?.hydratedCount ?? 0,
          hydratedHadContent: instance?.hydratedHadContent ?? false,
          ready: instance?.$ready ?? false,
          text: label?.textContent ?? null,
          transition:
            (child as HTMLElement | null)?.style.getPropertyValue(
              'transition-property',
            ) ?? null,
          transitionPriority:
            (child as HTMLElement | null)?.style.getPropertyPriority(
              'transition-property',
            ) ?? null,
          visibility:
            (child as HTMLElement | null)?.style.getPropertyValue('visibility') ??
            null,
          visibilityPriority:
            (child as HTMLElement | null)?.style.getPropertyPriority(
              'visibility',
            ) ?? null,
        };
      });
    }).toEqual({
      color: 'rgb(128, 0, 128)',
      hydratedCount: 1,
      hydratedHadContent: true,
      ready: true,
      text: 'Child updated',
      transition: 'opacity',
      transitionPriority: 'important',
      visibility: 'visible',
      visibilityPriority: 'important',
    });
  });

  test('waits again when deferred reconciliation changes a bound href', async ({
    page,
  }) => {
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
    let releaseInitial!: () => void;
    let releaseReplacement!: () => void;
    let initialRequested!: () => void;
    let replacementRequested!: () => void;
    const initialGate = new Promise<void>(resolve => {
      releaseInitial = resolve;
    });
    const replacementGate = new Promise<void>(resolve => {
      releaseReplacement = resolve;
    });
    const initialSeen = new Promise<void>(resolve => {
      initialRequested = resolve;
    });
    const replacementSeen = new Promise<void>(resolve => {
      replacementRequested = resolve;
    });
    await page.route('**/child.css', async route => {
      if (route.request().resourceType() === 'stylesheet') {
        initialRequested();
        await initialGate;
      }
      await route.continue();
    });
    await page.route('**/alternate.css', async route => {
      if (route.request().resourceType() === 'stylesheet') {
        replacementRequested();
        await replacementGate;
      }
      await route.continue();
    });
    await openFixture(page);

    await page.evaluate(() => {
      document.body.appendChild(
        document.createElement('test-link-dynamic-child'),
      );
    });
    await initialSeen;
    await page.locator('test-link-dynamic-child').evaluate(child => {
      const instance = child as HTMLElement & {
        href?: string;
        media?: string;
      };
      instance.href = 'alternate.css';
      instance.media = 'all';
    });
    releaseInitial();
    await replacementSeen;
    await expect(page.locator('test-link-dynamic-child').evaluate(async child => {
      await new Promise<void>(resolve =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      );
      return {
        content: child.shadowRoot?.querySelector('.child-label') !== null,
        ready:
          (child as HTMLElement & { $ready?: boolean }).$ready ?? false,
      };
    })).resolves.toEqual({ content: false, ready: false });

    releaseReplacement();
    await expect.poll(async () => page.locator('test-link-dynamic-child').evaluate(child => {
      const label = child.shadowRoot?.querySelector('.child-label');
      return {
        color:
          label instanceof HTMLElement ? getComputedStyle(label).color : null,
        ready:
          (child as HTMLElement & { $ready?: boolean }).$ready ?? false,
      };
    })).toEqual({ color: 'rgb(0, 0, 255)', ready: true });
  });

  test('commits without hanging when deferred reconciliation changes only a bound media attribute', async ({
    page,
  }) => {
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
    let releaseInitial!: () => void;
    let initialRequested!: () => void;
    const initialGate = new Promise<void>(resolve => {
      releaseInitial = resolve;
    });
    const initialSeen = new Promise<void>(resolve => {
      initialRequested = resolve;
    });
    await page.route('**/child.css', async route => {
      if (route.request().resourceType() === 'stylesheet') {
        initialRequested();
        await initialGate;
      }
      await route.continue();
    });
    await openFixture(page);

    await page.evaluate(() => {
      document.body.appendChild(
        document.createElement('test-link-dynamic-child'),
      );
    });
    await initialSeen;
    await page.locator('test-link-dynamic-child').evaluate(child => {
      (child as HTMLElement & { media?: string }).media = 'all';
    });
    releaseInitial();

    await expect.poll(async () => page.locator('test-link-dynamic-child').evaluate(child => {
      const label = child.shadowRoot?.querySelector('.child-label');
      const link = child.shadowRoot?.querySelector('link[rel="stylesheet"]');
      return {
        hasContent: label !== null,
        media: link?.getAttribute('media') ?? null,
        ready: (child as HTMLElement & { $ready?: boolean }).$ready ?? false,
      };
    })).toEqual({ hasContent: true, media: 'all', ready: true });
  });

  test('cancels a deferred mount before reconnecting the same element', async ({ page }) => {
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
    let releaseLink!: () => void;
    let linkRequested!: () => void;
    const linkGate = new Promise<void>(resolve => {
      releaseLink = resolve;
    });
    const requestSeen = new Promise<void>(resolve => {
      linkRequested = resolve;
    });
    await page.route('**/child.css', async route => {
      linkRequested();
      await linkGate;
      await route.continue();
    });
    await openFixture(page);

    await page.evaluate(() => {
      const child = document.createElement('test-link-child');
      child.id = 'reconnected-link-child';
      document.body.appendChild(child);
    });
    await requestSeen;
    await page.evaluate(async () => {
      const child = document.querySelector('#reconnected-link-child') as
        | (HTMLElement & { message?: string })
        | null;
      if (child) child.message = 'reconnected';
      child?.remove();
      await Promise.resolve();
      if (child) document.body.appendChild(child);
    });
    await expect.poll(async () => page.evaluate(() => {
      const child = document.querySelector('#reconnected-link-child');
      return {
        content: child?.shadowRoot?.querySelectorAll('.child-label').length ?? 0,
        links: child?.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
      };
    })).toEqual({ content: 0, links: 2 });

    releaseLink();
    await expect.poll(async () => page.evaluate(() => {
      const child = document.querySelector('#reconnected-link-child') as
        | (HTMLElement & {
          $r?: { n: Node[] };
          hydratedCount?: number;
        })
        | null;
      const label = child?.shadowRoot?.querySelector('.child-label');
      return {
        content: child?.shadowRoot?.querySelectorAll('.child-label').length ?? 0,
        hydratedCount: child?.hydratedCount ?? 0,
        style: child?.getAttribute('style') ?? null,
        text: label?.textContent ?? null,
        tracked: !!label && child?.$r?.n.includes(label),
      };
    })).toEqual({
      content: 1,
      hydratedCount: 1,
      style: null,
      text: 'Child reconnected',
      tracked: true,
    });
  });

  test('stylesheet-gated client mounts render full staged root repeats without retaining cleared rows in $root.nodes', async ({ page }) => {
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
    let releaseLink!: () => void;
    let linkRequested!: () => void;
    const linkGate = new Promise<void>(resolve => { releaseLink = resolve; });
    const requestSeen = new Promise<void>(resolve => { linkRequested = resolve; });
    await page.route('**/child.css', async route => {
      linkRequested();
      await linkGate;
      await route.continue();
    });
    await openFixture(page);

    await page.evaluate(() => {
      const child = document.createElement('test-link-repeat-child') as HTMLElement & {
        items: Array<{ id: string; label: string }>;
      };
      child.id = 'deferred-link-repeat';
      document.body.appendChild(child);
    });
    await requestSeen;

    // Update items while stylesheet is still pending to exercise deferClientTemplate.beforeAppend too.
    await page.evaluate(() => {
      const child = document.querySelector('#deferred-link-repeat') as HTMLElement & {
        items: Array<{ id: string; label: string }>;
      };
      child.items = [
        { id: 'a', label: 'Alpha' },
        { id: 'b', label: 'Beta' },
        { id: 'c', label: 'Gamma' },
      ];
    });
    releaseLink();

    await expect.poll(async () => page.evaluate(() => {
      const child = document.querySelector('#deferred-link-repeat') as (HTMLElement & { $ready?: boolean }) | null;
      return {
        ready: child?.$ready ?? false,
        items: Array.from(child?.shadowRoot?.querySelectorAll('.repeat-item') ?? []).map(el => el.textContent),
        footer: child?.shadowRoot?.querySelector('.repeat-footer')?.textContent ?? null,
      };
    })).toEqual({
      ready: true,
      items: ['Alpha', 'Beta', 'Gamma'],
      footer: 'Footer',
    });

    const cleared = await page.evaluate(async () => {
      const child = document.querySelector('#deferred-link-repeat') as HTMLElement & {
        items: Array<{ id: string; label: string }>;
        $r?: { n: Node[] };
      };
      const rowsBefore = Array.from(child.shadowRoot!.querySelectorAll('.repeat-item'));
      const footer = child.shadowRoot!.querySelector('.repeat-footer');
      child.items = [];
      await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
      return {
        rendered: child.shadowRoot!.querySelectorAll('.repeat-item').length,
        anyConnected: rowsBefore.some(el => el.isConnected),
        anyRetained: rowsBefore.some(el => child.$r?.n.includes(el)),
        footerTracked: !!footer && !!child.$r?.n.includes(footer),
      };
    });

    expect(cleared).toEqual({
      rendered: 0,
      anyConnected: false,
      anyRetained: false,
      footerTracked: true,
    });
  });

  test('keeps dynamically bound stylesheet links native', async ({ page }) => {
    await openFixture(page);

    await page.evaluate(() => {
      const child = document.createElement('test-link-dynamic-child');
      document.body.appendChild(child);
    });
    await expect.poll(async () => page.locator('test-link-dynamic-child').evaluate(child => {
      const link = child.shadowRoot?.querySelector('link');
      return {
        adopted: child.shadowRoot?.adoptedStyleSheets.length ?? 0,
        links: child.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
        media: link?.media ?? null,
        visibility: getComputedStyle(child).visibility,
      };
    })).toEqual({
      adopted: 0,
      links: 3,
      media: 'not all',
      visibility: 'visible',
    });
  });

  test('keeps stylesheets with imports on the native link path', async ({ page }) => {
    await openFixture(page);

    await page.evaluate(() => {
      const child = document.createElement('test-link-import-child');
      document.body.appendChild(child);
    });
    await expect.poll(async () => page.locator('test-link-import-child').evaluate(child => {
      const label = child.shadowRoot?.querySelector('.import-label');
      return {
        adopted: child.shadowRoot?.adoptedStyleSheets.length ?? 0,
        color: label ? getComputedStyle(label).color : null,
        links: child.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
      };
    })).toEqual({
      adopted: 0,
      color: 'rgb(0, 128, 0)',
      links: 1,
    });
  });

  test('keeps stylesheet links with compiled events native on warm mounts', async ({ page }) => {
    await openFixture(page);

    const result = await page.evaluate(async () => {
      const create = async (id: string) => {
        const child = document.createElement('test-link-event-child') as
          HTMLElement & { styleLoads?: number };
        child.id = id;
        document.body.appendChild(child);
        while ((child.styleLoads ?? 0) === 0) {
          await new Promise<void>(resolve => setTimeout(resolve));
        }
        return child;
      };
      const first = await create('first-event-child');
      const second = await create('second-event-child');
      return [first, second].map(child => ({
        adopted: child.shadowRoot?.adoptedStyleSheets.length ?? 0,
        links: child.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
        styleLoads: child.styleLoads ?? 0,
      }));
    });

    expect(result).toEqual([
      { adopted: 0, links: 1, styleLoads: 1 },
      { adopted: 0, links: 1, styleLoads: 1 },
    ]);
  });

  test('warm mounts with hydratedCallback synchronously adopt promoted sheets without <link> deferral', async ({ page }) => {
    await openFixture(page);

    // Warm instance #1 so promoted constructable sheets are cached on state.sh.
    await page.locator('test-link-host .spawn').click();
    await expect.poll(async () => page.locator('test-link-host').evaluate((host) => {
      const first = (host.shadowRoot ?? host).querySelector('test-link-child');
      return first?.shadowRoot?.adoptedStyleSheets.length ?? 0;
    })).toBe(2);

    // Mount 20 additional instances overriding hydratedCallback(): every single one must
    // adopt state.sh, disable its native <link>s, and complete hydration synchronously inside append().
    const batch = await page.evaluate(() => {
      const box = document.createElement('div');
      document.body.appendChild(box);
      const out = [];
      for (let i = 0; i < 20; i++) {
        const el = document.createElement('test-link-child') as HTMLElement & {
          $ready?: boolean;
          hydratedCount?: number;
          hydratedHadContent?: boolean;
        };
        box.appendChild(el);
        const links = Array.from(el.shadowRoot!.querySelectorAll('link[rel="stylesheet"]'));
        const label = el.shadowRoot!.querySelector('.child-label') as HTMLElement | null;
        out.push({
          adopted: el.shadowRoot!.adoptedStyleSheets.length,
          allDisabled: links.length === 2 && links.every((l) => (l as HTMLLinkElement).disabled),
          ready: el.$ready === true,
          hydratedCount: el.hydratedCount ?? 0,
          hydratedHadContent: el.hydratedHadContent === true,
          color: label ? getComputedStyle(label).color : null,
        });
      }
      box.remove();
      return out;
    });

    expect(batch).toHaveLength(20);
    for (const item of batch) {
      expect(item).toEqual({
        adopted: 2,
        allDisabled: true,
        ready: true,
        hydratedCount: 1,
        hydratedHadContent: true,
        color: 'rgb(128, 0, 128)',
      });
    }
  });
});

interface FrameObserverResult {
  adopted: number;
  exposed: boolean;
  links: number;
  timedOut: boolean;
}

interface FrameObserverWindow {
  __webuiCssLinkResult?: FrameObserverResult;
}

async function installFrameObserver(page: Page): Promise<void> {
  await page.locator('test-link-host').evaluate((host) => {
    const target = window as typeof window & FrameObserverWindow;
    let frames = 0;
    const sample = (): void => {
      const child = (host.shadowRoot ?? host).querySelector('test-link-child');
      const label = child?.shadowRoot?.querySelector('.child-label');
      if (child && label instanceof HTMLElement) {
        const visible = getComputedStyle(child).visibility !== 'hidden';
        const styled = getComputedStyle(label).color === 'rgb(128, 0, 128)';
        const previous = target.__webuiCssLinkResult;
        const exposed = previous?.exposed === true || (visible && !styled);
        if (visible && styled) {
          target.__webuiCssLinkResult = {
            adopted: child.shadowRoot?.adoptedStyleSheets.length ?? 0,
            exposed,
            links: child.shadowRoot?.querySelectorAll('link[rel~="stylesheet"]').length ?? 0,
            timedOut: false,
          };
          return;
        }
        target.__webuiCssLinkResult = {
          adopted: 0,
          exposed,
          links: 0,
          timedOut: false,
        };
      }
      frames += 1;
      if (frames >= 240) {
        target.__webuiCssLinkResult = {
          adopted: 0,
          exposed: target.__webuiCssLinkResult?.exposed === true,
          links: 0,
          timedOut: true,
        };
        return;
      }
      requestAnimationFrame(sample);
    };
    requestAnimationFrame(sample);
  });
}

async function readFrameObserver(page: Page): Promise<FrameObserverResult> {
  await page.waitForFunction(() => {
    const result = (window as typeof window & FrameObserverWindow).__webuiCssLinkResult;
    return result?.timedOut === true ||
      (result !== undefined && result.adopted + result.links > 0);
  });
  return page.evaluate(() => {
    return (window as typeof window & FrameObserverWindow).__webuiCssLinkResult!;
  });
}
