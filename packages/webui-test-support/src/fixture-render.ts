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
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
  watch,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, relative, resolve, sep } from 'node:path';
import {
  build,
  compileLocale,
  prepareBuild,
  type BuildOptions,
  type BuildResult,
  type I18nCatalogEntry,
  type PreparedBuild,
  type RequiredStyleCapability,
} from '@microsoft/webui/build.js';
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
  /** Compiled client i18n scope packs by scope id; serve under `_webui/i18n/<id>.json`. */
  i18nPacks?: ReadonlyMap<string, string>;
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
  locale?: string;
  scriptless?: boolean;
  componentAssetRoots?: string[];
}

interface FixtureI18nConfig {
  readonly locale: string;
  readonly catalog: Readonly<Record<string, I18nCatalogEntry>>;
}

export interface PreparedFixture {
  readonly name: string;
  readonly fixturePath: string;
  readonly state: string;
  readonly renderEntry: string;
  readonly scriptPath: string;
  readonly retainProtocol: boolean;
  readonly i18n?: FixtureI18nConfig;
  readonly prepared: PreparedBuild;
  readonly authoredSource: AuthoredSourceMirror | null;
}

export interface PrepareFixturesOptions {
  fixturesRoot: string;
  outDir: string;
  variants?: Readonly<Record<string, Readonly<Record<string, FixtureConfigOverrides>>>>;
}

export interface PreparedFixturesResult {
  readonly fixtures: Map<string, PreparedFixture>;
  readonly variants: Map<string, Map<string, PreparedFixture>>;
  readonly entries: Record<string, string>;
  cleanup(): void;
}

export interface FinishFixturesOptions {
  projectionManifest?: string;
  writeFiles?: boolean;
}

export interface FinishedFixturesResult {
  readonly fixtures: Map<string, RenderedFixture>;
  readonly variants: Map<string, Map<string, RenderedFixture>>;
}

const LICENSE_HEADER = '// Copyright (c) Microsoft Corporation.\n// Licensed under the MIT license.\n\n';

const STYLE_INSTALLER_BY_CAP: Record<RequiredStyleCapability, readonly [name: string, specifier: string]> = {
  'light-link': ['lightLinkStyles', '@microsoft/webui-framework/styles/light-link.js'],
  link: ['linkStyles', '@microsoft/webui-framework/styles/link.js'],
  style: ['inlineStyles', '@microsoft/webui-framework/styles/style.js'],
  module: ['moduleStyles', '@microsoft/webui-framework/styles/module.js'],
};

/** Write emitted split AOT client files into `targetDir`. */
export function writeAotClientFiles(targetDir: string, files: Readonly<Record<string, string>>): void {
  for (const [relPath, content] of Object.entries(files)) {
    const dest = resolve(targetDir, relPath);
    mkdirSync(dirname(dest), { recursive: true });
    writeFileSync(dest, content, 'utf-8');
  }
}

function toPosixRelative(fromDir: string, toFile: string): string {
  const rel = relative(fromDir, toFile).split(sep).join('/');
  return rel.startsWith('.') ? rel : `./${rel}`;
}

function buildI18nLoaderPrelude(fixtureName: string, locale: string): string[] {
  return [
    `import { configureI18n, prepareI18n } from '@microsoft/webui-framework/i18n.js';`,
    `const i18nScopes: readonly string[] =`,
    `  'i18nScopes' in entry && Array.isArray(entry.i18nScopes)`,
    `    ? (entry.i18nScopes as readonly string[])`,
    `    : [];`,
    `document.documentElement.dataset.i18nEntryScopes = JSON.stringify(i18nScopes);`,
    `configureI18n({`,
    `  locale: ${JSON.stringify(locale)},`,
    `  async load(id: string) {`,
    `    const response = await fetch(\`/${fixtureName}/_webui/i18n/\${encodeURIComponent(id)}.json\`);`,
    `    if (!response.ok) {`,
    `      throw new Error(\`Failed to load i18n scope \${id} (\${response.status})\`);`,
    `    }`,
    `    return response.json();`,
    `  },`,
    `});`,
    `if (i18nScopes.length > 0) {`,
    `  await prepareI18n(i18nScopes);`,
    `}`,
  ];
}

function buildStaticHostWrapper(
  stagingDir: string,
  jsClientEntry: string,
  prepared: PreparedBuild,
  i18n?: { fixtureName: string; locale: string },
): string {
  const caps = prepared.requiredCapabilities();
  const strategies = caps.styleStrategies?.length
    ? caps.styleStrategies
    : caps.styles
      ? [caps.styles]
      : [];
  const styleImports: string[] = [];
  const styleNames: string[] = [];
  for (const strategy of strategies) {
    const info = STYLE_INSTALLER_BY_CAP[strategy];
    if (!info || styleNames.includes(info[0])) continue;
    styleImports.push(`import { ${info[0]} } from '${info[1]}';`);
    styleNames.push(info[0]);
  }
  const stylesOpt = styleNames.length === 0
    ? ''
    : styleNames.length === 1
      ? `, styles: ${styleNames[0]}`
      : `, styles: [${styleNames.join(', ')}]`;
  const entrySpecifier = toPosixRelative(stagingDir, resolve(stagingDir, jsClientEntry));
  if (i18n) {
    return [
      LICENSE_HEADER + `import * as entry from ${JSON.stringify(entrySpecifier)};`,
      `import { startRuntime } from '@microsoft/webui-framework/runtime.js';`,
      `import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';`,
      ...styleImports,
      ...buildI18nLoaderPrelude(i18n.fixtureName, i18n.locale),
      '',
      `startRuntime({ client: entry.registerAotClient, staticHosts${stylesOpt} });`,
      '',
    ].join('\n');
  }
  return [
    LICENSE_HEADER + `import { registerAotClient } from ${JSON.stringify(entrySpecifier)};`,
    `import { startRuntime } from '@microsoft/webui-framework/runtime.js';`,
    `import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';`,
    ...styleImports,
    '',
    `startRuntime({ client: registerAotClient, staticHosts${stylesOpt} });`,
    '',
  ].join('\n');
}

function createFixtureBuildOptions(
  fixturePath: string,
  overrides?: FixtureConfigOverrides,
): {
  state: string;
  fixtureConfig: Record<string, unknown>;
  hasAuthoredEntry: boolean;
  authoredEntryPath: string;
  authoredSource: AuthoredSourceMirror | null;
  buildOptions: BuildOptions;
  renderEntry: string;
  scriptless: boolean;
  i18n?: FixtureI18nConfig;
} | null {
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

  const catalogFile = resolve(fixturePath, 'catalog.json');
  const locale = typeof fixtureConfig.locale === 'string' && fixtureConfig.locale.length > 0
    ? fixtureConfig.locale
    : 'en';
  const i18n: FixtureI18nConfig | undefined = existsSync(catalogFile)
    ? {
        locale,
        catalog: JSON.parse(readFileSync(catalogFile, 'utf-8')) as Readonly<Record<string, I18nCatalogEntry>>,
      }
    : undefined;
  const scriptless = fixtureConfig.scriptless === true;

  const authoredEntryPath = resolve(fixturePath, 'element.ts');
  const hasAuthoredEntry = !scriptless && existsSync(authoredEntryPath);
  const authoredEntrySource = hasAuthoredEntry
    ? readFileSync(authoredEntryPath, 'utf-8')
    : '';
  const authoredTags = hasAuthoredEntry
    ? collectDefinedTags(authoredEntrySource)
    : new Set<string>();
  const authoredSource = hasAuthoredEntry
    ? createAuthoredSourceMirror(srcDir, authoredTags, authoredEntrySource)
    : null;
  const buildOptions: BuildOptions = hasAuthoredEntry
    ? { appDir: authoredSource?.fixturePath ?? fixturePath, entry: 'src/index.html' }
    : { appDir: srcDir };
  if (!scriptless) buildOptions.plugin = 'webui';
  if (fixtureConfig.css === 'link' || fixtureConfig.css === 'style' || fixtureConfig.css === 'module') {
    buildOptions.css = fixtureConfig.css;
  }
  if (fixtureConfig.dom === 'shadow' || fixtureConfig.dom === 'light') {
    buildOptions.dom = fixtureConfig.dom;
  }
  if (typeof fixtureConfig.cssBundle === 'boolean') {
    buildOptions.cssBundle = fixtureConfig.cssBundle;
  }
  if (Array.isArray(fixtureConfig.componentAssetRoots)) {
    const roots = fixtureConfig.componentAssetRoots.filter(
      (tag): tag is string => typeof tag === 'string' && tag.length > 0,
    );
    if (roots.length > 0) {
      buildOptions.componentAssetRoots = roots;
    }
  }
  if (typeof fixtureConfig.keepClientTemplates === 'boolean') {
    buildOptions.keepClientTemplates = fixtureConfig.keepClientTemplates;
  } else if (!scriptless && fixtureUsesImperativeCreateElement(fixturePath, authoredEntrySource)) {
    // Synthetic Playwright CSR-parity fixtures imperatively call document.createElement()
    // on static SSR components; preserve their client HTML unless explicitly disabled.
    buildOptions.keepClientTemplates = true;
  }
  const renderEntry = hasAuthoredEntry ? 'src/index.html' : 'index.html';
  return {
    state,
    fixtureConfig,
    hasAuthoredEntry,
    authoredEntryPath,
    authoredSource,
    buildOptions,
    renderEntry,
    scriptless,
    i18n,
  };
}

function attachServerI18n(stateJson: string, serverPack: unknown): string {
  const parsed = JSON.parse(stateJson) as Record<string, unknown>;
  const existingWebui =
    parsed.$webui && typeof parsed.$webui === 'object' && !Array.isArray(parsed.$webui)
      ? (parsed.$webui as Record<string, unknown>)
      : {};
  return JSON.stringify({
    ...parsed,
    $webui: {
      ...existingWebui,
      i18n: serverPack,
    },
  });
}

function finalizeRenderedFixture(
  name: string,
  result: BuildResult,
  state: string,
  renderEntry: string,
  scriptPath: string,
  retainProtocol: boolean,
  i18n?: FixtureI18nConfig,
): RenderedFixture {
  if (!result.protocol || result.protocol.length === 0) {
    throw new Error(
      `[fixture-render] build() returned empty protocol for fixture "${name}".`,
    );
  }

  let serverPack: unknown;
  let i18nPacks: Map<string, string> | undefined;
  if (i18n) {
    if (!result.i18nManifest) {
      throw new Error(
        `[fixture-render] fixture "${name}" provides catalog.json, but build() returned no i18nManifest.`,
      );
    }
    const compiled = compileLocale(result.i18nManifest, i18n.locale, i18n.catalog);
    serverPack = compiled.server;
    const clientEntries = Object.entries(compiled.client);
    if (clientEntries.length > 0) {
      i18nPacks = new Map<string, string>();
      for (const [scopeId, pack] of clientEntries) {
        i18nPacks.set(scopeId, JSON.stringify(pack));
      }
    }
  }

  const prepareState = (rawState: string): string =>
    serverPack !== undefined ? attachServerI18n(rawState, serverPack) : rawState;

  const protocol = new Protocol(result.protocol, scriptPath ? { plugin: 'webui' } : undefined);
  const scriptTag = scriptPath ? `<script type="module" src="${scriptPath}"></script>` : '';
  const inject = (source: string): string => {
    if (!scriptTag) return source;
    const bodyEnd = source.lastIndexOf('</body>');
    return bodyEnd === -1
      ? source + scriptTag
      : source.slice(0, bodyEnd) + scriptTag + source.slice(bodyEnd);
  };
  const html = inject(protocol.render(prepareState(state), { entry: renderEntry }).toString('utf8'));
  const rerender = retainProtocol
    ? (nextState: string): string =>
      inject(protocol.render(prepareState(nextState), { entry: renderEntry }).toString('utf8'))
    : undefined;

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
  if (i18nPacks) rendered.i18nPacks = i18nPacks;
  return rendered;
}

function prepareOne(
  fixturePath: string,
  name: string,
  stagingKey: string,
  entryNameBase: string,
  outDir: string,
  overrides?: FixtureConfigOverrides,
): { prepared: PreparedFixture; entries: Record<string, string> } | null {
  const setup = createFixtureBuildOptions(fixturePath, overrides);
  if (!setup) return null;

  let prepared: PreparedBuild;
  try {
    prepared = prepareBuild(setup.buildOptions);
  } catch (error) {
    if (setup.authoredSource) {
      rmSync(setup.authoredSource.rootPath, { recursive: true, force: true });
    }
    throw error;
  }

  if (setup.scriptless) {
    return {
      prepared: {
        name,
        fixturePath,
        state: setup.state,
        renderEntry: setup.renderEntry,
        scriptPath: '',
        retainProtocol: setup.fixtureConfig.retainProtocol === true,
        i18n: setup.i18n,
        prepared,
        authoredSource: setup.authoredSource,
      },
      entries: {},
    };
  }

  if (!prepared.jsClientFiles || !prepared.jsClientEntry) {
    if (setup.authoredSource) {
      rmSync(setup.authoredSource.rootPath, { recursive: true, force: true });
    }
    throw new Error(`[fixture-render] prepareBuild() emitted no AOT client modules for fixture "${name}".`);
  }

  const stagingDir = resolve(outDir, '_aot', stagingKey);
  mkdirSync(stagingDir, { recursive: true });
  writeAotClientFiles(stagingDir, prepared.jsClientFiles);

  const entries: Record<string, string> = {};
  let entryKey: string;
  if (setup.hasAuthoredEntry) {
    const aotEntrySpec = toPosixRelative(stagingDir, resolve(stagingDir, prepared.jsClientEntry));
    const registerFile = resolve(stagingDir, 'register.ts');
    const elementSpec = toPosixRelative(stagingDir, setup.authoredEntryPath);
    const entryFile = resolve(stagingDir, 'entry.ts');
    if (setup.i18n) {
      writeFileSync(
        registerFile,
        [
          LICENSE_HEADER + `import * as entry from ${JSON.stringify(aotEntrySpec)};`,
          ...buildI18nLoaderPrelude(name, setup.i18n.locale),
          `entry.registerAotClient();`,
          '',
        ].join('\n'),
        'utf-8',
      );
      writeFileSync(
        entryFile,
        `${LICENSE_HEADER}import './register.ts';\nawait import(${JSON.stringify(elementSpec)});\n`,
        'utf-8',
      );
    } else {
      writeFileSync(
        registerFile,
        `${LICENSE_HEADER}import { registerAotClient } from ${JSON.stringify(aotEntrySpec)};\nregisterAotClient();\n`,
        'utf-8',
      );
      writeFileSync(
        entryFile,
        `${LICENSE_HEADER}import './register.ts';\nimport ${JSON.stringify(elementSpec)};\n`,
        'utf-8',
      );
    }
    entryKey = `${entryNameBase}/element`;
    entries[entryKey] = entryFile;
  } else {
    const entryFile = resolve(stagingDir, 'static-host.ts');
    writeFileSync(
      entryFile,
      buildStaticHostWrapper(
        stagingDir,
        prepared.jsClientEntry,
        prepared,
        setup.i18n ? { fixtureName: name, locale: setup.i18n.locale } : undefined,
      ),
      'utf-8',
    );
    entryKey = `${entryNameBase}/static-host`;
    entries[entryKey] = entryFile;
  }

  for (const tag of setup.buildOptions.componentAssetRoots ?? []) {
    const relPath = `aot/components/${tag}.client.mjs`;
    if (relPath in prepared.jsClientFiles) {
      entries[`${entryNameBase}/components/${tag}`] = resolve(stagingDir, relPath);
    }
  }

  return {
    prepared: {
      name,
      fixturePath,
      state: setup.state,
      renderEntry: setup.renderEntry,
      scriptPath: `/dist/${entryKey}.js`,
      retainProtocol: setup.fixtureConfig.retainProtocol === true,
      i18n: setup.i18n,
      prepared,
      authoredSource: setup.authoredSource,
    },
    entries,
  };
}

/**
 * Phase 1 of the AOT fixture pipeline: prepare every `src/` fixture (and any
 * configured variants), write its split `aot/*.client.mjs` modules under
 * `<outDir>/_aot/<fixture>/`, and emit thin wrapper entries ready for esbuild.
 */
export function prepareFixtures({
  fixturesRoot,
  outDir,
  variants = {},
}: PrepareFixturesOptions): PreparedFixturesResult {
  const fixtures = new Map<string, PreparedFixture>();
  const variantMap = new Map<string, Map<string, PreparedFixture>>();
  const entries: Record<string, string> = {};
  const mirrors: AuthoredSourceMirror[] = [];

  const cleanup = (): void => {
    for (const mirror of mirrors.splice(0)) {
      rmSync(mirror.rootPath, { recursive: true, force: true });
    }
  };

  try {
    const dirs = readdirSync(fixturesRoot, { withFileTypes: true })
      .filter((e) => e.isDirectory() && e.name !== 'dist');

    for (const dir of dirs) {
      const fixturePath = resolve(fixturesRoot, dir.name);
      const item = prepareOne(fixturePath, dir.name, dir.name, dir.name, outDir);
      if (!item) continue;
      if (item.prepared.authoredSource) mirrors.push(item.prepared.authoredSource);
      fixtures.set(dir.name, item.prepared);
      Object.assign(entries, item.entries);

      const fixtureVariants = variants[dir.name];
      if (fixtureVariants) {
        const renderedVariants = new Map<string, PreparedFixture>();
        for (const [variantKey, overrides] of Object.entries(fixtureVariants)) {
          const variantItem = prepareOne(
            fixturePath,
            dir.name,
            `${dir.name}--${variantKey}`,
            `${dir.name}/${variantKey}`,
            outDir,
            overrides,
          );
          if (!variantItem) continue;
          if (variantItem.prepared.authoredSource) mirrors.push(variantItem.prepared.authoredSource);
          renderedVariants.set(variantKey, variantItem.prepared);
          Object.assign(entries, variantItem.entries);
        }
        variantMap.set(dir.name, renderedVariants);
      }
    }
  } catch (error) {
    cleanup();
    throw error;
  }

  return { fixtures, variants: variantMap, entries, cleanup };
}

/**
 * Phase 2 of the AOT fixture pipeline: finish every prepared protocol with the
 * bundler's exact projection manifest and render its SSR HTML.
 */
export function finishFixtures(
  prepared: PreparedFixturesResult,
  { projectionManifest, writeFiles = false }: FinishFixturesOptions = {},
): FinishedFixturesResult {
  const fixtures = new Map<string, RenderedFixture>();
  const variants = new Map<string, Map<string, RenderedFixture>>();
  const finishOptions = projectionManifest ? { projectionManifests: [projectionManifest] } : undefined;

  try {
    for (const [name, item] of prepared.fixtures) {
      const result = item.prepared.finish(item.scriptPath ? finishOptions : undefined);
      const rendered = finalizeRenderedFixture(
        item.name,
        result,
        item.state,
        item.renderEntry,
        item.scriptPath,
        item.retainProtocol,
        item.i18n,
      );
      fixtures.set(name, rendered);
      if (writeFiles) {
        writeFileSync(resolve(item.fixturePath, 'fixture.html'), rendered.html, 'utf-8');
      }
    }

    for (const [name, variantItems] of prepared.variants) {
      const renderedVariants = new Map<string, RenderedFixture>();
      for (const [variantKey, item] of variantItems) {
        const result = item.prepared.finish(item.scriptPath ? finishOptions : undefined);
        renderedVariants.set(
          variantKey,
          finalizeRenderedFixture(
            item.name,
            result,
            item.state,
            item.renderEntry,
            item.scriptPath,
            item.retainProtocol,
            item.i18n,
          ),
        );
      }
      variants.set(name, renderedVariants);
    }
  } finally {
    prepared.cleanup();
  }

  return { fixtures, variants };
}

/** Build and render a single fixture from its src/ directory. */
function renderOne(
  fixturePath: string,
  name: string,
  projectionManifest?: string,
  overrides?: FixtureConfigOverrides,
): RenderedFixture | null {
  const setup = createFixtureBuildOptions(fixturePath, overrides);
  if (!setup) return null;
  if (projectionManifest && !setup.scriptless) {
    setup.buildOptions.projectionManifests = [projectionManifest];
  }

  const result = (() => {
    try {
      return build(setup.buildOptions);
    } finally {
      if (setup.authoredSource) {
        rmSync(setup.authoredSource.rootPath, { recursive: true, force: true });
      }
    }
  })();

  const scriptPath = setup.scriptless
    ? ''
    : setup.hasAuthoredEntry
      ? `/dist/${name}/element.js`
      : `/dist/${name}/static-host.js`;

  return finalizeRenderedFixture(
    name,
    result,
    setup.state,
    setup.renderEntry,
    scriptPath,
    setup.fixtureConfig.retainProtocol === true,
    setup.i18n,
  );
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
