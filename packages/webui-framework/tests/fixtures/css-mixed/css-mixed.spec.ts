// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

test.describe('css mixed strategy fixture', () => {
  test('preserves equal-specificity cascade before hydration, after hydration, and after lazy mount', async ({ browser, page }) => {
    // 1. Pre-hydration SSR (JavaScript disabled): mix-link-second follows mix-mod-first in <head>.
    const ssrContext = await browser.newContext({ javaScriptEnabled: false });
    const ssrPage = await ssrContext.newPage();
    try {
      await ssrPage.goto('/css-mixed/fixture.html');
      const ssrColors = await ssrPage.evaluate(() => {
        const light = document.querySelector('[data-testid="light-probe"]')!;
        const trail = document.querySelector('[data-testid="trail-probe"]')!;
        return {
          lightColor: getComputedStyle(light).color,
          lightBg: getComputedStyle(light).backgroundColor,
          trailColor: getComputedStyle(trail).color,
        };
      });
      expect(ssrColors.lightColor).toBe('rgb(20, 120, 40)');
      expect(ssrColors.lightBg).toBe('rgb(245, 240, 230)');
      expect(ssrColors.trailColor).toBe('rgb(15, 90, 210)');
    } finally {
      await ssrContext.close();
    }

    // 2. Post-hydration: mixed Light-DOM Documents keep all SSR module and link markers
    //    monotonically in <head> DOM order without adopting sheets into document.adoptedStyleSheets.
    await page.goto('/css-mixed/fixture.html');
    await page.waitForSelector('mix-controller .mount-late');

    await expect(async () => {
      const hydrated = await page.evaluate(() => {
        const light = document.querySelector('[data-testid="light-probe"]')!;
        const trail = document.querySelector('[data-testid="trail-probe"]')!;
        const headIds = Array.from(document.head.querySelectorAll('[data-webui-resource]'))
          .map((el) => el.getAttribute('data-webui-resource'));
        return {
          lightColor: getComputedStyle(light).color,
          lightBg: getComputedStyle(light).backgroundColor,
          trailColor: getComputedStyle(trail).color,
          trailBg: getComputedStyle(trail).backgroundColor,
          adoptedCount: document.adoptedStyleSheets.length,
          headIds,
        };
      });
      expect(hydrated.lightColor).toBe('rgb(20, 120, 40)');
      expect(hydrated.lightBg).toBe('rgb(245, 240, 230)');
      expect(hydrated.trailColor).toBe('rgb(15, 90, 210)');
      expect(hydrated.trailBg).toBe('rgb(235, 245, 255)');
      expect(hydrated.adoptedCount).toBe(0);
      expect(hydrated.headIds).toEqual(['mix-mod-first', 'mix-link-second', 'mix-mod-trail']);
    }).toPass({ timeout: 5_000 });

    // 3. Lazy mount: mounting lazy mix-late-style (.style.css) appends after mix-mod-trail
    //    in <head> so equal-specificity .trail-probe flips to purple while keeping adoptedCount at 0.
    await page.locator('mix-controller .mount-late').click();
    await page.waitForSelector('[data-testid="late-marker"]');

    await expect(async () => {
      const demoted = await page.evaluate(() => {
        const light = document.querySelector('[data-testid="light-probe"]')!;
        const trail = document.querySelector('[data-testid="trail-probe"]')!;
        const headIds = Array.from(document.head.querySelectorAll('[data-webui-resource]'))
          .map((el) => el.getAttribute('data-webui-resource'));
        return {
          lightColor: getComputedStyle(light).color,
          trailColor: getComputedStyle(trail).color,
          trailBg: getComputedStyle(trail).backgroundColor,
          adoptedCount: document.adoptedStyleSheets.length,
          headIds,
        };
      });
      expect(demoted.lightColor).toBe('rgb(20, 120, 40)');
      expect(demoted.trailColor).toBe('rgb(140, 40, 180)');
      expect(demoted.trailBg).toBe('rgb(235, 245, 255)');
      expect(demoted.adoptedCount).toBe(0);
      expect(demoted.headIds).toEqual([
        'mix-mod-first',
        'mix-link-second',
        'mix-mod-trail',
        'mix-late-style',
      ]);
    }).toPass({ timeout: 5_000 });
  });

  test('delayed shadow link does not promote above a later shadow style mounted while it was loading', async ({ page }) => {
    let releaseEarlyLink!: () => void;
    let earlyLinkRequested!: () => void;
    const earlyLinkSeen = new Promise<void>((resolve) => { earlyLinkRequested = resolve; });
    const earlyLinkGate = new Promise<void>((resolve) => { releaseEarlyLink = resolve; });

    await page.route(/\/css-mixed\/mix-early-link[^/]*\.css(?:\?.*)?$/, async (route) => {
      earlyLinkRequested();
      await earlyLinkGate;
      await route.continue();
    });

    await page.goto('/css-mixed/fixture.html');
    await page.waitForSelector('mix-shadow-host');

    // Mount mix-early-link first; wait until its pending <link> is attached inside the shadow root
    // while its .link.css request is still held in flight by page.route.
    await page.locator('mix-shadow-host >> .mount-early').click();
    await earlyLinkSeen;
    await page.locator('mix-shadow-host >> link[data-webui-resource="mix-early-link"]').waitFor({ state: 'attached' });

    // While mix-early-link.css is still loading, mount mix-later-style (.style.css) in the same shadow root.
    await page.locator('mix-shadow-host >> .mount-later').click();
    await expect(async () => {
      const color = await page.locator('mix-shadow-host').evaluate((host) => {
        const probe = host.shadowRoot?.querySelector('.shadow-probe');
        return probe ? getComputedStyle(probe).color : null;
      });
      expect(color).toBe('rgb(10, 140, 140)');
    }).toPass({ timeout: 5_000 });

    // Now release the delayed mix-early-link.css response.
    releaseEarlyLink();

    // mix-early-link.css must load and apply its background-color, while mix-later-style's equal-specificity
    // color still wins (proving mix-early-link did not promote into adoptedStyleSheets above mix-later-style).
    await expect(async () => {
      const result = await page.locator('mix-shadow-host').evaluate((host) => {
        const root = host.shadowRoot!;
        const probe = root.querySelector('.shadow-probe')!;
        const resourceIds = Array.from(root.querySelectorAll('[data-webui-resource]'))
          .map((el) => el.getAttribute('data-webui-resource'));
        return {
          color: getComputedStyle(probe).color,
          bg: getComputedStyle(probe).backgroundColor,
          adoptedCount: root.adoptedStyleSheets.length,
          resourceIds,
        };
      });
      expect(result.bg).toBe('rgb(255, 245, 220)');
      expect(result.color).toBe('rgb(10, 140, 140)');
      expect(result.adoptedCount).toBe(0);
      expect(result.resourceIds).toEqual(['mix-early-link', 'mix-later-style']);
    }).toPass({ timeout: 5_000 });
  });
});
