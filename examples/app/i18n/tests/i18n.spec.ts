// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test, type Page, type Response } from '@playwright/test';
import { createHash } from 'node:crypto';
import { readdirSync, readFileSync } from 'node:fs';
import { basename } from 'node:path';

interface ScopePackResponse {
  release: string;
  scopeId: string;
  locale: string;
  response: Response;
}

function trackI18nScopeRequests(page: Page): ScopePackResponse[] {
  const recorded: ScopePackResponse[] = [];
  page.on('response', response => {
    const url = response.url();
    const match = /\/i18n\/([0-9a-f]{16})\/([^/]+)\/([0-9a-f]{64})\.json(?:\?.*)?$/.exec(url);
    if (!match || !response.ok()) return;
    const [, release, locale, scopeHex] = match;
    recorded.push({ release, scopeId: `sha256:${scopeHex}`, locale, response });
  });
  return recorded;
}

async function expectScopePacks(entries: ScopePackResponse[], release: string | null, locale: string) {
  expect(release).toMatch(/^[0-9a-f]{16}$/);
  expect(entries.length).toBeGreaterThan(0);
  for (const entry of entries) {
    expect(entry.release).toBe(release);
    expect(entry.locale).toBe(locale);
    const pack = await entry.response.json();
    expect(pack.id).toBe(entry.scopeId);
    expect(pack.locale).toBe(locale);
    expect(Array.isArray(pack.messages)).toBe(true);
  }
}

function extractWebUIData(html: string): Record<string, unknown> {
  const match = /<script[^>]*id="webui-data"[^>]*>([\s\S]*?)<\/script>/.exec(html);
  expect(match, 'SSR HTML must include #webui-data').not.toBeNull();
  return JSON.parse(match![1]) as Record<string, unknown>;
}

test.describe('i18n example', () => {
  test('renders localized SSR HTML in English and Spanish without leaking server pack or dictionary', async ({ request }) => {
    const enResponse = await request.get('/?lang=en');
    expect(enResponse.status()).toBe(200);
    const enHtml = await enResponse.text();
    const enReleaseMatch = /data-i18n-release="([0-9a-f]{16})"/.exec(enHtml);
    expect(enReleaseMatch, 'SSR HTML must pin data-i18n-release').not.toBeNull();
    const release = enReleaseMatch![1];
    expect(enHtml).toContain('<html lang="en"');
    expect(enHtml).toContain('<title>Release Queue — WebUI i18n</title>');
    expect(enHtml).toContain('2 packages queued');
    expect(enHtml).toContain('Ada has 2 active packages');
    expect(enHtml).toContain('Track: Stable Track');
    expect(enHtml).toContain('Track: Canary');
    expect(enHtml).toContain('v3.7.0 by Ada');
    expect(enHtml).toContain('&lt;b&gt;not HTML&lt;&#x2F;b&gt;');

    const enData = extractWebUIData(enHtml);
    const enDataText = JSON.stringify(enData);
    expect('$webui' in enData).toBe(false);
    expect('i18n' in enData).toBe(false);
    expect('messages' in enData).toBe(false);
    expect('strings' in enData).toBe(false);
    expect(enDataText).not.toContain('Release Queue');
    expect(enDataText).not.toContain('packages queued');

    const esResponse = await request.get('/?lang=es');
    expect(esResponse.status()).toBe(200);
    const esHtml = await esResponse.text();
    expect(esHtml).toContain(`data-i18n-release="${release}"`);
    expect(esHtml).toContain('<html lang="es"');
    expect(esHtml).toContain('<title>Cola de lanzamientos — WebUI i18n</title>');
    expect(esHtml).toContain('2 paquetes en cola');
    expect(esHtml).toContain('Hay 2 paquetes activos de Ada');
    expect(esHtml).toContain('Canal: Stable Track');
    expect(esHtml).toContain('Canal: Canary');
    expect(esHtml).toContain('Por Ada · v3.7.0');

    const esData = extractWebUIData(esHtml);
    const esDataText = JSON.stringify(esData);
    expect('$webui' in esData).toBe(false);
    expect(esDataText).not.toContain('Cola de lanzamientos');
    expect(esDataText).not.toContain('paquetes en cola');

    // Server packs must never be exposed via static serving.
    const privateDir = new URL('../.i18n-server/', import.meta.url);
    const privateFiles = readdirSync(privateDir, { recursive: true, withFileTypes: true })
      .filter(file => file.isFile()).map(file => file.name);
    expect(privateFiles).toEqual(expect.arrayContaining(['default-state.json', 'release.json', 'server.json']));
    const defaults = JSON.parse(readFileSync(new URL('default-state.json', privateDir), 'utf8'));
    expect(defaults.i18nRelease).toBe(release);
    expect('$webui' in defaults).toBe(false);
    const metadata = JSON.parse(readFileSync(new URL('release.json', privateDir), 'utf8'));
    expect(metadata.release).toBe(release);
    for (const locale of ['en', 'es']) {
      const bytes = readFileSync(new URL(`${locale}/server.json`, privateDir));
      const digest = `sha256:${createHash('sha256').update(bytes).digest('hex')}`;
      expect(metadata.packIds[locale]).toBe(digest);
      expect(JSON.parse(bytes.toString()).locale).toBe(locale);
      expect(enHtml).not.toContain(digest);
      expect(esHtml).not.toContain(digest);
    }
    const publicFiles = readdirSync(new URL('../dist/', import.meta.url), { recursive: true })
      .map(file => basename(file));
    for (const file of privateFiles) expect(publicFiles).not.toContain(file);
    expect((await request.get('/i18n/en/server.json')).status()).toBe(404);
    expect((await request.get('/i18n/es/server.json')).status()).toBe(404);
    expect((await request.get(`/i18n/${release}/en/server.json`)).status()).toBe(404);
    expect((await request.get(`/i18n/${release}/es/server.json`)).status()).toBe(404);
  });

  test('language links open a new localized document without changing the wording release', async ({ page }) => {
    await page.goto('/');
    const release = await page.locator('html').getAttribute('data-i18n-release');
    await page.getByTestId('lang-es').click();
    await expect(page.getByTestId('page-heading')).toHaveText('Cola de lanzamientos');
    await expect(page.locator('html')).toHaveAttribute('lang', 'es');
    expect(await page.locator('html').getAttribute('data-i18n-release')).toBe(release);
    await page.getByTestId('lang-en').click();
    await expect(page.getByTestId('page-heading')).toHaveText('Release Queue');
    await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  });

  test('supports live plurals, reordered args, quoted vs scoped values, repeat, and plain-text safety in English', async ({ page }) => {
    const scopeRequests = trackI18nScopeRequests(page);
    await page.goto('/?lang=en');
    await expect(page.getByTestId('page-heading')).toHaveText('Release Queue');

    // Static inert attributes
    await expect(page.getByTestId('package-input')).toHaveAttribute('placeholder', 'Package name (e.g. webui-cli)');
    await expect(page.getByTestId('package-input')).toHaveAttribute('aria-label', 'New package name');
    await expect(page.getByTestId('clear-queue')).toHaveAttribute('title', 'Remove all queued packages');

    // Quoted literal stays static while scoped path updates reactively
    await expect(page.getByTestId('quoted-badge')).toHaveText('Track: Stable Track');
    await expect(page.getByTestId('scoped-badge')).toHaveText('Track: Canary');
    await page.getByTestId('switch-channel').click();
    await expect(page.getByTestId('quoted-badge')).toHaveText('Track: Stable Track');
    await expect(page.getByTestId('scoped-badge')).toHaveText('Track: Beta');

    // Repeat items + reordered args + positional aria-label
    await expect(page.getByTestId('queue-item')).toHaveCount(2);
    await expect(page.getByTestId('item-meta').first()).toHaveText('v3.7.0 by Ada');
    await expect(page.getByTestId('remove-item').first()).toHaveAttribute('aria-label', 'Remove webui-core');

    // Live plurals: 2 -> 1 -> 0 -> 1
    await expect(page.getByTestId('plural-summary')).toHaveText('2 packages queued');
    await expect(page.getByTestId('reordered-status')).toHaveText('Ada has 2 active packages');

    await page.getByTestId('remove-item').first().click();
    await expect(page.getByTestId('plural-summary')).toHaveText('1 package queued');
    await expect(page.getByTestId('reordered-status')).toHaveText('Ada has 1 active package');

    await page.getByTestId('clear-queue').click();
    await expect(page.getByTestId('plural-summary')).toHaveText('No packages queued');
    await expect(page.getByTestId('reordered-status')).toHaveText('Ada has no active packages');
    await expect(page.getByTestId('empty-state')).toHaveText('Queue is empty. Add a package to resume.');

    // Plain-text safety: neither catalog HTML nor interpolated user input injects DOM elements
    const safetyNote = page.getByTestId('safety-literal');
    await expect(safetyNote).toHaveText('Literal text <b>not HTML</b>: <img src=x onerror=alert(1)>');
    await expect(safetyNote.locator('b, img, script')).toHaveCount(0);

    await page.getByTestId('package-input').fill('<em>not-italic</em>');
    await page.getByTestId('add-package').click();
    await expect(page.getByTestId('plural-summary')).toHaveText('1 package queued');
    const addedItem = page.getByTestId('queue-item').first();
    await expect(addedItem.getByTestId('item-name')).toHaveText('<em>not-italic</em>');
    await expect(addedItem.locator('em')).toHaveCount(0);
    await expect(addedItem.getByTestId('remove-item')).toHaveAttribute('aria-label', 'Remove <em>not-italic</em>');

    // Verify per-scope client packs were loaded on startup pinned to the document release
    const pageRelease = await page.locator('html').getAttribute('data-i18n-release');
    await expectScopePacks(scopeRequests, pageRelease, 'en');
    const eagerScopes = new Set(scopeRequests.map(entry => entry.scopeId));
    await expect(page.getByTestId('lazy-details')).toHaveCount(0);

    // Demand-loaded <if lazy="demand"> fetches its own scope pack only when opened
    await page.getByTestId('toggle-details').click();
    await expect(page.getByTestId('lazy-details')).toBeVisible();
    await expect(page.getByTestId('details-heading')).toHaveText('Release retention policy');
    await expect(page.getByTestId('details-retention')).toHaveText('Retained for 1 day');
    await expect(page.getByTestId('details-scope-note')).toHaveText('Mode: Immutable release');

    const newLazyScopes = scopeRequests.filter(entry => !eagerScopes.has(entry.scopeId));
    await expectScopePacks(newLazyScopes, pageRelease, 'en');

    // Live numeric plural inside demand-loaded lazy region
    await page.getByTestId('extend-retention').click();
    await expect(page.getByTestId('details-retention')).toHaveText('Retained for 2 days');
  });

  test('renders Spanish locale with reordered arguments, live plurals, and per-scope lazy pack', async ({ page }) => {
    const scopeRequests = trackI18nScopeRequests(page);
    await page.goto('/?lang=es');

    await expect(page.getByTestId('page-heading')).toHaveText('Cola de lanzamientos');
    await expect(page.getByTestId('quoted-badge')).toHaveText('Canal: Stable Track');
    await expect(page.getByTestId('scoped-badge')).toHaveText('Canal: Canary');
    await expect(page.getByTestId('plural-summary')).toHaveText('2 paquetes en cola');
    await expect(page.getByTestId('reordered-status')).toHaveText('Hay 2 paquetes activos de Ada');
    await expect(page.getByTestId('item-meta').first()).toHaveText('Por Ada · v3.7.0');
    await expect(page.getByTestId('remove-item').first()).toHaveAttribute('aria-label', 'Quitar webui-core');

    await page.getByTestId('switch-channel').click();
    await expect(page.getByTestId('quoted-badge')).toHaveText('Canal: Stable Track');
    await expect(page.getByTestId('scoped-badge')).toHaveText('Canal: Beta');

    await page.getByTestId('remove-item').first().click();
    await expect(page.getByTestId('plural-summary')).toHaveText('1 paquete en cola');
    await expect(page.getByTestId('reordered-status')).toHaveText('Hay 1 paquete activo de Ada');

    await page.getByTestId('clear-queue').click();
    await expect(page.getByTestId('plural-summary')).toHaveText('No hay paquetes en cola');
    await expect(page.getByTestId('reordered-status')).toHaveText('No hay paquetes activos de Ada');

    const pageRelease = await page.locator('html').getAttribute('data-i18n-release');
    await expectScopePacks(scopeRequests, pageRelease, 'es');
    const eagerScopes = new Set(scopeRequests.map(entry => entry.scopeId));
    await page.getByTestId('toggle-details').click();
    await expect(page.getByTestId('details-heading')).toHaveText('Política de retención');
    await expect(page.getByTestId('details-retention')).toHaveText('Retenido durante 1 día');
    await expect(page.getByTestId('details-scope-note')).toHaveText('Modo: Immutable release');

    const lazyScopes = scopeRequests.filter(entry => !eagerScopes.has(entry.scopeId));
    await expectScopePacks(lazyScopes, pageRelease, 'es');

    await page.getByTestId('extend-retention').click();
    await expect(page.getByTestId('details-retention')).toHaveText('Retenido durante 2 días');
  });
});
