// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { build } from 'esbuild';
import { gzipSync } from 'node:zlib';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { TemplateMeta } from '../../../../../packages/webui-framework/src/template-types.js';

const here = dirname(fileURLToPath(import.meta.url));
const FRAMEWORK_SRC = process.env.WEBUI_LAZY_HYDRATION_FRAMEWORK_SRC
  ? resolve(process.env.WEBUI_LAZY_HYDRATION_FRAMEWORK_SRC)
  : resolve(
    here,
    '..',
    '..',
    '..',
    '..',
    '..',
    'packages',
    'webui-framework',
    'src',
  );

export const TODO_TAG = 'bench-todo-item';
export const ITEM_COUNTS = [10, 100, 1_000] as const;

/**
 * Which bundle to produce. Coordinator inclusion is a build-time (static
 * import) decision, not a runtime flag: the `lazy-hydrate` and `lazy-render` bundles
 * import the optional `lazy-hydration-entry.ts`; the `eager` bundle never
 * references it. Compiler metadata in the page selects the runtime policy.
 */
export type LazyBenchMode = 'eager' | 'lazy-hydrate' | 'lazy-render';

const TODO_TEMPLATE: TemplateMeta = {
  v: 8,
  h: '<article><input type="checkbox"><span></span><small></small><strong></strong><time></time><button type="button">Toggle</button><button type="button">Delete</button></article>',
  l: [3, 15, 1, 1, 1, 1, 1, 1, 1],
  tr: ['title', 'description', 'priority', 'due'],
  tx: [
    [[3, 0], [0]],
    [[4, 0], [1]],
    [[5, 0], [2]],
    [[6, 0], [3]],
  ],
  dp: { title: [0], description: [1], priority: [2], due: [3] },
  p: ['title', 'description', 'priority', 'due'],
  eg: [
    ['click', [
      ['toggle', [], 7],
      ['remove', [], 8],
    ]],
  ],
};

function entrySource(mode: LazyBenchMode): string {
  const optionalImport = mode === 'eager'
    ? ''
    : "import './lazy-hydration-entry.js';\n";
  const wp = mode === 'eager' ? 0 : mode === 'lazy-hydrate' ? 1 : 2;
  return `
${optionalImport}import { startRuntime } from './runtime.js';
import { WebUIElement } from './index.js';
import { _el, _ft, _hs, _pt, _r, _reg, _s, _vw } from './aot-runtime.js';

const _hTodo = { h: '<article><input type="checkbox"><span></span><small></small><strong></strong><time></time><button type="button">Toggle</button><button type="button">Delete</button></article>' };
function _pTodo(h, v, s, k, rk) {
  if (k === void 0) {
    _pTodo(h, v, s, 'title', rk);
    _pTodo(h, v, s, 'description', rk);
    _pTodo(h, v, s, 'priority', rk);
    _pTodo(h, v, s, 'due', rk);
    return;
  }
  switch (k) {
    case 'title': if (!rk || _hs(h, s, 'title')) _pt(v.t[0], _s(h.$ts ? _r(h, 'title') : h.title)); break;
    case 'description': if (!rk || _hs(h, s, 'description')) _pt(v.t[1], _s(h.$ts ? _r(h, 'description') : h.description)); break;
    case 'priority': if (!rk || _hs(h, s, 'priority')) _pt(v.t[2], _s(h.$ts ? _r(h, 'priority') : h.priority)); break;
    case 'due': if (!rk || _hs(h, s, 'due')) _pt(v.t[3], _s(h.$ts ? _r(h, 'due') : h.due)); break;
  }
}
const _todoSpec = {
  r: {
    h: _hTodo,
    m: 0,
    y(h, rt, s) {
      const v = _vw(rt, s, void 0, 4, 0, 0, _pTodo);
      const art = rt.firstElementChild;
      const children = art ? art.children : [];
      if (children[1]) v.t[0] = _ft(children[1]);
      if (children[2]) v.t[1] = _ft(children[2]);
      if (children[3]) v.t[2] = _ft(children[3]);
      if (children[4]) v.t[3] = _ft(children[4]);
      if (children[5]) _el(h, v, children[5], 'click', 'toggle', 0, s);
      if (children[6]) _el(h, v, children[6], 'click', 'remove', 0, s);
      return v;
    },
    p: _pTodo,
  },
  tr: ['title', 'description', 'priority', 'due'],
  dk: ['title', 'description', 'priority', 'due'],
  ${wp ? `wp: ${wp},` : ''}
  bs: [_hTodo],
};
function registerAotClient() {
  _reg({ '${TODO_TAG}': _todoSpec });
}
startRuntime({ client: registerAotClient });

function noteHydration(el, started) {
  const win = window;
  win.__benchHydrationCpu = (win.__benchHydrationCpu || 0) + performance.now() - started;
  if (!el.__benchCounted && el.$hydrated === true) {
    el.__benchCounted = true;
    win.__benchHydratedCount = (win.__benchHydratedCount || 0) + 1;
    win.__benchListenerCount =
      (win.__benchListenerCount || 0) + (el.$root?.cleanups?.length || 0);
  }
  const memory = performance.memory;
  if (memory && (!win.__benchPeakHeap || memory.usedJSHeapSize > win.__benchPeakHeap)) {
    win.__benchPeakHeap = memory.usedJSHeapSize;
  }
}

class BenchTodoItem extends WebUIElement {
  connectedCallback() {
    const started = performance.now();
    super.connectedCallback();
    noteHydration(this, started);
  }

  $activateDeferredSSR(state) {
    const started = performance.now();
    super.$activateDeferredSSR(state);
    noteHydration(this, started);
  }

  toggle() {
    window.__benchInteractionCount = (window.__benchInteractionCount || 0) + 1;
    window.__benchToggleCount = (window.__benchToggleCount || 0) + 1;
  }

  remove() {
    window.__benchInteractionCount = (window.__benchInteractionCount || 0) + 1;
    window.__benchRemoveCount = (window.__benchRemoveCount || 0) + 1;
  }
}

window.__defineBenchTodo = function defineBenchTodo() {
  if (customElements.get('${TODO_TAG}')) return;
  BenchTodoItem.define('${TODO_TAG}');
};
`;
}

export interface LazyFixture {
  readonly mode: LazyBenchMode;
  readonly code: string;
  readonly minifiedBytes: number;
  readonly gzipBytes: number;
  /**
   * Input file paths (relative to the framework `src/` dir) esbuild reached
   * while bundling this fixture. Used to assert the eager bundle's module
   * graph never includes the coordinator, rather than inferring that from
   * byte size alone.
   */
  readonly inputs: readonly string[];
}

export async function buildLazyFixture(mode: LazyBenchMode): Promise<LazyFixture> {
  const result = await build({
    stdin: {
      contents: entrySource(mode),
      resolveDir: FRAMEWORK_SRC,
      loader: 'ts',
      sourcefile: 'lazy-hydration-fixture.ts',
    },
    bundle: true,
    write: false,
    minify: true,
    format: 'iife',
    platform: 'browser',
    target: 'es2022',
    define: { __WEBUI_DEV__: 'false' },
    supported: { 'import-attributes': true },
    legalComments: 'none',
    metafile: true,
  });
  const code = result.outputFiles[0].text;
  return {
    mode,
    code,
    minifiedBytes: Buffer.byteLength(code, 'utf-8'),
    gzipBytes: gzipSync(Buffer.from(code, 'utf-8')).length,
    inputs: Object.keys(result.metafile.inputs),
  };
}

export function lazyBaseHtml(mode: LazyBenchMode): string {
  const template = mode === 'eager'
    ? TODO_TEMPLATE
    : { ...TODO_TEMPLATE, wp: mode === 'lazy-hydrate' ? 1 : 2 };
  const bootstrap = {
    templates: { [TODO_TAG]: template },
    state: {
      title: 'Todo',
      description: 'A representative task with several bound fields',
      priority: 'high',
      due: '2030-01-01',
    },
  };
  const renderPolicy = mode === 'lazy-render'
    ? `${TODO_TAG}:not([w-render="eager"]){content-visibility:auto;`
      + 'contain-intrinsic-block-size:auto 72px}'
    : '';
  return '<!doctype html><html><head><meta charset="utf-8">'
    + '<style>body{margin:0}bench-todo-item{display:block;height:72px}'
    + 'article{box-sizing:border-box;height:68px;padding:8px;border-bottom:1px solid #ccc}'
    + `span,small,strong,time{display:inline-block;margin-inline:8px}${renderPolicy}</style>`
    + '</head><body>'
    + `<script id="webui-data" type="application/json">${JSON.stringify(bootstrap)}</script>`
    + '</body></html>';
}

export function todoRootsHtml(count: number): string {
  let html = '';
  for (let i = 0; i < count; i++) {
    html += `<${TODO_TAG} data-index="${i}"><article><input type="checkbox">`
      + `<span>Todo ${i}</span><small>Description ${i}</small><strong>high</strong>`
      + `<time>2030-01-01</time><button type="button">Toggle</button>`
      + `<button type="button">Delete</button></article></${TODO_TAG}>`;
  }
  return html;
}
