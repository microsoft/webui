// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

type TemplateMeta = Record<string, unknown>;
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { build } from '@microsoft/webui/build.js';
import { Protocol } from '@microsoft/webui';
import { buildFixtureEntries } from '@microsoft/webui-test-support/fixture-build';
import { expect, type Page } from '@playwright/test';
import { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { DirectiveCase } from './sources.js';
import type { WhitespaceItem } from './test-directive-whitespace.js';

const here = dirname(fileURLToPath(import.meta.url));
const tag = 'test-directive-whitespace';
const authoredFile = `${tag}.ts`;

const items: WhitespaceItem[] = [
  {
    id: 'a', label: 'Alpha', visible: true, detail: true,
    children: [{ id: 'a1', label: 'A child 1' }, { id: 'a2', label: 'A child 2' }],
  },
  {
    id: 'b', label: 'Beta', visible: true, detail: false,
    children: [{ id: 'b1', label: 'B child 1' }, { id: 'b2', label: 'B child 2' }],
  },
];

export async function buildBrowserModule(workspace: string): Promise<Map<string, string>> {
  const outDir = resolve(workspace, 'bundle');
  await buildFixtureEntries({
    fixturesRoot: dirname(here),
    entryFileName: authoredFile,
    outDir,
    tsconfig: resolve(here, '../../../tsconfig.test.json'),
    preparedEntries: {
      'aot-runtime': resolve(here, '../../../src/aot-runtime.ts'),
    },
  });
  const modules = new Map<string, string>();
  for (const file of readdirSync(outDir, { recursive: true, encoding: 'utf8' })) {
    if (file.endsWith('.js')) {
      modules.set(file.split(sep).join('/'), readFileSync(resolve(outDir, file), 'utf8'));
    }
  }
  return modules;
}

export function compileFixture(fixture: DirectiveCase, workspace: string) {
  const appDir = resolve(workspace, 'app');
  mkdirSync(appDir, { recursive: true });
  writeFileSync(resolve(appDir, authoredFile), readFileSync(resolve(here, authoredFile)));
  const sourcePath = resolve(appDir, `${tag}.html`);
  writeFileSync(sourcePath, fixture.source, 'utf8');
  expect(readFileSync(sourcePath)).toEqual(Buffer.from(fixture.source, 'utf8'));
  writeFileSync(resolve(appDir, 'index.html'),
    `<!doctype html><html><head><meta charset="utf-8"></head><body><${tag}></${tag}></body></html>`);
  const built = build({
    appDir,
    plugin: 'webui',
    jsClientRuntimeSpecifier: '/directive-whitespace/bundle/aot-runtime.js',
  });
  const protocol = new Protocol(built.protocol, { plugin: 'webui' });
  const published = JSON.parse(protocol.renderComponentTemplates([tag], '')) as {
    templates: Record<string, TemplateMeta>;
  };
  const meta = published.templates[tag];
  expect(meta).toBeDefined();
  const html = protocol.render({
    enabled: true, ready: true, label: 'Action', selected: '', items,
    message: { enabled: true, ready: true, label: 'Action' },
  }).toString('utf8');
  return { meta, html, aotFiles: built.jsClientFiles ?? {} };
}

export function createWorkspace(): string {
  const workspace = resolve(here, `.generated-${process.pid}`);
  mkdirSync(workspace, { recursive: true });
  return workspace;
}

export function removeWorkspace(workspace: string): void {
  rmSync(workspace, { recursive: true, force: true });
}

export async function loadSsr(
  page: Page,
  html: string,
  modules: ReadonlyMap<string, string>,
  aotFiles: Readonly<Record<string, string>> = {},
): Promise<void> {
  await page.route('**/directive-whitespace/fixture.html', route =>
    route.fulfill({ contentType: 'text/html', body: html }));
  await page.route('**/directive-whitespace/bundle/**', route => {
    const file = new URL(route.request().url()).pathname.slice('/directive-whitespace/bundle/'.length);
    const source = modules.get(file);
    return route.fulfill({
      status: source === undefined ? 404 : 200,
      contentType: 'text/javascript',
      body: source ?? `Missing native fixture module: ${file}`,
    });
  });
  await page.route('**/directive-whitespace/aot/**', route => {
    const file = new URL(route.request().url()).pathname.slice('/directive-whitespace/aot/'.length);
    const source = aotFiles[file];
    return route.fulfill({
      status: source === undefined ? 404 : 200,
      contentType: 'text/javascript',
      body: source ?? `Missing compiled AOT module: ${file}`,
    });
  });
  await page.goto('/directive-whitespace/fixture.html');
  await page.evaluate(() => {
    const host = document.querySelector('test-directive-whitespace');
    if (!host?.shadowRoot) throw new Error('SSR must provide a parsed declarative shadow root');
    if (customElements.get('test-directive-whitespace')) throw new Error('Component registered before capture');
    window.__directiveWhitespaceSsr = Array.from(host.shadowRoot.querySelectorAll('*'));
    window.__directiveWhitespaceSsrParents = window.__directiveWhitespaceSsr
      .map(element => element.parentNode);
    window.__directiveWhitespaceKeyedSsr = new Map(
      Array.from(host.shadowRoot.querySelectorAll('[data-id]'), element => [
        `${element.tagName}.${element.className}:${element.getAttribute('data-id')}`,
        element,
      ]),
    );
  });
}

export async function hydrate(page: Page): Promise<void> {
  await page.evaluate(async ([aotUrl, moduleUrl]) => {
    const aot = await import(aotUrl) as { registerAotClient(): void };
    aot.registerAotClient();
    await import(moduleUrl);
  }, [
    '/directive-whitespace/aot/aot/entry.client.mjs',
    `/directive-whitespace/bundle/directive-whitespace/${tag}.js`,
  ] as const);
}

export async function expectOriginalElements(page: Page): Promise<void> {
  expect(await page.evaluate(() => {
    const host = document.querySelector('test-directive-whitespace');
    const current = Array.from(host?.shadowRoot?.querySelectorAll('*') ?? []);
    return current.length === window.__directiveWhitespaceSsr.length
      && current.every((element, index) => element === window.__directiveWhitespaceSsr[index]
        && element.parentNode === window.__directiveWhitespaceSsrParents[index]);
  })).toBe(true);
}
