// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Browser regression tests for controlled native form inputs across the NTP
// example components, built through the real WebUI compiler and runtime.

import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { buildExampleClient } from '../../../../packages/webui-test-support/src/esbuild-client.mjs';
import { STATE } from './app.mjs';
import { buildFixture } from './build.mjs';
import { PERF_INIT, load } from './measure.mjs';
import { serve } from './serve.mjs';

const root = realpathSync(resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..'));
const require = createRequire(join(root, 'packages', 'webui-test-support', 'package.json'));
const { chromium } = require('@playwright/test');
const esbuild = require('esbuild');

assert.ok(process.env.WEBUI_ADDON_PATH, 'Set WEBUI_ADDON_PATH to the freshly built handler addon.');
assert.ok(process.env.WEBUI_BUILD_ADDON_PATH, 'Set WEBUI_BUILD_ADDON_PATH to the freshly built compiler addon.');

const { compileProjection, prepareBuild } = await import(
  pathToFileURL(join(root, 'packages', 'webui', 'dist', 'build.js')).href
);
const { Protocol } = await import(
  pathToFileURL(join(root, 'packages', 'webui', 'dist', 'index.js')).href
);
const buildClient = options => buildExampleClient(esbuild, compileProjection, options);

const PIXEL = Buffer.from('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7', 'base64');

describe('NTP controlled native form inputs', () => {
  let scratch;
  let server;
  let browser;
  let pageUrl;

  before(async () => {
    mkdirSync(join(root, 'target'), { recursive: true });
    scratch = mkdtempSync(join(root, 'target', 'lazy-ntp-test-'));
    const fixture = await buildFixture({
      key: 'lazy-link',
      scratch,
      root,
      prepareBuild,
      Protocol,
      buildClient,
    });
    const fixtures = new Map([['lazy-link', fixture]]);
    server = await serve(fixtures, STATE, PIXEL);
    pageUrl = `${server.origin}/lazy-link/`;
    browser = await chromium.launch();
  });

  after(async () => {
    await browser?.close();
    server?.close();
    if (scratch) rmSync(scratch, { recursive: true, force: true });
  });

  async function openPage(t) {
    const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
    await context.addInitScript(PERF_INIT);
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', error => errors.push(String(error)));
    t.after(async () => {
      await context.close();
      assert.deepEqual(errors, [], 'Unexpected uncaught page errors');
    });
    await load(page, pageUrl);
    return page;
  }

  test('ntp-top-sites-editor clears both live inputs and model state after adding a site', async t => {
    const page = await openPage(t);
    await page.evaluate(() => window.__bench.open('edit'));

    const editor = page.locator('ntp-top-sites-editor');
    const titleInput = editor.locator('input[name="title"]');
    const urlInput = editor.locator('input[name="url"]');
    const addButton = editor.locator('form.add button[type="submit"]');
    const rows = editor.locator('.row');

    const initialCount = await rows.count();
    assert.equal(initialCount, STATE.sites.length);

    await titleInput.fill('Example');
    await urlInput.fill('example.com');
    await addButton.click();

    await page.waitForFunction(
      expected => {
        const host = document.querySelector('ntp-app')?.shadowRoot
          ?.querySelector('ntp-top-sites')?.shadowRoot
          ?.querySelector('ntp-top-sites-editor');
        return (host?.shadowRoot?.querySelectorAll('.row').length ?? 0) === expected;
      },
      initialCount + 1,
      { timeout: 10_000 }
    );

    const state = await page.evaluate(async () => {
      const host = document.querySelector('ntp-app').shadowRoot
        .querySelector('ntp-top-sites').shadowRoot
        .querySelector('ntp-top-sites-editor');
      await host.$whenRendered();
      const title = host.shadowRoot.querySelector('input[name="title"]');
      const url = host.shadowRoot.querySelector('input[name="url"]');
      const lastRow = host.shadowRoot.querySelectorAll('.row');
      const added = lastRow[lastRow.length - 1];
      return {
        rowCount: lastRow.length,
        addedTitle: added?.querySelector('strong')?.textContent ?? '',
        addedHost: added?.querySelector('small')?.textContent ?? '',
        modelTitle: host.newTitle,
        modelUrl: host.newUrl,
        liveTitle: title.value,
        liveUrl: url.value,
      };
    });

    assert.deepEqual(state, {
      rowCount: initialCount + 1,
      addedTitle: 'Example',
      addedHost: 'example.com',
      modelTitle: '',
      modelUrl: '',
      liveTitle: '',
      liveUrl: '',
    });

    // Adding a second site immediately verifies consecutive controlled submits work cleanly.
    await titleInput.fill('WebUI');
    await urlInput.fill('webui.dev');
    await addButton.click();

    await page.waitForFunction(
      expected => {
        const host = document.querySelector('ntp-app')?.shadowRoot
          ?.querySelector('ntp-top-sites')?.shadowRoot
          ?.querySelector('ntp-top-sites-editor');
        return (host?.shadowRoot?.querySelectorAll('.row').length ?? 0) === expected;
      },
      initialCount + 2,
      { timeout: 10_000 }
    );

    const secondState = await page.evaluate(async () => {
      const host = document.querySelector('ntp-app').shadowRoot
        .querySelector('ntp-top-sites').shadowRoot
        .querySelector('ntp-top-sites-editor');
      await host.$whenRendered();
      return {
        modelTitle: host.newTitle,
        modelUrl: host.newUrl,
        liveTitle: host.shadowRoot.querySelector('input[name="title"]').value,
        liveUrl: host.shadowRoot.querySelector('input[name="url"]').value,
      };
    });

    assert.deepEqual(secondState, {
      modelTitle: '',
      modelUrl: '',
      liveTitle: '',
      liveUrl: '',
    });
  });

  test('ntp-background-gallery unchecks live daily switch when shuffle disables it after user toggle', async t => {
    const page = await openPage(t);
    await page.evaluate(() => window.__bench.open('gallery'));

    const gallery = page.locator('ntp-background-gallery');
    const dailySwitch = gallery.locator('input[type="checkbox"]');

    // Toggle off then back on so checkedness is dirty before shuffle() clears it.
    await dailySwitch.click();
    await dailySwitch.click();
    await gallery.getByRole('button', { name: 'Surprise me' }).click();

    const state = await page.evaluate(async () => {
      const host = document.querySelector('ntp-app').shadowRoot
        .querySelector('ntp-background').shadowRoot
        .querySelector('ntp-background-gallery');
      await host.$whenRendered();
      return {
        modelDaily: host.daily,
        liveChecked: host.shadowRoot.querySelector('input[type="checkbox"]').checked,
      };
    });

    assert.deepEqual(state, { modelDaily: false, liveChecked: false });
  });

  test('ntp-settings-panel updates live radios, switches, and selects on preset, reset, and undo', async t => {
    const page = await openPage(t);
    await page.evaluate(() => window.__bench.open('settings'));

    const panel = page.locator('ntp-settings-panel');
    const bgSwitch = panel.locator('input[data-key="showBackground"]');
    const weatherSwitch = panel.locator('input[data-key="showWeather"]');
    const feedSelect = panel.locator('select').nth(0);
    const rowsSelect = panel.locator('select').nth(1);
    const focusedRadio = panel.locator('input[name="layout"][value="focused"]');

    const readControls = () => page.evaluate(async () => {
      const host = document.querySelector('ntp-app').shadowRoot
        .querySelector('ntp-settings').shadowRoot
        .querySelector('ntp-settings-panel');
      await host.$whenRendered();
      const root = host.shadowRoot;
      const checkedRadio = root.querySelector('input[name="layout"]:checked')?.value ?? '';
      const selects = root.querySelectorAll('select');
      return {
        modelLayout: host.layout,
        liveLayout: checkedRadio,
        liveBg: root.querySelector('input[data-key="showBackground"]').checked,
        liveWeather: root.querySelector('input[data-key="showWeather"]').checked,
        liveFeed: selects[0].value,
        liveRows: selects[1].value,
      };
    });

    // User edits controls directly (marking their live state dirty).
    await bgSwitch.click();
    await feedSelect.selectOption('off');
    await rowsSelect.selectOption('2');
    assert.deepEqual(await readControls(), {
      modelLayout: 'custom',
      liveLayout: 'custom',
      liveBg: false,
      liveWeather: true,
      liveFeed: 'off',
      liveRows: '2',
    });

    // Switching to the Focused preset must overwrite dirty selects and switches.
    await focusedRadio.click();
    assert.deepEqual(await readControls(), {
      modelLayout: 'focused',
      liveLayout: 'focused',
      liveBg: false,
      liveWeather: false,
      liveFeed: 'headings',
      liveRows: '1',
    });

    // Undo must revert dirty controls back to the previous custom state.
    await panel.getByRole('button', { name: 'Undo' }).click();
    assert.deepEqual(await readControls(), {
      modelLayout: 'custom',
      liveLayout: 'custom',
      liveBg: false,
      liveWeather: true,
      liveFeed: 'off',
      liveRows: '2',
    });

    // Reset to defaults must restore every dirty control.
    await panel.getByRole('button', { name: 'Reset to defaults' }).click();
    assert.deepEqual(await readControls(), {
      modelLayout: 'inspirational',
      liveLayout: 'inspirational',
      liveBg: true,
      liveWeather: true,
      liveFeed: 'scroll',
      liveRows: '1',
    });

    // Toggling weather off switches layout back to custom.
    await weatherSwitch.click();
    assert.deepEqual(await readControls(), {
      modelLayout: 'custom',
      liveLayout: 'custom',
      liveBg: true,
      liveWeather: false,
      liveFeed: 'scroll',
      liveRows: '1',
    });
  });

  test('ntp-search updates live search input when picking a suggestion after typing', async t => {
    const page = await openPage(t);
    const search = page.locator('ntp-search');
    const queryInput = search.locator('input.query');

    await queryInput.fill('we');
    const suggestion = search.locator('.suggestion[data-text="weather"]');
    await suggestion.waitFor({ state: 'visible', timeout: 10_000 });
    await suggestion.click();

    const state = await page.evaluate(async () => {
      const host = document.querySelector('ntp-app').shadowRoot.querySelector('ntp-search');
      await host.$whenRendered();
      return {
        modelQuery: host.query,
        liveValue: host.shadowRoot.querySelector('input.query').value,
      };
    });

    assert.deepEqual(state, { modelQuery: 'weather', liveValue: 'weather' });
  });
});
