// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Builds and renders WebUI fixtures from real HTML templates.
 *
 * Each fixture directory may contain a `src/` subdirectory with real WebUI
 * template files (index.html, component HTML).  When present, this module
 * compiles the templates via `@microsoft/webui/build.js` build() and renders them
 * into full SSR HTML — replacing the need for hand-crafted fixture.html
 * files and manual TemplateMeta construction.
 */

import {
  cpSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
  watch,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { build } from '@microsoft/webui/build.js';
import { Protocol } from '@microsoft/webui';

export interface RenderedFixture {
  /** Fixture directory name (e.g. "counter"). */
  name: string;
  /** Full rendered HTML including compiled template metadata and hydration markers. */
  html: string;
  /** Opt-in for request/stream fixtures that reuse one compiled protocol. */
  protocol?: Protocol;
  render?: (state: string) => string;
  /** Lazy-region packs by file name; serve them under `_webui/packs/` beside the page. */
  packs?: ReadonlyMap<string, string>;
  /** Link-mode CSS files by emitted file name beside the page. */
  styles?: ReadonlyMap<string, string>;
}

export interface RenderFixturesOptions {
  /** Root directory containing fixture subdirectories. */
  fixturesRoot: string;
  /** Write rendered HTML to fixture directories as fixture.html (default: false). */
  writeFiles?: boolean;
  /** Watch src/ dirs for changes and re-render automatically (default: false). */
  watchMode?: boolean;
  /** Bundler projection manifest shared by authored fixture entries. */
  projectionManifest?: string;
}

export interface FixtureConfigOverrides {
  css?: 'link' | 'style' | 'module';
  dom?: 'shadow' | 'light';
  cssBundle?: boolean;
  retainProtocol?: boolean;
  keepClientTemplates?: boolean;
  lightCssScope?: 'global' | 'at-scope';
}

/** Build and render a single fixture from its src/ directory. */
function renderOne(
  fixturePath: string,
  name: string,
  projectionManifest?: string,
  overrides?: FixtureConfigOverrides,
): RenderedFixture | null {
  const srcDir = resolve(fixturePath, 'src');
  if (!existsSync(resolve(srcDir, 'index.html'))) {
    return null;
  }

  const stateFile = resolve(fixturePath, 'state.json');
  const state = existsSync(stateFile)
    ? readFileSync(stateFile, 'utf-8')
    : '{}';

  const configFile = resolve(fixturePath, 'webui.config.json');
  const fixtureConfig: Record<string, unknown> = {
    ...(existsSync(configFile) ? JSON.parse(readFileSync(configFile, 'utf-8')) : {}),
    ...overrides,
  };

  const authoredEntryPath = resolve(fixturePath, 'element.ts');
  const hasAuthoredEntry = existsSync(authoredEntryPath);
  const authoredEntrySource = hasAuthoredEntry
    ? readFileSync(authoredEntryPath, 'utf-8')
    : '';
  const authoredTags = hasAuthoredEntry
    ? collectDefinedTags(authoredEntrySource)
    : new Set<string>();
  const authoredSource = hasAuthoredEntry
    ? createAuthoredSourceMirror(srcDir, authoredTags, authoredEntrySource)
    : null;
  const buildOptions: Parameters<typeof build>[0] = hasAuthoredEntry
    ? { appDir: authoredSource?.fixturePath ?? fixturePath, entry: 'src/index.html', plugin: 'webui' }
    : { appDir: srcDir, plugin: 'webui' };
  if (fixtureConfig.css === 'link' || fixtureConfig.css === 'style' || fixtureConfig.css === 'module') {
    buildOptions.css = fixtureConfig.css;
  }
  if (fixtureConfig.dom === 'shadow' || fixtureConfig.dom === 'light') {
    buildOptions.dom = fixtureConfig.dom;
  }
  if (fixtureConfig.lightCssScope === 'global' || fixtureConfig.lightCssScope === 'at-scope') {
    buildOptions.lightCssScope = fixtureConfig.lightCssScope;
  }
  if (typeof fixtureConfig.cssBundle === 'boolean') {
    buildOptions.cssBundle = fixtureConfig.cssBundle;
  }
  if (typeof fixtureConfig.keepClientTemplates === 'boolean') {
    buildOptions.keepClientTemplates = fixtureConfig.keepClientTemplates;
  } else if (fixtureUsesImperativeCreateElement(fixturePath, authoredEntrySource)) {
    // Synthetic Playwright CSR-parity fixtures imperatively call document.createElement()
    // on static SSR components; preserve their client HTML unless explicitly disabled.
    buildOptions.keepClientTemplates = true;
  }
  if (projectionManifest) {
    buildOptions.projectionManifests = [projectionManifest];
  }

  const result = (() => {
    try {
      return build(buildOptions);
    } finally {
      if (authoredSource) {
        rmSync(authoredSource.rootPath, { recursive: true, force: true });
      }
    }
  })();

  if (!result.protocol || result.protocol.length === 0) {
    throw new Error(
      `[fixture-render] build() returned empty protocol for fixture "${name}". ` +
      `Check ${srcDir}/index.html for syntax errors.`,
    );
  }

  const renderEntry = hasAuthoredEntry ? 'src/index.html' : 'index.html';
  const protocol = new Protocol(result.protocol, { plugin: 'webui' });
  let html = protocol.render(state, { entry: renderEntry }).toString('utf8');
  let rerender: ((state: string) => string) | undefined;

  {
    const scriptPath = hasAuthoredEntry
      ? `/dist/${name}/element.js`
      : '/dist/static-host.js';
    // Authored fixtures use native split ES modules, matching application timing.
    // The standalone scriptless template host remains a classic IIFE.
    const scriptType = hasAuthoredEntry ? ' type="module"' : '';
    const scriptTag = `<script${scriptType} src="${scriptPath}"></script>`;
    const inject = (source: string): string => {
      const bodyEnd = source.lastIndexOf('</body>');
      return bodyEnd === -1
        ? source + scriptTag
        : source.slice(0, bodyEnd) + scriptTag + source.slice(bodyEnd);
    };
    html = inject(html);
    if (fixtureConfig.retainProtocol === true) {
      rerender = state => inject(protocol.render(state, { entry: renderEntry }).toString('utf8'));
    }
  }

  let packs: Map<string, string> | undefined;
  for (const pack of result.lazyPackFiles) {
    (packs ??= new Map()).set(pack.fileName, pack.content);
  }
  let styles: Map<string, string> | undefined;
  for (let i = 0; i + 1 < result.cssFiles.length; i += 2) {
    (styles ??= new Map()).set(result.cssFiles[i], result.cssFiles[i + 1]);
  }
  const rendered: RenderedFixture = { name, html };
  if (rerender) {
    rendered.protocol = protocol;
    rendered.render = rerender;
  }
  if (packs) rendered.packs = packs;
  if (styles) rendered.styles = styles;
  return rendered;
}

interface AuthoredSourceMirror {
  rootPath: string;
  fixturePath: string;
}

function createAuthoredSourceMirror(
  srcDir: string,
  authoredTags: Set<string>,
  authoredEntrySource: string,
): AuthoredSourceMirror {
  const rootPath = mkdtempSync(resolve(tmpdir(), 'webui-fixture-'));
  const fixturePath = resolve(rootPath, 'fixture');
  const mirroredSrcDir = resolve(fixturePath, 'src');
  cpSync(srcDir, mirroredSrcDir, { recursive: true });
  writeAuthoredComponentMarkers(mirroredSrcDir, authoredTags, authoredEntrySource);
  return { rootPath, fixturePath };
}

function collectDefinedTags(source: string): Set<string> {
  const tags = new Set<string>();
  let cursor = 0;
  while (cursor < source.length) {
    const defineIndex = source.indexOf('.define(', cursor);
    if (defineIndex === -1) {
      break;
    }
    let valueStart = defineIndex + '.define('.length;
    while (valueStart < source.length && source[valueStart] === ' ') {
      valueStart++;
    }
    const quote = source[valueStart];
    if (quote !== '\'' && quote !== '"' && quote !== '`') {
      cursor = valueStart + 1;
      continue;
    }
    const valueEnd = source.indexOf(quote, valueStart + 1);
    if (valueEnd === -1) {
      break;
    }
    const tagName = source.slice(valueStart + 1, valueEnd);
    if (tagName.includes('-')) {
      tags.add(tagName);
    }
    cursor = valueEnd + 1;
  }
  return tags;
}

function writeAuthoredComponentMarkers(
  srcDir: string,
  authoredTags: Set<string>,
  authoredEntrySource: string,
): void {
  const stack = [srcDir];
  while (stack.length > 0) {
    const dir = stack.pop();
    if (!dir) {
      continue;
    }
    const entries = readdirSync(dir, { withFileTypes: true });
    for (let i = 0; i < entries.length; i++) {
      const entry = entries[i];
      const path = resolve(dir, entry.name);
      if (entry.isDirectory()) {
        stack.push(path);
        continue;
      }
      if (!entry.isFile() || !entry.name.endsWith('.html')) {
        continue;
      }
      const tagName = entry.name.slice(0, -'.html'.length);
      if (!authoredTags.has(tagName)) {
        continue;
      }
      const tsPath = resolve(dir, `${tagName}.ts`);
      const jsPath = resolve(dir, `${tagName}.js`);
      if (!existsSync(tsPath) && !existsSync(jsPath)) {
        // Fixtures bundle one shared element.ts entry. Mirror that source beside
        // each authored template so build-time decorator projection sees the
        // same JavaScript-owned state as the browser bundle.
        writeFileSync(tsPath, authoredEntrySource, 'utf-8');
      }
    }
  }
}

function fixtureUsesImperativeCreateElement(
  fixturePath: string,
  authoredEntrySource: string,
): boolean {
  if (authoredEntrySource.includes('createElement(')) {
    return true;
  }
  const entries = readdirSync(fixturePath, { withFileTypes: true });
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    if (!entry.isFile() || !entry.name.endsWith('.spec.ts')) continue;
    const text = readFileSync(resolve(fixturePath, entry.name), 'utf-8');
    if (text.includes('createElement(')) {
      return true;
    }
  }
  return false;
}

/**
 * Build and render one fixture directory with optional `webui.config.json` overrides
 * (for example, to render the same templates across `dom` and `css` modes).
 */
export function renderFixtureVariant(options: {
  fixturePath: string;
  name: string;
  projectionManifest?: string;
  overrides?: FixtureConfigOverrides;
}): RenderedFixture | null {
  return renderOne(
    options.fixturePath,
    options.name,
    options.projectionManifest,
    options.overrides,
  );
}

/**
 * Discovers fixture directories that contain a `src/` subdirectory with an
 * `index.html` entry, builds their templates via the WebUI pipeline, and
 * renders each with its state.json data.
 *
 * Returns a Map from fixture name to rendered HTML string.
 */
export function renderFixtures({
  fixturesRoot,
  writeFiles = false,
  watchMode = false,
  projectionManifest,
}: RenderFixturesOptions): Map<string, RenderedFixture> {
  const results = new Map<string, RenderedFixture>();

  const dirs = readdirSync(fixturesRoot, { withFileTypes: true })
    .filter((e) => e.isDirectory() && e.name !== 'dist');

  for (const dir of dirs) {
    const fixturePath = resolve(fixturesRoot, dir.name);
    const fixture = renderOne(fixturePath, dir.name, projectionManifest);
    if (!fixture) continue;

    results.set(dir.name, fixture);

    if (writeFiles) {
      writeFileSync(resolve(fixturePath, 'fixture.html'), fixture.html, 'utf-8');
    }
  }

  if (watchMode) {
    for (const dir of dirs) {
      const srcDir = resolve(fixturesRoot, dir.name, 'src');
      if (!existsSync(srcDir)) continue;

      watch(srcDir, { recursive: true }, (_event, _filename) => {
        try {
          const fixturePath = resolve(fixturesRoot, dir.name);
          const fixture = renderOne(
            fixturePath,
            dir.name,
            projectionManifest,
          );
          if (fixture) {
            results.set(dir.name, fixture);
            console.log(`  [watch] re-rendered ${dir.name}`);
          }
        } catch (err) {
          console.error(`  [watch] error re-rendering ${dir.name}:`, err);
        }
      });
    }
  }

  return results;
}
