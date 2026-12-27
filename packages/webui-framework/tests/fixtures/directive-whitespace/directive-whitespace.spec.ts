// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { buildFixtureEntries, workspaceRoot } from '@microsoft/webui-test-support/fixture-build';
import { expect, test, type Page } from '@playwright/test';
import {
  buildBrowserModule,
  compileFixture,
  createWorkspace,
  expectOriginalElements,
  hydrate,
  loadSsr,
  removeWorkspace,
} from './fixture.js';
import { directiveCases, type DirectiveCase } from './sources.js';

let workspace: string;
let browserModule: Awaited<ReturnType<typeof buildBrowserModule>>;

test.beforeAll(async () => {
  workspace = createWorkspace();
  browserModule = await buildBrowserModule(workspace);
});

test.afterAll(() => {
  if (workspace) removeWorkspace(workspace);
});

test('fixture extra builds cannot replace the shared projection proof', async () => {
  const fixturesRoot = resolve(import.meta.dirname, '..');
  const outDir = resolve(workspace, 'manifest-collision');
  const tsconfig = resolve(import.meta.dirname, '../../../tsconfig.test.json');
  await expect(buildFixtureEntries({
    fixturesRoot,
    entryFileName: 'test-directive-whitespace.ts',
    outDir,
    tsconfig,
    extraBuilds: [{
      project: workspaceRoot,
      entries: { alternate: resolve(import.meta.dirname, 'test-directive-whitespace.ts') },
      tsconfig,
      outDir,
    }],
  })).rejects.toThrow('Fixture extra builds must set a distinct manifestPath');
  const proof = await readFile(resolve(outDir, 'webui-projection.json'), 'utf8');
  expect(proof).toContain('directive-whitespace.js');
  expect(proof).not.toContain('alternate.js');
});

for (const fixture of directiveCases) {
  test(`${fixture.name}: SSR hydration and updates`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', error => errors.push(error.message));
    const { html, aotFiles } = compileFixture(fixture, workspace);
    await loadSsr(page, html, browserModule, aotFiles);
    if (fixture.kind === 'keyed') {
      await exerciseKeyed(page);
    } else {
      await exerciseMinimal(page, fixture);
    }
    expect(errors).toEqual([]);
  });
}

test('compiled exponent comparisons agree across SSR, hydration, and reactive updates', async ({ page }) => {
  const { html, aotFiles } = compileFixture({
    name: 'condition plan parity',
    kind: 'if',
    conditions: 3,
    repeats: 0,
    parent: 'ARTICLE',
    source: `<article>
      <if condition="items.length == 2e0"><p id="equal">Two</p></if>
      <if condition="!items.length == 2e0"><p id="unequal">Not two</p></if>
      <if condition="enabled && items.length == 2e0 && !false"><p id="compound">Enabled two</p></if>
    </article>`,
  }, workspace);
  await loadSsr(page, html, browserModule, aotFiles);
  const root = page.locator('test-directive-whitespace');
  await expect(root.locator('#equal')).toHaveText('Two');
  await expect(root.locator('#unequal')).toHaveCount(0);
  await expect(root.locator('#compound')).toHaveText('Enabled two');
  await hydrate(page);
  await expectOriginalElements(page);
  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.enabled = false;
    await host.$whenRendered();
  });
  await expect(root.locator('#equal')).toHaveText('Two');
  await expect(root.locator('#compound')).toHaveCount(0);
  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.items = [];
    await host.$whenRendered();
  });
  await expect(root.locator('#equal')).toHaveCount(0);
  await expect(root.locator('#unequal')).toHaveText('Not two');
});

test('whitespace-preserving elements, initial-LF directives, and shared named repeats match across SSR, hydration, and client remount', async ({ page }) => {
  const { html, aotFiles } = compileFixture({
    name: 'pre whitespace parity',
    kind: 'if',
    conditions: 2,
    repeats: 2,
    parent: 'ARTICLE',
    source: [
      '<article>',
      '<pre id="init-lf">\n<if condition="enabled"><span class="first">A</span></if><b class="second">B</b></pre>',
      '<pre id="lead-dir"><if condition="enabled"><span class="d1">A</span></if>\n<if condition="ready"><span class="d2">B</span></if><b class="tail">C</b></pre>',
      '<pre id="triple-if"><if condition="enabled"><span>A</span></if>\n<if condition="ready"><span>B</span></if>\n<if condition="enabled"><span>C</span></if></pre>',
      '<pre id="num-cr">&#13;<if condition="enabled"><span class="after-cr">A</span></if><b class="cr-tail">B</b></pre>',
      '<pre id="nested-if"><if condition="enabled"><span>X</span>\n<span>Y</span></if></pre>',
      '<div id="normal-for"><for id="shared" each="item in items">\n  <span>{{item.label}}</span>\n  <i>!</i>\n</for></div>',
      '<pre id="pre-for"><for id="shared" each="item in items" /></pre>',
      '</article>',
    ].join(''),
  }, workspace);
  await loadSsr(page, html, browserModule, aotFiles);
  const root = page.locator('test-directive-whitespace');

  const snapshotDom = () => page.evaluate(() => {
    const sr = document.querySelector('test-directive-whitespace')!.shadowRoot!;
    const init = sr.querySelector('#init-lf')!;
    const lead = sr.querySelector('#lead-dir')!;
    const cr = sr.querySelector('#num-cr')!;
    return {
      initOrder: [...init.children].map(el => el.className),
      leadOrder: [...lead.children].map(el => el.className),
      leadText: lead.textContent,
      tripleText: sr.querySelector('#triple-if')!.textContent,
      crNodes: [...cr.childNodes]
        .filter(n => n.nodeType === 1 || n.nodeType === 3)
        .map(n => n.nodeType === 3 ? `T:${JSON.stringify(n.nodeValue)}` : `E:${(n as Element).className}`),
      nestedText: sr.querySelector('#nested-if')!.textContent,
      normalText: sr.querySelector('#normal-for')!.textContent,
      preText: sr.querySelector('#pre-for')!.textContent,
    };
  });

  const ssrSnap = await snapshotDom();
  expect(ssrSnap.initOrder).toEqual(['first', 'second']);
  expect(ssrSnap.leadOrder).toEqual(['d1', 'd2', 'tail']);
  expect(ssrSnap.leadText).toBe('A\nBC');
  expect(ssrSnap.tripleText).toBe('A\nB\nC');
  expect(ssrSnap.crNodes).toEqual(['T:"\\r"', 'E:after-cr', 'E:cr-tail']);
  expect(ssrSnap.nestedText).toBe('X\nY');
  expect(ssrSnap.normalText).toBe('Alpha!Beta!');
  expect(ssrSnap.preText).toBe('\n  Alpha\n  !\n\n  Beta\n  !\n');

  await hydrate(page);
  await expectOriginalElements(page);
  expect(await snapshotDom()).toEqual(ssrSnap);

  // Toggle off and remount from compiled client templates — client DOM must match SSR identically.
  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.enabled = false;
    host.ready = false;
    host.items = [];
    await host.$whenRendered();
  });
  await expect(root.locator('#init-lf .first')).toHaveCount(0);
  await expect(root.locator('#init-lf .second')).toHaveCount(1);

  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.enabled = true;
    host.ready = true;
    host.items = [
      { id: 'a', label: 'Alpha', visible: true, detail: false, children: [] },
      { id: 'b', label: 'Beta', visible: true, detail: false, children: [] },
    ];
    await host.$whenRendered();
  });
  expect(await snapshotDom()).toEqual(ssrSnap);
});

async function exerciseMinimal(page: Page, fixture: DirectiveCase): Promise<void> {
  const buttons = page.locator('test-directive-whitespace button');
  const labels = fixture.kind === 'if' ? ['Action'] : ['Alpha', 'Beta'];
  await expect(buttons).toHaveText(labels);
  expect(await buttons.evaluateAll(elements =>
    elements.map(element => element.parentElement?.tagName)))
    .toEqual(labels.map(() => fixture.parent));

  await hydrate(page);
  await expectOriginalElements(page);
  await page.evaluate(() => {
    document.querySelector('test-directive-whitespace')!.replaceUnchanged();
  });
  await expect(buttons).toHaveCount(labels.length);
  await expectOriginalElements(page);
  await expect(page.locator('test-directive-whitespace if, test-directive-whitespace for')).toHaveCount(0);

  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.label = 'Updated';
    host.message = { ...host.message, label: 'Updated' };
    host.items = host.items.map(item => ({ ...item, label: `${item.label}!` }));
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  });
  await expect(buttons).toHaveText(fixture.kind === 'if' ? ['Updated'] : ['Alpha!', 'Beta!']);
  if (fixture.kind === 'for') {
    await buttons.nth(1).click();
    expect(await page.evaluate(() =>
      document.querySelector('test-directive-whitespace')!.selected)).toBe('b');
  }

  await page.evaluate(async ({ kind, message }) => {
    const host = document.querySelector('test-directive-whitespace')!;
    if (message) host.message = { ...host.message, enabled: false };
    else if (kind === 'if') host.enabled = false;
    else host.items = [];
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  }, fixture);
  await expect(buttons).toHaveCount(0);
  expect(await page.evaluate(() => window.__directiveWhitespaceSsr
    .filter(element => element.tagName === 'BUTTON')
    .every(element => !element.isConnected))).toBe(true);

  await page.evaluate(async ({ kind, message }) => {
    const host = document.querySelector('test-directive-whitespace')!;
    if (message) host.message = { ...host.message, enabled: true };
    else if (kind === 'if') host.enabled = true;
    else host.items = [{ id: 'c', label: 'New', visible: true, detail: true, children: [] }];
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  }, fixture);
  await expect(buttons).toHaveText(fixture.kind === 'if' ? ['Updated'] : ['New']);
  expect(await buttons.evaluateAll(elements =>
    elements.map(element => element.parentElement?.tagName))).toEqual([fixture.parent]);

  if (fixture.conditions === 2) {
    await page.evaluate(async () => {
      const host = document.querySelector('test-directive-whitespace')!;
      host.ready = false;
      host.message = { ...host.message, ready: false };
      await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
    });
    await expect(buttons).toHaveCount(0);
    await expect(page.locator('test-directive-whitespace article > footer')).toHaveCount(1);
  }
}

async function exerciseKeyed(page: Page): Promise<void> {
  const root = page.locator('test-directive-whitespace');
  await expect(root.locator('button')).toHaveCount(7);
  await expect(root.locator('article > .rows > div > .pick')).toHaveText(['Alpha', 'Beta']);
  await expect(root.locator('article > .rows > div > .child'))
    .toHaveText(['A child 1', 'A child 2', 'B child 1', 'B child 2']);
  await expect(root.locator('article > footer > .tail')).toHaveText('Action');
  await hydrate(page);
  await expectOriginalElements(page);
  await page.evaluate(() => {
    document.querySelector('test-directive-whitespace')!.replaceUnchanged();
  });
  await expect(root.locator('button')).toHaveCount(7);
  await expectOriginalElements(page);
  await expect(root.locator('if, for, [key]')).toHaveCount(0);

  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.items = [...host.items].reverse().map(item => ({
      ...item, label: `${item.label}!`, children: [...item.children].reverse().map(child => ({ ...child })),
    }));
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  });
  await expect(root.locator('.pick')).toHaveText(['Beta!', 'Alpha!']);
  await expect(root.locator('.child')).toHaveText(['B child 2', 'B child 1', 'A child 2', 'A child 1']);
  expect(await root.locator('.pick').evaluateAll(elements =>
    elements.map(element => (element as HTMLButtonElement).value))).toEqual(['Beta!', 'Alpha!']);
  expect(await page.evaluate(() => {
    const root = document.querySelector('test-directive-whitespace')!.shadowRoot!;
    return window.__directiveWhitespaceSsr.every((element, index) => element.isConnected
      && element.parentNode === window.__directiveWhitespaceSsrParents[index])
      && Array.from(root.querySelectorAll('[data-id]')).every(element =>
        window.__directiveWhitespaceKeyedSsr.get(
          `${element.tagName}.${element.className}:${element.getAttribute('data-id')}`,
        ) === element);
  })).toBe(true);
  await expect(root.locator('button')).toHaveCount(7);
  await root.locator('.pick').first().click();
  await expect(root.locator('output')).toHaveText('b');
  await root.locator('.child').last().click();
  await expect(root.locator('output')).toHaveText('a1');
  await root.locator('.tail').click();
  await expect(root.locator('output')).toHaveText('tail');

  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.items = host.items.map(item => ({ ...item, visible: item.id !== 'a', detail: true }));
    host.ready = false;
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  });
  await expect(root.locator('button')).toHaveCount(3);
  await expect(root.locator('article > .rows > div > .pick')).toHaveText(['Beta!']);
  await expect(root.locator('.detail')).toHaveText(['Beta!']);
  await expect(root.locator('footer')).toHaveCount(0);

  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.enabled = false;
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  });
  await expect(root.locator('button, .rows, .detail')).toHaveCount(0);
  await expect(root.locator('output')).toHaveText('tail');
  await page.evaluate(async () => {
    const host = document.querySelector('test-directive-whitespace')!;
    host.enabled = true;
    host.ready = true;
    host.items = host.items.map(item => ({ ...item, visible: true }));
    await new Promise<void>(r => queueMicrotask(() => queueMicrotask(r)));
  });
  await expect(root.locator('button')).toHaveCount(7);
  await expect(root.locator('article > .rows > div > .pick')).toHaveText(['Beta!', 'Alpha!']);
  await expect(root.locator('article > footer > .tail')).toHaveCount(1);
  await root.locator('.pick').last().click();
  await expect(root.locator('output')).toHaveText('a');
}
