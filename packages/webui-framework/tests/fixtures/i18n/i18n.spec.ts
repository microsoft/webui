// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page } from '@playwright/test';

const isI18nPack = (url: string): boolean => url.includes('/i18n/_webui/i18n/');

async function activateInitialNote(page: Page): Promise<void> {
  // The initially open lazy note can finish adopting after its host hydrates.
  await page.locator('.edit-note').click();
  await expect(page.locator('.empty-note')).toHaveText('Updated');
}

test.describe('i18n immutable localization fixture', () => {
  test('adopts fixed text surrounding a raw range without loading those labels into JS', async ({ page }) => {
    const packs: Promise<string>[] = [];
    page.on('response', response => {
      if (isI18nPack(response.url())) packs.push(response.text());
    });
    await page.goto('/i18n/fixture.html');
    await page.waitForSelector('i18n-demo[data-hydrated]');
    const owner = page.locator('i18n-adopt');
    await expect(owner.locator('p')).toHaveText('Known prefix: First (fixed suffix)');
    await owner.getByRole('button').click();
    await expect(owner.locator('em')).toHaveText('Second');
    await expect(owner.locator('p')).toHaveText('Known prefix: Second (fixed suffix)');
    await expect(owner.locator('output')).toHaveText('1');
    await owner.getByRole('button').click();
    await expect(owner.locator('p')).toHaveAttribute('data-edits', '2');
    await expect(owner.locator('p')).toHaveText('Known prefix: (fixed suffix)');
    await expect(owner.locator('output')).toHaveText('2');
    expect(packs.length).toBeGreaterThan(0);
    for (const pack of await Promise.all(packs)) {
      expect(pack).not.toContain('Known prefix');
      expect(pack).not.toContain('fixed suffix');
    }
  });

  test('adopts the painted sentences in place, without rewriting them on an unrelated edit', async ({ page }) => {
    const ready = Promise.withResolvers<void>();
    await page.route('**/i18n/_webui/i18n/*.json', async route => {
      await ready.promise;
      await route.continue();
    });
    await page.goto('/i18n/fixture.html', { waitUntil: 'commit' });
    const heading = page.locator('i18n-demo .heading');
    await expect(heading).toHaveText('Immutable Localization');
    const probe = await heading.evaluateHandle(element => {
      const root = element.getRootNode() as ShadowRoot;
      const targets = [element, ...root.querySelectorAll('.quoted,.plural-msg,.reorder-msg,.search-input')];
      let edits = 0;
      const observer = new MutationObserver(changes => { edits += changes.length; });
      for (const target of targets) {
        observer.observe(target, { characterData: true, attributes: true, subtree: true, childList: true });
      }
      return () => {
        observer.disconnect();
        return { connected: targets.filter(target => target.isConnected).length, edits };
      };
    });
    ready.resolve();
    await page.waitForSelector('i18n-demo[data-hydrated]');
    await page.locator('.remove-selected').click();
    await expect(page.locator('.path-msg')).toHaveText('Remove backup.tar');
    expect(await probe.evaluate(read => read())).toEqual({ connected: 5, edits: 0 });
    await probe.dispose();
  });

  test('hydrates SSR localized expressions and updates reactively across plural, reorder, special chars, attrs, <if>, and <for>', async ({ page }) => {
    const errors: string[] = [];
    const packRequests: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('request', (request) => {
      if (isI18nPack(request.url())) packRequests.push(request.url());
    });

    const response = await page.goto('/i18n/fixture.html');
    expect(response?.ok()).toBe(true);
    const rawHtml = await response!.text();
    expect(rawHtml).not.toContain('$webui');

    await page.waitForSelector('i18n-demo[data-hydrated]');

    // Initial SSR + hydrated localized text.
    await expect(page.locator('i18n-demo .heading')).toHaveText('Immutable Localization');
    await expect(page.locator('i18n-demo .quoted')).toHaveText('Notice: Saved "draft" (v2)');
    await expect(page.locator('i18n-demo .literal-plural')).toHaveText('1 file selected');
    await expect(page.locator('i18n-demo .path-msg')).toHaveText('Remove archive.zip');
    await expect(page.locator('i18n-demo .plural-msg')).toHaveText('No files selected');
    await expect(page.locator('i18n-demo .reorder-msg')).toHaveText(
      'Query "alpha" matched 0 for alpha (0 total)',
    );
    await expect(page.locator('i18n-demo .special-msg')).toHaveText(
      '<safe & "quoted">: <b>A & B</b>',
    );
    expect(await page.locator('i18n-demo .special-msg b').count()).toBe(0);

    // Initial inert attributes (static, reactive, mixed).
    await expect(page.locator('i18n-demo .shell')).toHaveAttribute('title', 'Workspace summary');
    await expect(page.locator('i18n-demo .shell')).toHaveAttribute(
      'aria-description',
      'Status: No files selected',
    );
    await expect(page.locator('i18n-demo .search-input')).toHaveAttribute(
      'placeholder',
      'Search downloads...',
    );
    await expect(page.locator('i18n-demo .remove-selected')).toHaveAttribute(
      'aria-label',
      'Remove archive.zip',
    );

    // Plural transitions: =0 -> one -> other -> =0, plus mixed attribute & reordered/repeated args.
    await page.locator('i18n-demo .inc').click();
    await expect(page.locator('i18n-demo .plural-msg')).toHaveText('1 file selected');
    await expect(page.locator('i18n-demo .shell')).toHaveAttribute(
      'aria-description',
      'Status: 1 file selected',
    );
    await expect(page.locator('i18n-demo .reorder-msg')).toHaveText(
      'Query "alpha" matched 1 for alpha (1 total)',
    );

    await page.locator('i18n-demo .inc').click();
    await expect(page.locator('i18n-demo .plural-msg')).toHaveText('2 files selected');
    await expect(page.locator('i18n-demo .reorder-msg')).toHaveText(
      'Query "alpha" matched 2 for alpha (2 total)',
    );

    await page.locator('i18n-demo .reset').click();
    await expect(page.locator('i18n-demo .plural-msg')).toHaveText('No files selected');

    // Special characters updated reactively must stay plain text.
    await page.locator('i18n-demo .set-special').click();
    await expect(page.locator('i18n-demo .reorder-msg')).toHaveText(
      'Query "c++ & <rust>" matched 0 for c++ & <rust> (0 total)',
    );
    await expect(page.locator('i18n-demo .special-msg')).toHaveText(
      '<safe & "quoted">: <script>x</script> "y" \'z\' &',
    );
    expect(await page.locator('i18n-demo .special-msg script').count()).toBe(0);

    // Reactive attribute update.
    await page.locator('i18n-demo .remove-selected').click();
    await expect(page.locator('i18n-demo .path-msg')).toHaveText('Remove backup.tar');
    await expect(page.locator('i18n-demo .remove-selected')).toHaveAttribute(
      'aria-label',
      'Remove backup.tar',
    );

    // Conditional <if> mounts/unmounts localized static + reactive nodes.
    await expect(page.locator('i18n-demo .details-panel')).toHaveCount(0);
    await page.locator('i18n-demo .toggle-details').click();
    await expect(page.locator('i18n-demo .details-heading')).toHaveText('Details panel');
    await expect(page.locator('i18n-demo .details-status')).toHaveText('Active target: backup.tar');
    await page.locator('i18n-demo .toggle-details').click();
    await expect(page.locator('i18n-demo .details-panel')).toHaveCount(0);

    // Reactive <for> repeat rows with static labels, reactive paths, plurals, and attributes.
    await expect(page.locator('i18n-demo .row-prefix')).toHaveText(['Item:', 'Item:']);
    await expect(page.locator('i18n-demo .row-remove')).toHaveText([
      'Remove notes.txt',
      'Remove slides.pdf',
    ]);
    await expect(page.locator('i18n-demo .row-count')).toHaveText([
      '1 file selected',
      '3 files selected',
    ]);
    await expect(page.locator('i18n-demo .row-action').nth(0)).toHaveAttribute(
      'aria-label',
      'Remove notes.txt',
    );

    await page.locator('i18n-demo .add-item').click();
    await expect(page.locator('i18n-demo .row-remove')).toHaveText([
      'Remove notes.txt',
      'Remove slides.pdf',
      'Remove video & "clip".mp4',
    ]);
    await expect(page.locator('i18n-demo .row-count')).toHaveText([
      '1 file selected',
      '3 files selected',
      'No files selected',
    ]);

    await page.locator('i18n-demo .mutate-first').click();
    await expect(page.locator('i18n-demo .row-remove').nth(0)).toHaveText('Remove updated.txt');
    await expect(page.locator('i18n-demo .row-count').nth(0)).toHaveText('2 files selected');
    await expect(page.locator('i18n-demo .row-action').nth(0)).toHaveAttribute(
      'aria-label',
      'Remove updated.txt',
    );

    await page.locator('i18n-demo .clear-items').click();
    await expect(page.locator('i18n-demo .item-row')).toHaveCount(0);

    expect(packRequests.length).toBeGreaterThanOrEqual(1);
    expect(errors).toEqual([]);
  });

  test('preserves empty labels across structural changes and mixed runs across updates', async ({ page }) => {
    await page.goto('/i18n/fixture.html');
    await page.waitForSelector('i18n-demo[data-hydrated]');
    const around = page.locator('.around');
    await expect(around).toHaveText('Workspace summary');
    await page.locator('.toggle-details').click();
    await expect(around).toHaveText('ItemWorkspace summary');
    await expect(page.locator('.split')).toHaveText('ItemWorkspace summary');
    await expect(page.locator('.details-panel')).toHaveAttribute('aria-label', 'Find & archive.zip');
    await page.locator('.inc').click();
    await expect(page.locator('.split')).toHaveText('Item!Workspace summary');
    await expect(page.locator('.fixed b')).toHaveText('1');
    await page.locator('.remove-selected').click();
    await expect(page.locator('.details-panel')).toHaveAttribute('aria-label', 'Find & backup.tar');
    await expect(page.locator('.inert p')).toHaveText('Keep');
    await expect(page.locator('.inert p')).not.toHaveAttribute('title');
    await page.locator('.toggle-details').click();
    await expect(around).toHaveText('Workspace summary');
    await expect(page.locator('.mixed')).toHaveText('Item: backup.tar');
  });

  test('fills an initially empty SSR lazy text range on an operand-only edit', async ({ page }) => {
    await page.goto('/i18n/fixture.html');
    await page.waitForSelector('i18n-demo[data-hydrated]');
    await expect(page.locator('.empty-note')).toBeEmpty();
    await activateInitialNote(page);
  });

  test('correcting a failed plural input replays the rest of the original batch', async ({ page }) => {
    await page.goto('/i18n/fixture.html');
    const host = page.locator('i18n-demo[data-hydrated]');
    const message = await host.evaluate(element => {
      const view = element as HTMLElement & { count: number; selectedName: string; $flush(): void };
      view.count = -1;
      view.selectedName = 'not-lost.txt';
      try { view.$flush(); } catch (error) { return String(error); }
      return '';
    });
    expect(message).toContain('plural count');
    await host.evaluate(element => { (element as HTMLElement & { count: number }).count = 2; });
    await expect(page.locator('.plural-msg')).toHaveText('2 files selected');
    await expect(page.locator('.path-msg')).toHaveText('Remove not-lost.txt');
  });

  test('mounts ten thousand localized rows without requesting additional packs', async ({ page }) => {
    const requests: string[] = [];
    page.on('request', request => {
      if (isI18nPack(request.url())) requests.push(request.url());
    });
    await page.goto('/i18n/fixture.html');
    await page.waitForSelector('i18n-demo[data-hydrated]');
    await activateInitialNote(page);
    const initial = requests.length;
    expect(initial).toBeGreaterThan(0);
    const rows = page.locator('.bulk-list > [role="listitem"]');
    await page.locator('.bulk').click();
    await expect(rows).toHaveCount(10_000);
    await expect(rows.last()).toHaveAttribute('title', 'Workspace summary');
    await expect(rows.last().locator('span')).toHaveText('Item');
    await expect(rows.last().locator('b')).toHaveText('9999');
    await page.locator('.bulk').click();
    await expect(rows).toHaveCount(0);
    expect(requests).toHaveLength(initial);
  });

  test('loads lazy region i18n scope on demand when opened and updates reactively', async ({ page }) => {
    const errors: string[] = [];
    const packRequests: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('request', (request) => {
      if (isI18nPack(request.url())) packRequests.push(request.url());
    });

    await page.goto('/i18n/fixture.html');
    await page.waitForSelector('i18n-demo[data-hydrated]');
    await activateInitialNote(page);
    await expect(page.locator('i18n-demo .lazy-panel')).toHaveCount(0);

    const initialPacks = new Set(packRequests);

    // Open lazy region -> generated lazy loader fetches its i18n scope pack alongside chunk.
    await page.locator('i18n-demo .open-lazy').click();
    await expect(page.locator('i18n-demo .lazy-heading')).toHaveText('Lazy Localization Panel');
    await expect(page.locator('i18n-demo .lazy-body')).toHaveText('Opened for archive.zip');
    await expect(page.locator('i18n-demo .lazy-count')).toHaveText('1 queued');

    const newPacks = packRequests.filter((url) => !initialPacks.has(url));
    expect(newPacks).toHaveLength(1);

    // Reactive updates inside the opened lazy body.
    await page.locator('i18n-demo .inc-lazy').click();
    await expect(page.locator('i18n-demo .lazy-count')).toHaveText('2 queued');
    await page.locator('i18n-demo .remove-selected').click();
    await expect(page.locator('i18n-demo .lazy-body')).toHaveText('Opened for backup.tar');

    // Close and reopen cleanly.
    await page.locator('i18n-demo .open-lazy').click();
    await expect(page.locator('i18n-demo .lazy-panel')).toHaveCount(0);
    await page.locator('i18n-demo .open-lazy').click();
    await expect(page.locator('i18n-demo .lazy-heading')).toHaveText('Lazy Localization Panel');
    await expect(page.locator('i18n-demo .lazy-count')).toHaveText('2 queued');

    expect(errors).toEqual([]);
  });
});
