// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Real-Chromium parity & adversarial test suite for Build-time AOT Client JS
 * Codegen (`emitJsClient` / promoted `@microsoft/webui-framework`).
 *
 * Compiles real WebUI apps with `@microsoft/webui`, renders SSR HTML, bundles
 * the split AOT client modules (`aot/entry.client.mjs` + `@microsoft/webui-framework`),
 * runs interaction scripts in headless Chromium (including strict CSP + Trusted
 * Types and CDP WeakRef leak checks), and asserts exact DOM and behavioral
 * parity with SSR.
 */

import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import { dirname, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  CHROMIUM_BENCH_ARGS,
  bundleBrowserEntry,
  loadChromium,
  loadEsbuild,
  loadWorkspaceWebui,
} from "../benchmarks/lib/index.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const pkgRoot = resolve(here, "..");
const frameworkIndexPath = resolve(pkgRoot, "src", "index.ts");
const runtimeEntryPath = resolve(pkgRoot, "src", "runtime.ts");
const aotRuntimePath = resolve(pkgRoot, "src", "aot-runtime.ts");
const staticHostsPath = resolve(pkgRoot, "src", "static-hosts.ts");
const renderCompletionPath = resolve(pkgRoot, "src", "render-completion-entry.ts");
const formPath = resolve(pkgRoot, "src", "form.ts");
const virtualPath = resolve(pkgRoot, "src", "virtual.ts");
const lazyHydrationPath = resolve(pkgRoot, "src", "lazy-hydration-entry.ts");
const streamingModePath = resolve(pkgRoot, "src", "streaming-mode.ts");

function createAotAliasPlugin() {
  return {
    name: "webui-aot-test-alias",
    setup(build) {
      build.onResolve(
        { filter: /^@microsoft\/webui-framework$/ },
        () => ({ path: frameworkIndexPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/runtime\.js$/ },
        () => ({ path: runtimeEntryPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/aot-runtime\.js$/ },
        () => ({ path: aotRuntimePath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/static-hosts\.js$/ },
        () => ({ path: staticHostsPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/render-completion\.js$/ },
        () => ({ path: renderCompletionPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/form\.js$/ },
        () => ({ path: formPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/virtual\.js$/ },
        () => ({ path: virtualPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/lazy-hydration\.js$/ },
        () => ({ path: lazyHydrationPath }),
      );
      build.onResolve(
        { filter: /^@microsoft\/webui-framework\/streaming-mode\.js$/ },
        () => ({ path: streamingModePath }),
      );
    },
  };
}

async function startFixtureServer(files, headers = {}) {
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url, "http://127.0.0.1").pathname;
    const entry = files.get(pathname);
    if (!entry) {
      res.writeHead(404);
      res.end("Not found");
      return;
    }
    res.writeHead(200, {
      "Content-Type": entry.type,
      "Cache-Control": "no-store",
      ...headers,
    });
    res.end(entry.body);
  });
  await new Promise((resolveListen) => server.listen(0, "127.0.0.1", resolveListen));
  const { port } = server.address();
  return {
    url: `http://127.0.0.1:${port}`,
    close: () => new Promise((r) => server.close(r)),
  };
}

/**
 * Compile one WebUI app into its AOT client bundle + SSR HTML.
 */
async function compileAotApp({
  files,
  initialState,
  componentImports,
  css = "style",
  dom = "light",
  stylesImport = null,
  keepClientTemplates = false,
  staticHosts = false,
}) {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-parity-"));
  const srcDir = resolve(tmp, "src");
  await mkdir(srcDir, { recursive: true });

  for (const [rel, content] of Object.entries(files)) {
    const full = resolve(srcDir, rel);
    await mkdir(dirname(full), { recursive: true });
    await writeFile(full, content, "utf8");
  }

  const built = buildWebuiProtocol({
    appDir: srcDir,
    entry: "index.html",
    css,
    dom,
    plugin: "webui",
    keepClientTemplates,
  });
  assert.ok(built.jsClientFiles, "expected split jsClientFiles output");
  assert.ok(built.jsClientEntry, "expected jsClientEntry path");
  for (const [relPath, content] of Object.entries(built.jsClientFiles)) {
    assert.ok(!content.includes("eval("), `AOT file ${relPath} must not contain eval(`);
    assert.ok(!content.includes("new Function"), `AOT file ${relPath} must not contain new Function`);
    const dest = resolve(tmp, relPath);
    await mkdir(dirname(dest), { recursive: true });
    await writeFile(dest, content, "utf8");
  }
  const clientModPath = resolve(tmp, built.jsClientEntry);

  const protocol = new Protocol(built.protocol, { plugin: "webui" });
  const ssrHtml = protocol.render(initialState, { requestPath: "/" }).toString("utf8");

  const styleLine = stylesImport
    ? `import { ${stylesImport.name} } from "${stylesImport.specifier}";`
    : "";
  const styleOpt = stylesImport ? `, styles: ${stylesImport.name}` : "";
  const staticLine = staticHosts
    ? `import { staticHosts } from "@microsoft/webui-framework/static-hosts.js";`
    : "";
  const staticOpt = staticHosts ? `, staticHosts` : "";
  const compLines = componentImports
    .map((rel) => `import ${JSON.stringify(resolve(srcDir, rel))};`)
    .join("\n");

  const aotBundle = await bundleBrowserEntry({
    stdin: {
      contents: [
        `import { startRuntime, getSSRState, retainSSRState } from "@microsoft/webui-framework/runtime.js";`,
        `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
        staticLine,
        `import { registerAotClient } from ${JSON.stringify(clientModPath)};`,
        styleLine,
        compLines,
        `(window as Record<string, unknown>).__AOT_API__ = { getSSRState, retainSSRState };`,
        `startRuntime({ client: registerAotClient, renderCompletion${styleOpt}${staticOpt} });`,
      ].join("\n"),
      resolveDir: srcDir,
      sourcefile: "entry-aot.ts",
      loader: "ts",
    },
    plugins: [createAotAliasPlugin()],
    useWorkspaceSrc: true,
    minify: true,
  });

  return {
    tmp,
    ssrHtml,
    aotJs: aotBundle.outputText,
    jsClientFiles: built.jsClientFiles,
    cleanup: () => rm(tmp, { force: true, recursive: true }),
  };
}

/** Normalize dynamic comment anchors so structural HTML comparison checks rendered elements/text/attrs. */
function normalizeDomScript() {
  return `
    window.__snap = (el) => {
      const root = el.shadowRoot || el;
      const walk = (node) => {
        if (node.nodeType === 3) return node.data;
        if (node.nodeType === 8) return '';
        if (node.nodeType === 1) {
          const e = node;
          if (e.localName === 'style' && e.hasAttribute('data-webui-resource')) return '';
          const attrs = [...e.attributes]
            .map((a) => a.name + '=' + JSON.stringify(a.value))
            .sort()
            .join(' ');
          const extra = [];
          if ('value' in e && (e.localName === 'input' || e.localName === 'textarea' || e.localName === 'select')) {
            extra.push('[val=' + JSON.stringify(e.value) + ']');
          }
          if (e.localName === 'input' && (e.type === 'checkbox' || e.type === 'radio')) {
            extra.push('[chk=' + e.checked + ']');
          }
          const inner = [...e.childNodes].map(walk).join('');
          const shadow = e.shadowRoot ? '<#shadow>' + [...e.shadowRoot.childNodes].map(walk).join('') + '</#shadow>' : '';
          return '<' + e.localName + (attrs ? ' ' + attrs : '') + extra.join('') + '>' + shadow + inner + '</' + e.localName + '>';
        }
        return '';
      };
      return [...root.childNodes].map(walk).join('').replace(/\\s+/g, ' ').trim();
    };
  `;
}

test("SSR-vs-client DOM parity: SSR hydration, client mount, keyed <for>, <if>, forms, events, refs, Shadow/Light DOM, adversarial edge cases", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    keepClientTemplates: true,
    stylesImport: { name: "inlineStyles", specifier: "@microsoft/webui-framework/styles/style.js" },
    initialState: {
      title: "Hello",
      showDetails: true,
      note: "initial",
      draft: "ssr-draft",
      done: true,
      richHtml: "<em>bold</em>",
      rows: [
        { id: 1, label: "Alpha", selected: false },
        { id: 2, label: "Beta", selected: true },
        { id: 3, label: "Gamma", selected: false },
      ],
      tree: [
        { id: 10, leaf: false, children: [{ id: 11, leaf: true, children: [] }] },
      ],
      childData: { count: 7, tag: "from-parent" },
      strItem: "🚀ab",
      deepObj: "alice",
      leafRows: [
        { id: 1, label: "Euro" },
        { id: 2, label: "Yen" },
      ],
    },
    componentImports: ["shadow-child/shadow-child.ts", "parity-app/parity-app.ts"],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><parity-app></parity-app><script type="module" src="/app.js"></script></body></html>`,
      "shadow-child/shadow-child.html": `<template shadowrootmode="open" shadowrootdelegatesfocus>
        <div class="child-box" data-tag="{{payload.tag}}">{{payload.count}}:{{extra}}</div>
      </template>`,
      "shadow-child/shadow-child.css": `.child-box { color: rgb(1, 2, 3); }`,
      "shadow-child/shadow-child.ts": `
        import { WebUIElement, observable, attr } from "@microsoft/webui-framework";
        export class ShadowChild extends WebUIElement {
          @observable payload: { count?: number; tag?: string } = {};
          @attr extra = "def";
          changes: Array<[unknown, unknown]> = [];
          payloadChanged(oldVal: unknown, newVal: unknown) { this.changes.push([oldVal, newVal]); }
        }
        ShadowChild.define("shadow-child");
      `,
      "parity-app/parity-app.html": `<template @custom-ping="onRootPing($event)">
        <h1 w-ref={headingEl}>{{title}} ({{computedBanner}})</h1>
        <span data-utf8-len>{{strItem.length}}</span>
        <span data-deep-len>{{deepObj.name.length}}</span>
        <input data-text-input :value="{{draft}}" @input.passive="onInput($event)" />
        <input data-check-input type="checkbox" :checked="{{done}}" />
        <div data-raw>{{{richHtml}}}</div>
        <if condition="showDetails && note != ''">
          <p data-detail w-ref={detailEl}>Detail: {{note}}</p>
        </if>
        <if condition="showDetails">
          <span data-live-note>{{note}}</span>
        </if>
        <ul data-list>
          <li class="static-head">Header</li>
          <for each="row in rows" key="{{row.id}}">
            <li data-id="{{row.id}}" ?data-sel="{{row.selected}}">
              <span class="lbl">{{row.label}}</span>
              <button class="act" @click.capture="onRowClick(row.id, 'btn', 42, true, null, $event)">Go</button>
            </li>
          </for>
        </ul>
        <ul data-leaf-list>
          <li class="leaf-head">Prices</li>
          <for each="lr in leafRows" key="{{lr.id}}">
            <li data-lid="{{lr.id}}">{{lr.label}}<span class="cur">€ — 日本語</span></li>
          </for>
        </ul>
        <div data-tree>
          <for id="rec-tree" each="n in tree">
            <div class="tnode" data-nid="{{n.id}}">
              <if condition="n.leaf"><span class="leaf">LEAF</span></if>
              <for id="rec-tree" each="n in n.children" />
            </div>
          </for>
        </div>
        <shadow-child :payload="{{childData}}" extra="wired"></shadow-child>
      </template>`,
      "parity-app/parity-app.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class ParityApp extends WebUIElement {
          @observable title = "Hello";
          @observable showDetails = true;
          @observable note = "initial";
          @observable draft = "ssr-draft";
          @observable done = true;
          @observable richHtml = "<em>bold</em>";
          @observable rows: Array<Record<string, unknown>> = [];
          @observable tree: Array<Record<string, unknown>> = [];
          @observable childData: Record<string, unknown> = {};
          @observable strItem = "";
          @observable deepObj: unknown = "";
          @observable leafRows: Array<{ id: number; label: string }> = [];
          headingEl?: HTMLElement;
          detailEl?: HTMLElement;
          events: unknown[] = [];
          hydratedCount = 0;

          get computedBanner(): string {
            return this.title.toUpperCase() + ":" + this.rows.length;
          }

          protected override hydratedCallback(): void {
            this.hydratedCount++;
            (window as Record<string, unknown>).__APP__ = this;
          }
          onInput(ev: Event) {
            this.events.push(["input", (ev.target as HTMLInputElement).value]);
          }
          onRowClick(id: unknown, tag: unknown, num: unknown, flag: unknown, nul: unknown, ev: Event) {
            this.events.push(["click", id, tag, num, flag, nul, ev.type]);
          }
          onRootPing(ev: CustomEvent) {
            this.events.push(["root-ping", ev.detail]);
          }
        }
        ParityApp.define("parity-app");
      `,
    },
  });

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });

  const runScenario = async (mode, jsBody) => {
    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: jsBody }],
    ]));
    const context = await browser.newContext();
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => Boolean(window.__APP__));
      await page.addScriptTag({ content: normalizeDomScript() });

      const result = await page.evaluate(async () => {
        const app = window.__APP__;
        const out = {};
        out.hydratedFromSSR = app.$hydratedFromSSR;
        out.hydratedCount = app.hydratedCount;
        out.headingRefTag = app.headingEl?.localName;
        out.detailRefTag = app.detailEl?.localName;
        out.initialSnap = window.__snap(app);

        // Verify SSR in-place adoption (first dynamic <li> stays same DOM node after update!)
        const firstLiBefore = app.querySelector("ul[data-list] li[data-id]");
        const secondLiBefore = app.querySelectorAll("ul[data-list] li[data-id]")[1];

        // 1. Update text + computed wildcard getter + emoji UTF-8 .length + lone UTF-16 surrogate
        app.title = "Updated\uD800";
        app.strItem = "🚀🌍"; // 8 UTF-8 bytes
        app.leafRows = [{ id: 2, label: "YenUpdated" }, { id: 3, label: "Pound" }];
        await app.$whenRendered();
        out.afterTextSnap = window.__snap(app);
        out.utf8Len = app.querySelector("[data-utf8-len]")?.textContent;
        out.deepLen = app.querySelector("[data-deep-len]")?.textContent;
        out.leafHeadFirst = app.querySelector("ul[data-leaf-list] li")?.className === "leaf-head";

        // 2. Keyed swap with focus preservation + class instance + cross-realm object + missing/null fields
        class RowItem {
          constructor(id, label, selected) { this._id = id; this._label = label; this.selected = selected; }
          get id() { return this._id; }
          get label() { return this._label; }
        }
        const iframe = document.createElement("iframe");
        document.body.appendChild(iframe);
        const crossObj = iframe.contentWindow.Object.assign(
          new iframe.contentWindow.Object(),
          { id: 2, label: "CrossRealmBeta", selected: [] }, // empty [] is falsy in WebUI!
        );
        const btnToFocus = secondLiBefore.querySelector("button");
        btnToFocus.focus();
        app.rows = [
          { id: 3, label: "Gamma", selected: { nonEmpty: 1 } }, // non-empty {} is truthy!
          crossObj,
          new RowItem(1, "ClassAlpha", {}), // empty {} is falsy!
        ];
        await app.$whenRendered();
        out.swapSameNode = app.querySelectorAll("ul[data-list] li[data-id]")[2] === firstLiBefore
          && app.querySelectorAll("ul[data-list] li[data-id]")[1] === secondLiBefore;
        out.staticHeadFirst = app.querySelector("ul[data-list] li")?.className === "static-head";
        out.focusPreserved = document.activeElement === btnToFocus;
        out.afterSwapSnap = window.__snap(app);
        iframe.remove();

        // 3. Events (direct capture + root event + passive input)
        app.querySelector("ul[data-list] li button").click();
        app.dispatchEvent(new CustomEvent("custom-ping", { detail: "pong", bubbles: true }));
        const inp = app.querySelector("[data-text-input]");
        inp.value = "typed";
        inp.dispatchEvent(new Event("input", { bubbles: true }));

        // 4. Duplicate & numeric-vs-string key adversarial fallback
        app.rows = [
          { id: 1, label: "Num1", selected: false },
          { id: "1", label: "Str1", selected: true },
          { id: 1, label: "Dup1", selected: false }, // duplicate -> positional fallback
        ];
        await app.$whenRendered();
        out.afterDupKeySnap = window.__snap(app);

        // 5. Missing/nullish row fields & primitive item in <for>
        app.rows = [
          { id: 10, label: null, selected: undefined },
          { id: 11 },
        ];
        await app.$whenRendered();
        out.afterNullishSnap = window.__snap(app);

        // 6. <if> live inner-text update WITHOUT toggling condition, then toggle off (clears w-ref!) and back on
        app.note = "live-without-toggle";
        await app.$whenRendered();
        out.noteWithoutToggle = app.querySelector("[data-live-note]")?.textContent;
        app.showDetails = false;
        await app.$whenRendered();
        out.detailRefAfterHide = app.detailEl === undefined;
        out.afterHideSnap = window.__snap(app);
        app.note = "reopened";
        app.showDetails = true;
        await app.$whenRendered();
        out.detailRefAfterShow = app.detailEl?.localName;
        out.afterReopenSnap = window.__snap(app);

        // 7. Form controls, raw HTML, complex :prop to Shadow DOM child + CSS style check
        app.draft = "next-draft";
        app.done = false;
        app.richHtml = "<strong>new</strong><span>html</span>";
        app.childData = { count: 99, tag: "updated" };
        app.tree = [{ id: 20, leaf: false, children: [{ id: 21, leaf: false, children: [{ id: 22, leaf: true, children: [] }] }] }];
        await app.$whenRendered();
        const child = app.querySelector("shadow-child");
        const childBox = child.shadowRoot.querySelector(".child-box");
        out.childStyleColor = getComputedStyle(childBox).color;
        out.childChangedCount = child.changes.length;
        out.afterAllUpdatesSnap = window.__snap(app);

        // 8. Client-created mount (document.createElement) + reactive raw HTML replacement
        const fresh = document.createElement("parity-app");
        fresh.title = "ClientOnly";
        fresh.rows = [{ id: 50, label: "FreshRow", selected: true }];
        fresh.showDetails = false;
        fresh.richHtml = "<i>one</i>";
        document.body.appendChild(fresh);
        await fresh.$whenRendered();
        fresh.richHtml = "<b>two</b>";
        await fresh.$whenRendered();
        out.freshHydratedFromSSR = fresh.$hydratedFromSSR;
        out.freshSnap = window.__snap(fresh);
        fresh.remove();

        // 9. Guarded $whenRendered callback
        app.title = "Guarded";
        out.guardedResult = await app.$whenRendered(() => app.querySelector("h1").textContent);

        out.events = app.events;
        return out;
      });

      assert.deepEqual(errors, [], `${mode} had page errors: ${errors.join("; ")}`);
      return result;
    } finally {
      await context.close();
      await server.close();
    }
  };

  try {
    const aot = await runScenario("aot", dual.aotJs);

    assert.equal(aot.hydratedFromSSR, true);
    assert.equal(aot.hydratedCount, 1);
    assert.equal(aot.headingRefTag, "h1");
    assert.equal(aot.detailRefTag, "p");
    assert.equal(aot.freshHydratedFromSSR, false);
    assert.equal(aot.swapSameNode, true);
    assert.equal(aot.staticHeadFirst, true);
    assert.equal(aot.leafHeadFirst, true);
    assert.equal(aot.deepLen, "");
    assert.equal(aot.focusPreserved, true);
    assert.equal(aot.utf8Len, "8");
    assert.equal(aot.childStyleColor, "rgb(1, 2, 3)");
    assert.ok(aot.childChangedCount >= 1);
    assert.equal(aot.noteWithoutToggle, "live-without-toggle");
    assert.equal(aot.detailRefAfterHide, true);
    assert.equal(aot.detailRefAfterShow, "p");
    assert.equal(aot.guardedResult, "Guarded (GUARDED:2)");
    assert.ok(aot.initialSnap.includes("Hello ("));
    assert.ok(aot.initialSnap.includes("Alpha") && aot.initialSnap.includes("Beta") && aot.initialSnap.includes("Gamma"));
    assert.ok(aot.initialSnap.includes('[val="ssr-draft"]'));
    assert.ok(aot.initialSnap.includes("[chk=true]"));
    assert.ok(aot.afterTextSnap.includes("UPDATED\uD800:3"));
    assert.ok(aot.afterTextSnap.includes("YenUpdated"));
    assert.ok(aot.afterTextSnap.includes("Pound"));
    assert.ok(aot.afterSwapSnap.includes("CrossRealmBeta"));
    assert.ok(aot.afterSwapSnap.includes("ClassAlpha"));
    assert.ok(aot.afterDupKeySnap.includes("Num1") && aot.afterDupKeySnap.includes("Str1") && aot.afterDupKeySnap.includes("Dup1"));
    assert.ok(aot.afterNullishSnap.includes('data-id="10"') && aot.afterNullishSnap.includes('data-id="11"'));
    assert.ok(!aot.afterHideSnap.includes("data-detail"));
    assert.ok(aot.afterReopenSnap.includes("Detail: reopened"));
    assert.ok(aot.afterAllUpdatesSnap.includes("<strong>new</strong><span>html</span>"));
    assert.ok(aot.afterAllUpdatesSnap.includes('data-tag="updated"') && aot.afterAllUpdatesSnap.includes("99:wired"));
    assert.ok(aot.afterAllUpdatesSnap.includes('data-nid="22"'));
    assert.ok(aot.freshSnap.includes("ClientOnly (CLIENTONLY:1)"));
    assert.ok(aot.freshSnap.includes("FreshRow"));
    assert.ok(aot.freshSnap.includes("<b>two</b>"));
    assert.deepEqual(aot.events, [
      ["click", 3, "btn", 42, true, null, "click"],
      ["root-ping", "pong"],
      ["input", "typed"],
    ]);
  } finally {
    await browser.close();
    await dual.cleanup();
  }
});

test("strict CSP + Trusted Types compliance and WeakRef zero-leak GC verification", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    keepClientTemplates: true,
    initialState: {
      open: true,
      rows: [
        { id: 1, label: "One", selected: false },
        { id: 2, label: "Two", selected: true },
      ],
    },
    componentImports: ["tt-app/tt-app.ts"],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><tt-app></tt-app><script type="module" src="/app.js"></script></body></html>`,
      "tt-app/tt-app.html": `<template>
        <if condition="open"><div class="panel">Panel</div></if>
        <ul><for each="row in rows" key="{{row.id}}"><li data-id="{{row.id}}">{{row.label}}</li></for></ul>
        <div class="raw-slot">{{{rawVal}}}</div>
      </template>`,
      "tt-app/tt-app.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class TtApp extends WebUIElement {
          @observable open = true;
          @observable rows: Array<{ id: number; label: string; selected: boolean }> = [];
          @observable rawVal = "";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__TT_APP__ ??= this;
          }
        }
        TtApp.define("tt-app");
      `,
    },
  });

  const server = await startFixtureServer(
    new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
    ]),
    {
      "Content-Security-Policy":
        "default-src 'self'; script-src 'self'; require-trusted-types-for 'script'; trusted-types webui;",
    },
  );

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send("HeapProfiler.enable");
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__TT_APP__));

    // Verify client-side creation, <for> mount, and <if> toggle all work under strict CSP + Trusted Types!
    const ttResult = await page.evaluate(async () => {
      const app = window.__TT_APP__;
      const refs = [];
      const makeItems = (n) => Array.from({ length: n }, (_, i) => ({
        id: i + 100,
        label: `Item ${i}`,
        selected: i % 2 === 0,
      }));
      const batch = makeItems(50);
      app.rows = batch;
      await app.$whenRendered();
      const lis = [...app.querySelectorAll("li")];
      refs.push(
        ["li0", new WeakRef(lis[0])],
        ["li49", new WeakRef(lis[49])],
        ["item0", new WeakRef(batch[0])],
        ["item49", new WeakRef(batch[49])],
      );

      const panel = app.querySelector(".panel");
      refs.push(["panel", new WeakRef(panel)]);

      // Clear <for> and toggle <if> off
      app.rows = [];
      app.open = false;
      await app.$whenRendered();

      // Client-created instance under strict Trusted Types
      const created = document.createElement("tt-app");
      created.rows = [{ id: 1, label: "CreatedUnderTT", selected: false }];
      document.body.appendChild(created);
      await created.$whenRendered();
      const createdText = created.querySelector("li")?.textContent;
      refs.push(["created", new WeakRef(created)]);
      created.remove();
      created.$destroy();

      window.__LEAK_REFS__ = refs;
      return { createdText, remainingRows: app.querySelectorAll("li").length };
    });

    assert.equal(ttResult.createdText, "CreatedUnderTT");
    assert.equal(ttResult.remainingRows, 0);
    assert.deepEqual(errors, [], `Expected zero CSP/Trusted Types errors during AOT mount/hydrate/for/if, got: ${errors.join("; ")}`);

    // Raw {{{...}}} HTML with plain string MUST throw under strict Trusted Types (never wrapped in compiler policy)
    const rawRejected = await page.evaluate(async () => {
      try {
        window.__TT_APP__.rawVal = "<b>untrusted</b>";
        await window.__TT_APP__.$whenRendered();
        return false;
      } catch {
        return true;
      }
    });
    assert.equal(rawRejected, true, "raw HTML binding must enforce Trusted Types");
    assert.ok(
      errors.every((msg) => msg.includes("TrustedHTML")),
      `Unexpected non-TrustedHTML page errors: ${errors.join("; ")}`,
    );

    // Force 4x CDP GC + settle microtasks/timers and verify EVERY WeakRef collected!
    for (let i = 0; i < 4; i++) {
      await cdp.send("HeapProfiler.collectGarbage");
      await page.waitForTimeout(30);
    }
    const alive = await page.evaluate(() =>
      window.__LEAK_REFS__.filter(([, r]) => r.deref() !== undefined).map(([label]) => label),
    );
    assert.deepEqual(alive, [], `Expected 0 retained DOM nodes or row objects after clear + GC, still alive: ${alive.join(", ")}`);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("pre-hydration native form-control edit preservation during SSR hydration", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    initialState: { draft: "ssr-value", agreed: false },
    componentImports: ["form-box/form-box.ts"],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><form-box></form-box></body></html>`,
      "form-box/form-box.html": `<template><input data-txt :value="{{draft}}" /><input data-chk type="checkbox" :checked="{{agreed}}" /></template>`,
      "form-box/form-box.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class FormBox extends WebUIElement {
          @observable draft = "ssr-value";
          @observable agreed = false;
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__FORM_APP__ = this;
          }
        }
        FormBox.define("form-box");
      `,
    },
  });

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });

  const runFormCase = async (jsBody) => {
    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: jsBody }],
    ]));
    const context = await browser.newContext();
    const page = await context.newPage();
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      // User edits form controls BEFORE JS hydrates!
      await page.evaluate(() => {
        const txt = document.querySelector("[data-txt]");
        const chk = document.querySelector("[data-chk]");
        txt.value = "user-typed-before-js";
        txt.focus();
        txt.setSelectionRange(4, 10);
        chk.checked = true;
      });
      await page.addScriptTag({ url: "/app.js", type: "module" });
      await page.waitForFunction(() => Boolean(window.__FORM_APP__));
      return await page.evaluate(async () => {
        const app = window.__FORM_APP__;
        const txt = document.querySelector("[data-txt]");
        const chk = document.querySelector("[data-chk]");
        const beforeReactive = {
          txtVal: txt.value,
          chkVal: chk.checked,
          selStart: txt.selectionStart,
          selEnd: txt.selectionEnd,
          focused: document.activeElement === txt,
        };
        app.draft = "reactive-override";
        app.agreed = true;
        await app.$whenRendered();
        app.agreed = false;
        await app.$whenRendered();
        return {
          beforeReactive,
          afterReactive: { txtVal: txt.value, chkVal: chk.checked },
        };
      });
    } finally {
      await context.close();
      await server.close();
    }
  };

  try {
    const aot = await runFormCase(dual.aotJs);
    assert.equal(aot.beforeReactive.txtVal, "user-typed-before-js");
    assert.equal(aot.beforeReactive.chkVal, true);
    assert.equal(aot.beforeReactive.selStart, 4);
    assert.equal(aot.beforeReactive.selEnd, 10);
    assert.equal(aot.beforeReactive.focused, true);
    assert.equal(aot.afterReactive.txtVal, "reactive-override");
    assert.equal(aot.afterReactive.chkVal, false);
  } finally {
    await browser.close();
    await dual.cleanup();
  }
});

test("AOT runtime review regressions: bootstrap removal, Object.hasOwn getSSRState, buildId validation, pre-connect setState, staticHosts & retainSSRState", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    keepClientTemplates: true,
    staticHosts: true,
    initialState: { heading: "FromSSR", count: 7, items: [{ id: 1, label: "SSRItem" }] },
    componentImports: ["reg-box/reg-box.ts"],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><reg-box></reg-box><static-badge heading="FromAttr"></static-badge><script type="module" src="/app.js"></script></body></html>`,
      "reg-box/reg-box.html": `<template><p class="hdr">{{heading}}</p><span class="cnt">{{count}}</span></template>`,
      "reg-box/reg-box.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class RegBox extends WebUIElement {
          @observable heading = "";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__REG_BOX__ ??= this;
          }
        }
        RegBox.define("reg-box");
      `,
      "static-badge/static-badge.html": `<template><em class="badge">{{heading}}</em><ul><for each="it in items" key="{{it.id}}"><li class="st-it">{{it.label}}</li></for></ul></template>`,
    },
  });

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__REG_BOX__) && Boolean(customElements.get("static-badge")));

    const res = await page.evaluate(async () => {
      const dataElGone = document.getElementById("webui-data") === null;
      const protoLeak = window.__AOT_API__.getSSRState("toString");
      const badge = document.querySelector("static-badge");
      // Verify static-badge stayed dormant at startup AND stays dormant across no-write reconnect!
      const dormantBeforeWrite = badge.$r === null && badge.$hydratedFromSSR === true;
      const badgeParent = badge.parentNode;
      badge.remove();
      badgeParent.appendChild(badge);
      const dormantAfterReconnect = badge.$r === null;
      badge.setState({ heading: "BadgeUpdated", items: [{ id: 1, label: "WokenItem" }] });
      await badge.$whenRendered();
      const hydratedAfterWrite = badge.$r !== null;

      // Pre-connect setState() on a template-only property (`count`) before appendChild
      const pre = document.createElement("reg-box");
      pre.setState({ heading: "PreHead", count: 42 });
      document.body.appendChild(pre);
      await pre.$whenRendered();
      const preHead = pre.querySelector(".hdr")?.textContent;
      const preCnt = pre.querySelector(".cnt")?.textContent;
      pre.remove();

      return {
        dataElGone,
        protoLeak,
        dormantBeforeWrite,
        dormantAfterReconnect,
        hydratedAfterWrite,
        badgeText: badge.querySelector(".badge")?.textContent,
        wokenItemText: badge.querySelector(".st-it")?.textContent,
        preHead,
        preCnt,
      };
    });

    assert.equal(res.dataElGone, true, "#webui-data script tag should be removed after parsing");
    assert.equal(res.protoLeak, undefined, "getSSRState must guard keyed lookup with Object.hasOwn");
    assert.equal(res.dormantBeforeWrite, true, "StaticAotHost must stay dormant on SSR startup");
    assert.equal(res.dormantAfterReconnect, true, "unchanged dormant StaticAotHost must stay dormant across reconnect");
    assert.equal(res.hydratedAfterWrite, true, "StaticAotHost must wake up on first client state write");
    assert.equal(res.badgeText, "BadgeUpdated", "staticHosts should hydrate on first write and accept updates");
    assert.equal(res.wokenItemText, "WokenItem", "same-key collection write waking a dormant static host must patch SSR row text");
    assert.equal(res.preHead, "PreHead");
    assert.equal(res.preCnt, "42", "pre-connect setState() must persist template-only state before connectedCallback");
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("AOT barrier isolation: throwing ancestor/sibling hydratedCallback never strands deferred SSR descendants", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    initialState: { msg: "Alive" },
    componentImports: [
      "bad-child/bad-child.ts",
      "good-child/good-child.ts",
      "barrier-parent/barrier-parent.ts",
    ],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><barrier-parent><bad-child></bad-child><good-child></good-child></barrier-parent><script type="module" src="/app.js"></script></body></html>`,
      "barrier-parent/barrier-parent.html": `<template shadowrootmode="open"><div class="wrap"><slot></slot></div></template>`,
      "barrier-parent/barrier-parent.ts": `
        import { WebUIElement } from "@microsoft/webui-framework";
        export class BarrierParent extends WebUIElement {
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__PARENT_OK__ = true;
            throw new Error("parent-hydrated-boom");
          }
        }
        BarrierParent.define("barrier-parent");
      `,
      "bad-child/bad-child.html": `<template><span>{{msg}}</span></template>`,
      "bad-child/bad-child.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class BadChild extends WebUIElement {
          @observable msg = "";
          protected override hydratedCallback(): void {
            throw new Error("bad-child-boom");
          }
        }
        BadChild.define("bad-child");
      `,
      "good-child/good-child.html": `<template><em class="ok">{{msg}}</em></template>`,
      "good-child/good-child.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class GoodChild extends WebUIElement {
          @observable msg = "";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__GOOD_CHILD__ = this;
          }
        }
        GoodChild.define("good-child");
      `,
    },
  });

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();

  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__GOOD_CHILD__));

    const res = await page.evaluate(async () => {
      const good = window.__GOOD_CHILD__;
      good.msg = "StillReactive";
      await good.$whenRendered();
      return {
        parentRan: Boolean(window.__PARENT_OK__),
        goodText: good.querySelector(".ok")?.textContent,
      };
    });

    assert.equal(res.parentRan, true);
    assert.equal(res.goodText, "StillReactive", "healthy deferred sibling must still hydrate and react despite throwing parent and sibling");
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("AOT cyclic recursive <for> terminates safely without stack overflow and preserves inter-element whitespace", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    initialState: {
      nodes: [{ id: 1, label: "Root", children: [] }],
      people: [{ id: 1, name: "Ada" }],
    },
    componentImports: ["cyc-box/cyc-box.ts"],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><cyc-box></cyc-box><script type="module" src="/app.js"></script></body></html>`,
      "cyc-box/cyc-box.html": `<template>
        <ul class="people"><for each="p in people" key="{{p.id}}"><li><pre><b>Dr.</b>\n<span>{{p.name}}</span></pre><em>Hi</em> <span>{{p.name}}</span></li></for></ul>
        <ul class="pairs"><for each="a in people" key="{{a.id}}"><li><for each="b in people" key="{{b.id}}"><if condition="b.name"><span>{{a.name}}-{{b.name}}</span></if></for></li></for></ul>
        <ul class="tree"><for id="rec-node" each="node in nodes"><li><em>{{node.label}}</em><ul><for id="rec-node" each="node in node.children" /></ul></li></for></ul>
      </template>`,
      "cyc-box/cyc-box.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class CycBox extends WebUIElement {
          @observable nodes: Array<{ id: number; label: string; children: unknown[] }> = [];
          @observable people: Array<{ id: number; name: string }> = [];
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__CYC_BOX__ = this;
          }
        }
        CycBox.define("cyc-box");
      `,
    },
  });

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__CYC_BOX__));

    const res = await page.evaluate(async () => {
      const box = window.__CYC_BOX__;
      // Self-referential cyclic item must terminate without RangeError!
      const cyc = { id: 10, label: "Self", children: [] };
      cyc.children.push(cyc);
      box.nodes = [cyc];
      // Trigger leaf row mount with significant inter-element newline whitespace
      // AND a 2x2 Cartesian product over the same two objects!
      box.people = [{ id: 2, name: "Grace" }, { id: 3, name: "Alan" }];
      await box.$whenRendered();
      const li = box.querySelector(".people li");
      return {
        treeText: box.querySelector(".tree")?.textContent?.trim(),
        peopleHtml: li?.innerHTML,
        pairTexts: [...box.querySelectorAll(".pairs span")].map((el) => el.textContent),
      };
    });

    assert.equal(res.treeText, "Self");
    assert.deepEqual(
      res.pairTexts,
      ["Grace-Grace", "Grace-Alan", "Alan-Grace", "Alan-Alan"],
      "non-recursive nested <for> loops over the same objects must render all Cartesian pairs",
    );
    assert.ok(
      res.peopleHtml
        && res.peopleHtml.includes("<pre><b>Dr.</b>\n<span>Grace</span></pre>")
        && res.peopleHtml.includes("<em>Hi</em> <span>Grace</span>"),
      `expected preserved <pre> newline and inline space, got: ${JSON.stringify(res.peopleHtml)}`,
    );
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("AOT wrapperless SSR <if>/<for> hydration, keyed reorder without detached markers, and nested <if> off/on toggle", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    initialState: {
      show: true,
      items: [
        { id: 1, ok: true, label: "First" },
        { id: 2, ok: true, label: "Second" },
      ],
    },
    componentImports: ["wrap-box/wrap-box.ts"],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><wrap-box></wrap-box><script type="module" src="/app.js"></script></body></html>`,
      "wrap-box/wrap-box.html": `<template><div class="host"><if condition="show"><for each="r in items" key="{{r.id}}"><if condition="r.ok"><span data-k="{{r.id}}">{{r.label}}</span></if></for></if></div></template>`,
      "wrap-box/wrap-box.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class WrapBox extends WebUIElement {
          @observable show = true;
          @observable items: Array<{ id: number; ok: boolean; label: string }> = [];
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__WRAP_BOX__ = this;
          }
        }
        WrapBox.define("wrap-box");
      `,
    },
  });

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__WRAP_BOX__));

    const res = await page.evaluate(async () => {
      const box = window.__WRAP_BOX__;
      const initial = [...box.querySelectorAll("span")].map((s) => s.textContent);
      // Keyed SSR reorder where each row contains only an active <if>
      box.items = [
        { id: 2, ok: true, label: "Second" },
        { id: 1, ok: true, label: "First" },
      ];
      await box.$whenRendered();
      const reordered = [...box.querySelectorAll("span")].map((s) => s.textContent);

      // Toggle outer <if> off and back on
      box.show = false;
      await box.$whenRendered();
      const hiddenCount = box.querySelectorAll("span").length;
      box.show = true;
      await box.$whenRendered();
      const reopened = [...box.querySelectorAll("span")].map((s) => s.textContent);

      return { initial, reordered, hiddenCount, reopened };
    });

    assert.deepEqual(res.initial, ["First", "Second"]);
    assert.deepEqual(res.reordered, ["Second", "First"]);
    assert.equal(res.hiddenCount, 0);
    assert.deepEqual(res.reopened, ["Second", "First"]);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("split AOT modules: multi-route code-splitting delivers only active route components & styles and loads /admin on demand", async () => {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const { build: esbuild } = loadEsbuild();
  const { readdir, readFile } = await import("node:fs/promises");
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-split-"));
  const srcDir = resolve(tmp, "src");
  const distDir = resolve(tmp, "dist");
  await mkdir(srcDir, { recursive: true });
  await mkdir(distDir, { recursive: true });

  const appFiles = {
    "index.html": [
      `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>`,
      `<app-shell></app-shell>`,
      `<route path="/" component="home-view"></route>`,
      `<route path="/admin" component="admin-view"></route>`,
      `<script type="module" src="/entry.js"></script>`,
      `</body></html>`,
    ].join(""),
    "app-shell/app-shell.html": `<template><header class="hdr">{{siteTitle}}</header></template>`,
    "app-shell/app-shell.css": `.hdr { color: rgb(1, 2, 3); }`,
    "app-shell/app-shell.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class AppShell extends WebUIElement {
        @observable siteTitle = "";
        protected override hydratedCallback(): void {
          (window as Record<string, unknown>).__SHELL__ = this;
        }
      }
      AppShell.define("app-shell");
    `,
    "home-view/home-view.html": `<template><main class="home">{{welcome}}</main></template>`,
    "home-view/home-view.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class HomeView extends WebUIElement {
        @observable welcome = "";
        protected override hydratedCallback(): void {
          (window as Record<string, unknown>).__HOME__ = this;
        }
      }
      HomeView.define("home-view");
    `,
    "admin-view/admin-view.html": `<template shadowrootmode="open"><section class="secret-admin" data-token="ADMIN_TEMPLATE_EXCLUSIVE_MARKER">{{secretMetric}}</section></template>`,
    "admin-view/admin-view.css": `.secret-admin { color: rgb(220, 20, 60); /* ADMIN_CSS_EXCLUSIVE_MARKER */ }`,
    "admin-view/admin-view.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class AdminView extends WebUIElement {
        @observable secretMetric = "Loaded";
      }
      AdminView.define("admin-view");
    `,
  };

  try {
    for (const [rel, content] of Object.entries(appFiles)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }

    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    assert.equal(built.jsClientEntry, "aot/entry.client.mjs");
    assert.equal(built.jsClientRoutesEntry, "aot/routes.client.mjs");
    for (const [rel, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(tmp, rel);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const ssrHtml = protocol
      .render({ siteTitle: "Portal", welcome: "Hello Home", secretMetric: "42" }, { requestPath: "/" })
      .toString("utf8");

    const entrySource = [
      `import { startRuntime } from "@microsoft/webui-framework/runtime.js";`,
      `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
      `import { inlineStyles } from "${resolve(pkgRoot, "src", "styles", "style.ts").replaceAll("\\", "/")}";`,
      `import { registerAotClient } from ${JSON.stringify(resolve(tmp, built.jsClientEntry))};`,
      `import { loadRouteAotClient } from ${JSON.stringify(resolve(tmp, built.jsClientRoutesEntry))};`,
      `import ${JSON.stringify(resolve(srcDir, "app-shell/app-shell.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "home-view/home-view.ts"))};`,
      `await loadRouteAotClient("/");`,
      `startRuntime({ client: registerAotClient, styles: inlineStyles, renderCompletion });`,
      `(window as Record<string, unknown>).__LOAD_ADMIN__ = async () => {`,
      `  await loadRouteAotClient("/admin");`,
      `  await import(${JSON.stringify(resolve(srcDir, "admin-view/admin-view.ts"))});`,
      `  const el = document.createElement("admin-view") as HTMLElement & { secretMetric: string; $whenRendered(): Promise<void> };`,
      `  document.body.appendChild(el);`,
      `  await el.$whenRendered();`,
      `  el.secretMetric = "Audit-99";`,
      `  await el.$whenRendered();`,
      `  return {`,
      `    text: el.shadowRoot?.querySelector(".secret-admin")?.textContent,`,
      `    color: el.shadowRoot?.querySelector(".secret-admin") ? getComputedStyle(el.shadowRoot.querySelector(".secret-admin")!).color : null,`,
      `  };`,
      `};`,
    ].join("\n");
    const entryFile = resolve(tmp, "entry.ts");
    await writeFile(entryFile, entrySource, "utf8");

    await esbuild({
      entryPoints: [entryFile],
      bundle: true,
      splitting: true,
      format: "esm",
      platform: "browser",
      minify: true,
      outdir: distDir,
      tsconfig: resolve(pkgRoot, "tsconfig.test.json"),
      plugins: [createAotAliasPlugin()],
    });

    const chunkNames = await readdir(distDir);
    const routesMap = new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: ssrHtml }],
    ]);
    let entryBundleText = "";
    for (const name of chunkNames) {
      const body = await readFile(resolve(distDir, name), "utf8");
      if (name === "entry.js") entryBundleText = body;
      routesMap.set(`/${name}`, { type: "text/javascript; charset=utf-8", body });
    }

    // Startup entry chunk must NOT contain admin-view's template HTML or CSS!
    assert.ok(!entryBundleText.includes("ADMIN_TEMPLATE_EXCLUSIVE_MARKER"), "entry.js must not ship /admin template HTML");
    assert.ok(!entryBundleText.includes("rgb(220, 20, 60)"), "entry.js must not ship /admin CSS");

    const requestedUrls = [];
    const server = http.createServer((req, res) => {
      const urlPath = (req.url || "/").split("?")[0];
      requestedUrls.push(urlPath);
      const hit = routesMap.get(urlPath);
      if (!hit) {
        res.writeHead(404);
        res.end("not found");
        return;
      }
      res.writeHead(200, { "content-type": hit.type });
      res.end(hit.body);
    });
    await new Promise((r) => server.listen(0, "127.0.0.1", r));
    const addr = server.address();
    const baseUrl = `http://127.0.0.1:${addr.port}`;

    const chromium = loadChromium();
    const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
    const context = await browser.newContext();
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));

    try {
      await page.goto(`${baseUrl}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => Boolean(window.__SHELL__) && Boolean(window.__HOME__));
      const initialRequests = [...requestedUrls];

      const adminRes = await page.evaluate(() => window.__LOAD_ADMIN__());
      const afterAdminRequests = [...requestedUrls];

      assert.ok(
        afterAdminRequests.length > initialRequests.length,
        "loading /admin must fetch its lazy route/component chunk(s) on demand",
      );
      assert.equal(adminRes.text, "Audit-99");
      assert.equal(adminRes.color, "rgb(220, 20, 60)", "lazy /admin component CSS must apply incrementally");
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
      await new Promise((r) => server.close(r));
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("AOT Step 2 parity: w-hydrate='lazy' viewport activation, form.js WebUIFormElement, streaming <boundary>, virtual.js, and split <if lazy> chunks", async () => {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const { build: esbuild } = loadEsbuild();
  const { readdir, readFile } = await import("node:fs/promises");
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-step2-"));
  const srcDir = resolve(tmp, "src");
  const distDir = resolve(tmp, "dist");
  await mkdir(srcDir, { recursive: true });
  await mkdir(distDir, { recursive: true });

  try {
    const files = {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="webui-streaming" content="1"><style>body{margin:0}.spacer{height:2400px}</style></head><body>
        <form id="demo-form"><aot-field name="username"></aot-field></form>
        <virt-feed></virt-feed>
        <sparse-feed></sparse-feed>
        <tail-feed></tail-feed>
        <lazy-panel></lazy-panel>
        <stream-card data-ws></stream-card>
        <div class="spacer"></div>
        <form id="lazy-form"><lazy-field name="lazyField"></lazy-field></form>
        <below-fold></below-fold>
        <script>window.__SSR_TAIL_LAST__ = document.querySelector('tail-feed [data-id="999"]');</script>
        <script type="module" src="/entry.js"></script>
      </body></html>`,
      "aot-field/aot-field.html": `<template><input type="text" :value="{{val}}" @input="{onInput(event)}"></template>`,
      "aot-field/aot-field.ts": `
        import { WebUIFormElement } from "@microsoft/webui-framework/form.js";
        import { observable } from "@microsoft/webui-framework";
        export class AotField extends WebUIFormElement {
          @observable val = "initial";
          override connectedCallback(): void {
            super.connectedCallback();
            this.$setFormValue(this.val);
          }
          onInput(e: Event): void {
            this.val = (e.target as HTMLInputElement).value;
            this.$setFormValue(this.val);
          }
          setField(next: string): void {
            this.val = next;
            this.$setFormValue(next);
            if (!next) this.$setValidity({ valueMissing: true }, "Required");
            else this.$setValidity({});
          }
          override formResetCallback(): void {
            this.setField("reset-val");
          }
        }
        AotField.define("aot-field");
      `,
      "lazy-field/lazy-field.html": `<template w-hydrate="lazy"><input type="text" :value="{{lazyVal}}"></template>`,
      "lazy-field/lazy-field.ts": `
        import { WebUIFormElement } from "@microsoft/webui-framework/form.js";
        import { observable } from "@microsoft/webui-framework";
        export class LazyField extends WebUIFormElement {
          @observable lazyVal = "secret";
          override connectedCallback(): void {
            super.connectedCallback();
            this.$setFormValue(this.lazyVal);
            this.$setValidity({ valueMissing: true }, "Needs value");
          }
        }
        LazyField.define("lazy-field");
      `,
      "virt-feed/virt-feed.html": `<template><div class="vscroll" style="height:200px;overflow:auto"><for each="row in rows" key="{{row.id}}" virtual-row-size="40px"><if condition="row.sticky"><div class="vrow shead" virtual-sticky style="height:40px" data-id="{{row.id}}">{{stickyPrefix}}:{{row.label}}</div></if><if condition="!row.sticky"><div class="vrow" style="height:40px" data-id="{{row.id}}">{{row.label}}</div></if></for></div></template>`,
      "virt-feed/virt-feed.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class VirtFeed extends WebUIElement {
          @observable rows: Array<{ id: number; label: string; sticky: boolean }> = [];
          @observable stickyPrefix = "Sec";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__VIRT_FEED__ = this;
          }
        }
        VirtFeed.define("virt-feed");
      `,
      "sparse-feed/sparse-feed.html": `<template><div class="sscroll" style="height:200px;overflow:auto"><for each="row in sparseRows" key="{{row.id}}" virtual-row-size="40px" virtual-count="{{sparseTotal}}" virtual-start="{{sparseStart}}" @virtual-range="{onRange(e, tag, 42)}"><div class="srow" style="height:40px" data-id="{{row.id}}">{{row.label}}</div></for></div></template>`,
      "sparse-feed/sparse-feed.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class SparseFeed extends WebUIElement {
          @observable sparseRows: Array<{ id: number; label: string }> = [];
          @observable sparseTotal = 500;
          @observable sparseStart = 0;
          @observable tag = "feed-tag";
          rangeCalls: Array<{ total: number; tag: string; code: number }> = [];
          onRange(ev: CustomEvent<{ start: number; end: number; total: number }>, tag: string, code: number): void {
            this.rangeCalls.push({ total: ev.detail.total, tag, code });
            if (ev.detail.start >= this.sparseStart + this.sparseRows.length || ev.detail.end <= this.sparseStart) {
              const s = ev.detail.start;
              const n = Math.max(1, ev.detail.end - s);
              this.sparseStart = s;
              this.sparseRows = Array.from({ length: n }, (_, i) => ({ id: s + i, label: "Item " + (s + i) }));
            }
          }
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__SPARSE_FEED__ = this;
          }
        }
        SparseFeed.define("sparse-feed");
      `,
      "tail-feed/tail-feed.html": `<template><div class="tscroll" style="height:200px;overflow:auto"><for each="row in rows" key="{{row.id}}" virtual-row-size="40px" virtual-anchor="end"><div class="trow" style="height:40px" data-id="{{row.id}}">{{row.label}}</div></for></div></template>`,
      "tail-feed/tail-feed.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class TailFeed extends WebUIElement {
          @observable rows: Array<{ id: number; label: string; sticky: boolean }> = [];
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__TAIL_FEED__ = this;
          }
        }
        TailFeed.define("tail-feed");
      `,
      "lazy-panel/lazy-panel.html": `<template><if condition="open" lazy><lazy-widget></lazy-widget><p class="lazy-msg">LAZY_SPLIT_EXCLUSIVE:{{msg}}</p></if></template>`,
      "lazy-panel/lazy-panel.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class LazyPanel extends WebUIElement {
          @observable open = false;
          @observable msg = "Initial";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__LAZY_PANEL__ = this;
          }
        }
        LazyPanel.define("lazy-panel");
      `,
      "lazy-widget/lazy-widget.html": `<template><span class="lw">WIDGET_READY</span></template>`,
      "lazy-widget/lazy-widget.ts": `
        import { WebUIElement } from "@microsoft/webui-framework";
        export class LazyWidget extends WebUIElement {}
        LazyWidget.define("lazy-widget");
      `,
      "stream-card/stream-card.html": `<template><p class="sc-title">{{title}}</p></template>`,
      "stream-card/stream-card.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class StreamCard extends WebUIElement {
          @observable title = "Pending";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__STREAM_HYDRATED__ = true;
          }
        }
        StreamCard.define("stream-card");
      `,
      "below-fold/below-fold.html": `<template w-hydrate="lazy"><div class="bf">{{caption}}</div></template>`,
      "below-fold/below-fold.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class BelowFold extends WebUIElement {
          @observable caption = "SSRBelow";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__BELOW_HYDRATED__ = true;
          }
        }
        BelowFold.define("below-fold");
      `,
    };
    for (const [rel, content] of Object.entries(files)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }

    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    assert.ok(built.jsClientFiles?.["aot/lazy.client.mjs"], "expected aot/lazy.client.mjs");
    for (const [relPath, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(tmp, relPath);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const rows = Array.from({ length: 1000 }, (_, i) => ({
      id: i,
      label: `Item ${i}`,
      sticky: i === 0 || i === 400,
    }));
    const ssrHtml = protocol
      .render(
        {
          val: "alice",
          lazyVal: "secret",
          tag: "feed-tag",
          rows,
          sparseRows: rows.slice(0, 30),
          sparseTotal: 500,
          sparseStart: 0,
          open: false,
          msg: "Loaded",
          title: "Deferred",
          caption: "BelowFoldSSR",
        },
        { requestPath: "/" },
      )
      .toString("utf8");

    const entrySource = [
      `import { startRuntime } from "@microsoft/webui-framework/runtime.js";`,
      `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
      `import "@microsoft/webui-framework/virtual.js";`,
      `import "@microsoft/webui-framework/lazy-hydration.js";`,
      `import { STREAMING_BOUNDARY_ACTIVATE } from "@microsoft/webui-framework/streaming-mode.js";`,
      `import { registerAotClient } from ${JSON.stringify(resolve(tmp, built.jsClientEntry))};`,
      `import ${JSON.stringify(resolve(srcDir, "aot-field/aot-field.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "lazy-field/lazy-field.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "virt-feed/virt-feed.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "sparse-feed/sparse-feed.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "tail-feed/tail-feed.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "lazy-panel/lazy-panel.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "lazy-widget/lazy-widget.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "stream-card/stream-card.ts"))};`,
      `import ${JSON.stringify(resolve(srcDir, "below-fold/below-fold.ts"))};`,
      `startRuntime({ client: registerAotClient, renderCompletion });`,
      `(window as Record<string, unknown>).__ACTIVATE_STREAM__ = (el: HTMLElement, state: Record<string, unknown>) => {`,
      `  el.removeAttribute("data-ws");`,
      `  return (el as Record<symbol, (s: Record<string, unknown>) => number>)[STREAMING_BOUNDARY_ACTIVATE](state);`,
      `};`,
    ].join("\n");
    const entryFile = resolve(tmp, "entry.ts");
    await writeFile(entryFile, entrySource, "utf8");

    await esbuild({
      entryPoints: [entryFile],
      bundle: true,
      splitting: true,
      format: "esm",
      platform: "browser",
      minify: true,
      outdir: distDir,
      tsconfig: resolve(pkgRoot, "tsconfig.test.json"),
      plugins: [createAotAliasPlugin()],
    });

    const chunkNames = await readdir(distDir);
    const routesMap = new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: ssrHtml }],
    ]);
    let entryBundleText = "";
    for (const name of chunkNames) {
      const body = await readFile(resolve(distDir, name), "utf8");
      if (name === "entry.js") entryBundleText = body;
      routesMap.set(`/${name}`, { type: "text/javascript; charset=utf-8", body });
    }

    assert.ok(
      !entryBundleText.includes("LAZY_SPLIT_EXCLUSIVE"),
      "entry.js must NOT bundle <if lazy> template markup eagerly",
    );

    const requestedUrls = [];
    const server = http.createServer((req, res) => {
      const urlPath = (req.url || "/").split("?")[0];
      requestedUrls.push(urlPath);
      const hit = routesMap.get(urlPath);
      if (!hit) { res.writeHead(404); res.end("not found"); return; }
      res.writeHead(200, { "content-type": hit.type });
      res.end(hit.body);
    });
    await new Promise((r) => server.listen(0, "127.0.0.1", r));
    const baseUrl = `http://127.0.0.1:${server.address().port}`;

    const chromium = loadChromium();
    const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
    const context = await browser.newContext({ viewport: { width: 800, height: 600 } });
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));

    try {
      await page.goto(`${baseUrl}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(
        () => Boolean(window.__VIRT_FEED__) && Boolean(window.__SPARSE_FEED__) && Boolean(window.__TAIL_FEED__) && Boolean(window.__LAZY_PANEL__),
        null,
        { timeout: 5000 },
      ).catch((e) => {
        throw new Error(`${e.message}; pageerrors=${JSON.stringify(errors)}`);
      });
      const initialRequests = [...requestedUrls];

      const res = await page.evaluate(async () => {
        // 1. w-hydrate="lazy" below-fold element must still be deferred before scrolling
        const belowHydratedBefore = Boolean(window.__BELOW_HYDRATED__);
        const belowEl = document.querySelector("below-fold");

        // 2. WebUIFormElement (`aot-form.js`): pre-hydration disabled setter + participation, validation & reset
        const form = document.getElementById("demo-form");
        const lazyForm = document.getElementById("lazy-form");
        const field = document.querySelector("aot-field");
        const lazyField = document.querySelector("lazy-field");
        // Verify lazyField is truly deferred (not yet hydrated) before setting disabled = true!
        const lazyNotHydratedYet = lazyField.$hydrated === false;
        const lazyInvalidBeforeDisable = !lazyForm.checkValidity();
        lazyField.disabled = true;
        const lazyFormValDisabled = new FormData(lazyForm).get("lazyField");
        const formValidAfterLazyDisabled = lazyForm.checkValidity();
        const formValInitial = new FormData(form).get("username");
        field.setField("");
        const invalidWhenEmpty = !form.checkValidity();
        field.setField("bob");
        await field.$whenRendered();
        const formValUpdated = new FormData(form).get("username");
        form.reset();
        await field.$whenRendered();
        const formValReset = new FormData(form).get("username");

        // 3. Streaming <boundary> activation via STREAMING_BOUNDARY_ACTIVATE
        const streamBefore = Boolean(window.__STREAM_HYDRATED__);
        const sc = document.querySelector("stream-card");
        window.__ACTIVATE_STREAM__(sc, { title: "StreamedLive" });
        await sc.$whenRendered();
        const streamAfter = Boolean(window.__STREAM_HYDRATED__);
        const streamSeededProp = sc.title;
        sc.title = "StreamedReactive";
        await sc.$whenRendered();
        const streamTitle = sc.querySelector(".sc-title")?.textContent;

        // 4. Virtualized <for> (`aot-virtual.js`): SSR spacer adoption (no duplicates!),
        //    anchor-end seed adoption (same DOM node!), @virtual-range compiled args, and virtual-sticky
        const vf = window.__VIRT_FEED__;
        const tf = window.__TAIL_FEED__;
        const vscroll = vf.querySelector(".vscroll");
        const startSpacers = vscroll.querySelectorAll('[data-wv-spacer="start"]').length;
        const endSpacers = vscroll.querySelectorAll('[data-wv-spacer="end"]').length;
        const totalSpacers = vscroll.querySelectorAll("[data-wv-spacer]").length;
        const vscrollHeight = vscroll.scrollHeight;
        const tailStartSpacers = tf.querySelectorAll('[data-wv-spacer="start"]').length;
        const tailEndSpacers = tf.querySelectorAll('[data-wv-spacer="end"]').length;
        const tailRow999 = tf.querySelector('[data-id="999"]');
        const tailAdoptedSameNode = Boolean(window.__SSR_TAIL_LAST__) && tailRow999 === window.__SSR_TAIL_LAST__;

        let lastRange = null;
        const sf = window.__SPARSE_FEED__;
        sf.addEventListener("virtual-range", (e) => { lastRange = e.detail; });
        const initialRenderedRows = vf.querySelectorAll(".vrow").length;
        await vf.$scrollToIndex(500, { align: "start" });
        const rowsAt500 = [...vf.querySelectorAll(".vrow")].map((el) => el.getAttribute("data-id"));
        const hasSticky400At500 = rowsAt500[0] === "400";
        const hasGapSpacerAt500 = vscroll.querySelectorAll('[data-wv-spacer="gap"]').length === 1;
        // Mutating host/outer state without changing `rows` must patch the pinned sticky header!
        vf.stickyPrefix = "Pinned";
        await vf.$whenRendered();
        const stickyTextAfterHostUpdate = vf.querySelector('.shead[data-id="400"]')?.textContent ?? null;
        await vf.$scrollToKey(900, { align: "start" });
        const rowsAt900 = [...vf.querySelectorAll(".vrow")].map((el) => el.getAttribute("data-id"));
        await sf.$scrollToIndex(120, { align: "start" });
        const lastRangeCall = sf.rangeCalls[sf.rangeCalls.length - 1] ?? null;

        // 5. <if lazy> dynamic import() split chunk load on demand
        const lp = window.__LAZY_PANEL__;
        const lazyBefore = lp.querySelector(".lazy-msg")?.textContent ?? null;
        lp.open = true;
        await lp.$whenRendered();
        const lazyAfter = lp.querySelector(".lazy-msg")?.textContent ?? null;
        const lazyWidget = lp.querySelector(".lw")?.textContent ?? null;
        lp.msg = "ReactiveAfterLoad";
        await lp.$whenRendered();
        const lazyReactive = lp.querySelector(".lazy-msg")?.textContent ?? null;

        // Trigger w-hydrate="lazy" activation by scrolling below-fold into viewport
        belowEl.scrollIntoView();
        for (let i = 0; i < 40 && !window.__BELOW_HYDRATED__; i++) {
          await new Promise((r) => setTimeout(r, 25));
        }
        const belowHydratedAfter = Boolean(window.__BELOW_HYDRATED__);
        belowEl.caption = "ScrolledLive";
        await belowEl.$whenRendered();
        const belowText = belowEl.querySelector(".bf")?.textContent;

        return {
          belowHydratedBefore,
          belowHydratedAfter,
          belowText,
          lazyNotHydratedYet,
          lazyInvalidBeforeDisable,
          lazyFormValDisabled,
          formValidAfterLazyDisabled,
          formValInitial,
          invalidWhenEmpty,
          formValUpdated,
          formValReset,
          streamBefore,
          streamAfter,
          streamSeededProp,
          streamTitle,
          startSpacers,
          endSpacers,
          totalSpacers,
          vscrollHeight,
          tailStartSpacers,
          tailEndSpacers,
          tailAdoptedSameNode,
          initialRenderedRows,
          has500: rowsAt500.includes("500"),
          hasSticky400At500,
          hasGapSpacerAt500,
          stickyTextAfterHostUpdate,
          has900: rowsAt900.includes("900"),
          windowBoundedAt900: rowsAt900.length > 0 && rowsAt900.length < 40,
          lastRangeTotal: lastRange?.total ?? 0,
          lastRangeCall,
          lazyBefore,
          lazyAfter,
          lazyWidget,
          lazyReactive,
        };
      });

      const afterRequests = [...requestedUrls];
      assert.equal(res.belowHydratedBefore, false, "w-hydrate='lazy' element must stay deferred below fold");
      assert.equal(res.belowHydratedAfter, true, "w-hydrate='lazy' element must hydrate upon entering viewport");
      assert.equal(res.belowText, "ScrolledLive");
      assert.equal(res.lazyNotHydratedYet, true, "below-fold w-hydrate='lazy' form element must be unhydrated when disabled");
      assert.equal(res.lazyInvalidBeforeDisable, true, "deferred lazy WebUIFormElement validity participates before disable");
      assert.equal(res.lazyFormValDisabled, null, "setting disabled=true before hydration must suppress FormData value");
      assert.equal(res.formValidAfterLazyDisabled, true, "setting disabled=true before hydration must clear validity");
      assert.equal(res.formValInitial, "alice");
      assert.equal(res.invalidWhenEmpty, true);
      assert.equal(res.formValUpdated, "bob");
      assert.equal(res.formValReset, "reset-val");
      assert.equal(res.streamBefore, false, "streamed host must remain deferred until STREAMING_BOUNDARY_ACTIVATE");
      assert.equal(res.streamAfter, true);
      assert.equal(res.streamSeededProp, "StreamedLive", "boundary activation must seed streamed state");
      assert.equal(res.streamTitle, "StreamedReactive", "streamed host must be reactive after boundary activation");
      assert.equal(res.startSpacers, 1, "SSR start spacer must be adopted (not duplicated)");
      assert.equal(res.endSpacers, 1, "SSR end spacer must be adopted (not duplicated)");
      assert.equal(res.totalSpacers, 2, "only one start + one end spacer should exist initially");
      assert.equal(res.vscrollHeight, 40000, "scrollHeight must equal 1000 * 40px with no inflated duplicate spacers");
      assert.equal(res.tailStartSpacers, 1);
      assert.equal(res.tailEndSpacers, 1);
      assert.equal(res.tailAdoptedSameNode, true, "virtual-anchor='end' must adopt SSR tail row 999 in place via virtualSeeds");
      assert.ok(res.initialRenderedRows > 0 && res.initialRenderedRows < 40, `expected bounded virtual window, got ${res.initialRenderedRows}`);
      assert.equal(res.has500, true, "$scrollToIndex(500) must render row 500");
      assert.equal(res.hasSticky400At500, true, "virtual-sticky must pin sticky row 400 above row 500");
      assert.equal(res.hasGapSpacerAt500, true, "virtual-sticky must insert a gap spacer between sticky row and window");
      assert.equal(res.stickyTextAfterHostUpdate, "Pinned:Item 400", "host-state update without collection change must patch pinned sticky row");
      assert.equal(res.has900, true, "$scrollToKey(900) must render row 900");
      assert.equal(res.windowBoundedAt900, true);
      assert.equal(res.lastRangeTotal, 500);
      assert.deepEqual(res.lastRangeCall, { total: 500, tag: "feed-tag", code: 42 }, "@virtual-range must evaluate compiled rh[1] arguments");
      assert.equal(res.lazyBefore, null);
      assert.equal(res.lazyAfter, "LAZY_SPLIT_EXCLUSIVE:Loaded");
      assert.equal(res.lazyWidget, "WIDGET_READY");
      assert.equal(res.lazyReactive, "LAZY_SPLIT_EXCLUSIVE:ReactiveAfterLoad");
      assert.ok(
        afterRequests.length > initialRequests.length,
        "opening <if lazy> must fetch its split ES chunk over the network on demand",
      );
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
      await new Promise((r) => server.close(r));
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("AOT late registration: pending parent acts as hydration barrier so child receives :prop before hydratedCallback", async () => {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-barrier-"));
  const srcDir = resolve(tmp, "src");
  await mkdir(srcDir, { recursive: true });

  const files = {
    "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><late-parent></late-parent><script type="module" src="/app.js"></script></body></html>`,
    "late-parent/late-parent.html": `<template><late-child :label="{{parentLabel}}"></late-child></template>`,
    "late-parent/late-parent.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class LateParent extends WebUIElement {
        @observable parentLabel = "FromParent";
      }
      LateParent.define("late-parent");
    `,
    "late-child/late-child.html": `<template><span class="lbl">{{label}}</span></template>`,
    "late-child/late-child.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class LateChild extends WebUIElement {
        @observable label = "";
        protected override hydratedCallback(): void {
          (window as Record<string, unknown>).__CHILD_SEEN_LABEL__ = this.label;
        }
      }
      LateChild.define("late-child");
    `,
  };

  try {
    for (const [rel, content] of Object.entries(files)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }
    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    for (const [rel, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(tmp, rel);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const ssrHtml = protocol
      .render({ parentLabel: "BoundByParent" }, { requestPath: "/" })
      .toString("utf8");

    // Register both entry AOT specs up front (matching `aot/entry.client.mjs`), then define
    // CHILD's class BEFORE PARENT's class (`LateParent.define`) has loaded via dynamic import!
    const aotBundle = await bundleBrowserEntry({
      stdin: {
        contents: [
          `import { startRuntime, retainSSRState } from "@microsoft/webui-framework/runtime.js";`,
          `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
          `import { register as registerParent } from ${JSON.stringify(resolve(tmp, "aot/components/late-parent.client.mjs"))};`,
          `import { register as registerChild } from ${JSON.stringify(resolve(tmp, "aot/components/late-child.client.mjs"))};`,
          `import ${JSON.stringify(resolve(srcDir, "late-child/late-child.ts"))};`,
          `const release = retainSSRState();`,
          `startRuntime({ client: [registerParent, registerChild], renderCompletion });`,
          `(window as Record<string, unknown>).__CHILD_BEFORE_PARENT__ = (window as Record<string, unknown>).__CHILD_SEEN_LABEL__;`,
          `(window as Record<string, unknown>).__LOAD_PARENT__ = async () => {`,
          `  await import(${JSON.stringify(resolve(srcDir, "late-parent/late-parent.ts"))});`,
          `  release();`,
          `};`,
        ].join("\n"),
        resolveDir: srcDir,
        sourcefile: "late-entry.ts",
        loader: "ts",
      },
      plugins: [createAotAliasPlugin()],
      useWorkspaceSrc: true,
      minify: true,
    });

    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: aotBundle.outputText }],
    ]));
    const chromium = loadChromium();
    const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
    const context = await browser.newContext();
    const page = await context.newPage();
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => typeof window.__LOAD_PARENT__ === "function");
      const beforeParent = await page.evaluate(() => window.__CHILD_BEFORE_PARENT__);
      assert.equal(beforeParent, undefined, "child must NOT run hydratedCallback before unloaded parent defines and hydrates");

      await page.evaluate(() => window.__LOAD_PARENT__());
      await page.waitForFunction(() => window.__CHILD_SEEN_LABEL__ !== undefined);
      const seen = await page.evaluate(() => window.__CHILD_SEEN_LABEL__);
      assert.equal(seen, "BoundByParent", "child must wait for unloaded parent to load, hydrate, and pass :label before hydratedCallback()");
    } finally {
      await browser.close();
      await server.close();
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("AOT regressions: projected-SSR leaf repeat same-identity patch and pre-upgrade static-host attribute activation", async () => {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-proj-attr-"));
  const srcDir = resolve(tmp, "src");
  await mkdir(srcDir, { recursive: true });

  const files = {
    "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><proj-host></proj-host><script type="module" src="/app.js"></script></body></html>`,
    "proj-host/proj-host.html": `<template><ul><for each="r in rows" key="{{r.id}}"><li class="row">{{r.label}}</li></for></ul><attr-badge heading="{{badgeText}}"></attr-badge><idle-badge heading="Unchanged"></idle-badge></template>`,
    "proj-host/proj-host.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class ProjHost extends WebUIElement {
        @observable badgeText = "Initial";
        protected override hydratedCallback(): void {
          (window as Record<string, unknown>).__PROJ_HOST__ = this;
        }
      }
      ProjHost.define("proj-host");
    `,
    "attr-badge/attr-badge.html": `<template><em class="ab">{{heading}}</em></template>`,
    "idle-badge/idle-badge.html": `<template><em class="ib">{{heading}}</em></template>`,
  };

  try {
    for (const [rel, content] of Object.entries(files)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }
    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    for (const [rel, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(tmp, rel);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    // Render SSR HTML with full row objects, then simulate a projected SSR payload
    // where `rows` is marked partial (`r.label` omitted in `#webui-data`).
    const fullSsrHtml = protocol
      .render(
        { rows: [{ id: 1, label: "SSR-Label" }], badgeText: "Initial" },
        { requestPath: "/" },
      )
      .toString("utf8");
    const ssrHtml = fullSsrHtml.replace(
      `"rows":[{"id":1,"label":"SSR-Label"}]`,
      `"rows":[{"id":1}]`,
    );

    const aotBundle = await bundleBrowserEntry({
      stdin: {
        contents: [
          `import { startRuntime } from "@microsoft/webui-framework/runtime.js";`,
          `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
          `import { staticHosts } from "@microsoft/webui-framework/static-hosts.js";`,
          `import { registerAotClient } from ${JSON.stringify(resolve(tmp, built.jsClientEntry))};`,
          `import ${JSON.stringify(resolve(srcDir, "proj-host/proj-host.ts"))};`,
          // Start WITHOUT staticHosts yet so attr-badge & idle-badge stay unupgraded
          // while parent mutates attr-badge's heading attribute!
          `startRuntime({`,
          `  client: registerAotClient,`,
          `  renderCompletion,`,
          `  staticHosts: () => { (window as Record<string, unknown>).__DEFINE_STATIC__ = staticHosts; },`,
          `});`,
        ].join("\n"),
        resolveDir: srcDir,
        sourcefile: "proj-entry.ts",
        loader: "ts",
      },
      plugins: [createAotAliasPlugin()],
      useWorkspaceSrc: true,
      minify: true,
    });

    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: aotBundle.outputText }],
    ]));
    const chromium = loadChromium();
    const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
    const context = await browser.newContext();
    const page = await context.newPage();
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => Boolean(window.__PROJ_HOST__));

      const res = await page.evaluate(async () => {
        const host = window.__PROJ_HOST__;
        // 1. Projected SSR leaf repeat: mutate the SAME row object in place to fill in
        //    the previously missing field, then pass the same object reference via setState.
        const row0 = host.$ts?.rows?.[0] ?? { id: 1 };
        row0.label = "Hydrated-Same-Identity";
        host.setState({ rows: [row0] });
        await host.$whenRendered();
        const leafText = host.querySelector(".row")?.textContent;

        // 2. Pre-upgrade attribute write on unupgraded static host BEFORE AOT staticHosts().
        host.badgeText = "PreUpgradeAttr";
        // Let host's render microtask run `_sa` while <attr-badge> is STILL unupgraded!
        await Promise.resolve();
        await Promise.resolve();
        const attrBeforeUpgrade = host.querySelector("attr-badge")?.getAttribute("heading");
        // Now run delayed static-host registration and verify render completion unblocks & wakes <attr-badge>!
        window.__DEFINE_STATIC__();
        await host.$whenRendered();

        const attrBadge = host.querySelector("attr-badge");
        const idleBadge = host.querySelector("idle-badge");
        return {
          leafText,
          attrBeforeUpgrade,
          attrBadgeText: attrBadge?.querySelector(".ab")?.textContent,
          attrBadgeHydrated: Boolean(attrBadge?.$h),
          idleBadgeDormant: Boolean(idleBadge?.$st && !idleBadge?.$h),
        };
      });

      assert.equal(
        res.leafText,
        "Hydrated-Same-Identity",
        "leaf repeat transitioning from partial SSR must patch same-identity row objects",
      );
      assert.equal(res.attrBeforeUpgrade, "PreUpgradeAttr");
      assert.equal(
        res.attrBadgeText,
        "PreUpgradeAttr",
        "pre-upgrade attribute write must wake StaticAotHost and patch its template",
      );
      assert.equal(res.attrBadgeHydrated, true);
      assert.equal(
        res.idleBadgeDormant,
        true,
        "unchanged SSR static host must remain dormant after AOT staticHosts()",
      );
    } finally {
      await browser.close();
      await server.close();
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("AOT hydration failure rollback: throwing nested block disposes root listeners so retry does not double-bind", async () => {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-rollback-"));
  const srcDir = resolve(tmp, "src");
  await mkdir(srcDir, { recursive: true });

  const files = {
    "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><rb-box></rb-box><script type="module" src="/app.js"></script></body></html>`,
    "rb-box/rb-box.html": `<template><button class="btn" @click="onClick()">Go</button><if condition="open"><ul><for each="it in items" key="{{it.id}}"><li>{{it.name}}</li></for></ul></if></template>`,
    "rb-box/rb-box.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class RbBox extends WebUIElement {
        @observable open = true;
        clicks = 0;
        failOnce = true;
        get items(): Array<{ id: number; name: string }> {
          if (this.failOnce) {
            this.failOnce = false;
            throw new Error("boom-during-nested-hydrate");
          }
          return [{ id: 1, name: "Recovered" }];
        }
        onClick(): void {
          this.clicks++;
        }
      }
      RbBox.define("rb-box");
    `,
  };

  try {
    for (const [rel, content] of Object.entries(files)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }
    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    for (const [rel, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(tmp, rel);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const ssrHtml = protocol
      .render({ open: true, items: [{ id: 1, name: "SSR" }] }, { requestPath: "/" })
      .toString("utf8");

    const aotBundle = await bundleBrowserEntry({
      stdin: {
        contents: [
          `import { startRuntime } from "@microsoft/webui-framework/runtime.js";`,
          `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
          `import { registerAotClient } from ${JSON.stringify(resolve(tmp, built.jsClientEntry))};`,
          `import ${JSON.stringify(resolve(srcDir, "rb-box/rb-box.ts"))};`,
          `startRuntime({ client: registerAotClient, renderCompletion });`,
        ].join("\n"),
        resolveDir: srcDir,
        sourcefile: "rb-entry.ts",
        loader: "ts",
      },
      plugins: [createAotAliasPlugin()],
      useWorkspaceSrc: true,
      minify: true,
    });

    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: aotBundle.outputText }],
    ]));
    const chromium = loadChromium();
    const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
    const context = await browser.newContext();
    const page = await context.newPage();
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => Boolean(document.querySelector("rb-box")?.failOnce === false));

      const clicks = await page.evaluate(() => {
        const el = document.querySelector("rb-box");
        // Reconnect to retry hydration now that failOnce is false.
        el.remove();
        document.body.appendChild(el);
        el.querySelector(".btn").click();
        return el.clicks;
      });

      assert.equal(clicks, 1, "failed initial hydration must dispose root listener so reconnect retry binds exactly once");
    } finally {
      await browser.close();
      await server.close();
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("AOT direct customElements.define() before registerAotClient() and startRuntime() hydrates waiting SSR instances and cleans up disconnected ones", async () => {
  const { Protocol, buildWebuiProtocol } = await loadWorkspaceWebui();
  const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-aot-raw-define-"));
  const srcDir = resolve(tmp, "src");
  await mkdir(srcDir, { recursive: true });

  const files = {
    "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><raw-def-box id="stay"></raw-def-box><raw-def-box id="gone"></raw-def-box><script type="module" src="/app.js"></script></body></html>`,
    "raw-def-box/raw-def-box.html": `<template><span class="msg">{{msg}}</span></template>`,
    "raw-def-box/raw-def-box.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class RawDefBox extends WebUIElement {
        @observable msg = "";
        hydratedCount = 0;
        protected override hydratedCallback(): void {
          this.hydratedCount++;
        }
      }
      customElements.define("raw-def-box", RawDefBox);
    `,
  };

  try {
    for (const [rel, content] of Object.entries(files)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }
    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    for (const [rel, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(tmp, rel);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const ssrHtml = protocol
      .render({ msg: "InitialSSR" }, { requestPath: "/" })
      .toString("utf8");

    // 1. customElements.define() runs FIRST (before startRuntime() AND before registerAotClient()).
    // 2. Disconnect `#gone` while waiting, then startRuntime(), then registerAotClient() lazily!
    const aotBundle = await bundleBrowserEntry({
      stdin: {
        contents: [
          `import ${JSON.stringify(resolve(srcDir, "raw-def-box/raw-def-box.ts"))};`,
          `import { startRuntime } from "@microsoft/webui-framework/runtime.js";`,
          `import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";`,
          `import { registerAotClient } from ${JSON.stringify(resolve(tmp, built.jsClientEntry))};`,
          `const gone = document.getElementById("gone");`,
          `gone?.remove();`,
          `(window as Record<string, unknown>).__GONE__ = gone;`,
          `startRuntime({ renderCompletion });`,
          `registerAotClient();`,
          `(window as Record<string, unknown>).__READY__ = true;`,
        ].join("\n"),
        resolveDir: srcDir,
        sourcefile: "raw-def-entry.ts",
        loader: "ts",
      },
      plugins: [createAotAliasPlugin()],
      useWorkspaceSrc: true,
      minify: true,
    });

    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: aotBundle.outputText }],
    ]));
    const chromium = loadChromium();
    const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
    const context = await browser.newContext();
    const page = await context.newPage();
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => Boolean(window.__READY__));

      const res = await page.evaluate(async () => {
        const stay = document.getElementById("stay");
        const gone = window.__GONE__;
        stay.msg = "ReactiveAfterLateSpec";
        await stay.$whenRendered();
        return {
          stayHydrated: stay.hydratedCount,
          stayText: stay.querySelector(".msg")?.textContent,
          goneHydrated: gone.hydratedCount,
        };
      });

      assert.equal(res.stayHydrated, 1, "waiting connected instance must hydrate once spec & runtime become ready");
      assert.equal(res.stayText, "ReactiveAfterLateSpec");
      assert.equal(res.goneHydrated, 0, "disconnected waiting instance must be cleaned up and not hydrate");
    } finally {
      await browser.close();
      await server.close();
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("nested $flush() inside parent <if>/<for> commits child <if>, general <for>, w-ref focus, and <prop>Changed synchronously", async () => {
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    keepClientTemplates: true,
    initialState: { showChild: false, groups: [], propTrigger: "" },
    componentImports: [
      "flush-if-child/flush-if-child.ts",
      "flush-for-child/flush-for-child.ts",
      "flush-parent/flush-parent.ts",
    ],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><flush-parent></flush-parent><script type="module" src="/app.js"></script></body></html>`,
      "flush-if-child/flush-if-child.html": `<template><if condition="open"><input class="focus-me" w-ref={inputEl} :value="{{tag}}" /></if></template>`,
      "flush-if-child/flush-if-child.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class FlushIfChild extends WebUIElement {
          @observable open = false;
          @observable tag = "initial";
          @observable trigger = "";
          inputEl?: HTMLInputElement;
          protected override hydratedCallback(): void {
            this.open = true;
            this.$flush();
            this.inputEl?.focus();
            (window as Record<string, unknown>).__IF_SYNC__ = {
              hasInput: Boolean(this.querySelector(".focus-me")),
              refWired: this.inputEl === this.querySelector(".focus-me"),
              focused: document.activeElement === this.inputEl,
              value: this.inputEl?.value ?? null,
            };
          }
          triggerChanged(_prev: string, next: string): void {
            if (!next) return;
            this.open = false;
            this.$flush();
            const closedCount = this.querySelectorAll(".focus-me").length;
            this.tag = next;
            this.open = true;
            this.$flush();
            (window as Record<string, unknown>).__PROP_CHANGED_SYNC__ = {
              closedCount,
              reopenedValue: (this.querySelector(".focus-me") as HTMLInputElement | null)?.value ?? null,
            };
          }
        }
        FlushIfChild.define("flush-if-child");
      `,
      "flush-for-child/flush-for-child.html": `<template><ul><for each="entry in entries" key="{{entry.id}}"><li><if condition="entry.active"><span class="active-entry">{{entry.label}}</span></if></li></for></ul></template>`,
      "flush-for-child/flush-for-child.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class FlushForChild extends WebUIElement {
          @observable entries: Array<{ id: number; active: boolean; label: string }> = [];
          protected override hydratedCallback(): void {
            this.entries = [
              { id: 1, active: true, label: "Alpha" },
              { id: 2, active: false, label: "Hidden" },
              { id: 3, active: true, label: "Beta" },
            ];
            this.$flush();
            (window as Record<string, unknown>).__FOR_SYNC__ = [...this.querySelectorAll(".active-entry")].map((n) => n.textContent);
          }
        }
        FlushForChild.define("flush-for-child");
      `,
      "flush-parent/flush-parent.html": `<template>
        <if condition="showChild"><flush-if-child :trigger="{{propTrigger}}"></flush-if-child></if>
        <div class="groups"><for each="g in groups" key="{{g.id}}"><if condition="g.show"><flush-for-child></flush-for-child></if></for></div>
      </template>`,
      "flush-parent/flush-parent.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class FlushParent extends WebUIElement {
          @observable showChild = false;
          @observable groups: Array<{ id: number; show: boolean }> = [];
          @observable propTrigger = "";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__FLUSH_PARENT__ = this;
          }
        }
        FlushParent.define("flush-parent");
      `,
    },
  });

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });

  const runCase = async (jsBody) => {
    const server = await startFixtureServer(new Map([
      ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
      ["/app.js", { type: "text/javascript; charset=utf-8", body: jsBody }],
    ]));
    const context = await browser.newContext();
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    try {
      await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
      await page.waitForFunction(() => Boolean(window.__FLUSH_PARENT__));
      const res = await page.evaluate(() => {
        const parent = window.__FLUSH_PARENT__;
        parent.showChild = true;
        parent.groups = [{ id: 1, show: true }];
        parent.$flush();
        const afterMount = {
          ifSync: window.__IF_SYNC__,
          forSync: window.__FOR_SYNC__,
        };
        parent.propTrigger = "updated-via-prop-changed";
        parent.$flush();
        return {
          afterMount,
          propChangedSync: window.__PROP_CHANGED_SYNC__,
        };
      });
      assert.deepEqual(errors, []);
      return res;
    } finally {
      await context.close();
      await server.close();
    }
  };

  try {
    const aot = await runCase(dual.aotJs);
    assert.deepEqual(aot.afterMount.ifSync, {
      hasInput: true,
      refWired: true,
      focused: true,
      value: "initial",
    });
    assert.deepEqual(aot.afterMount.forSync, ["Alpha", "Beta"]);
    assert.deepEqual(aot.propChangedSync, {
      closedCount: 0,
      reopenedValue: "updated-via-prop-changed",
    });
  } finally {
    await browser.close();
    await dual.cleanup();
  }
});

test("Checkpoint 1 Chromium DOM & runtime parity: compiled HTML5 compaction vs SSR DOM equivalence, _db :prop + w-ref, _dd bitmask descent, and 2-hop _o1/_po", async () => {
  const initialState = {
    items: ["alpha", "beta"],
    cfg: { mode: "compact" },
    vm: {
      brief: { title: "Hello", subtitle: "Sub", badge: "NEW" },
      meta: { deep: { label: "Deep-1" } },
    },
    k1: "A",
    k2: "B",
    k3: "C",
    k4: "D",
    open: true,
    d1: "One",
    d2: "Two",
    d3: "Three",
  };
  const dual = await compileAotApp({
    dom: "light",
    css: "style",
    initialState,
    componentImports: [
      "cp1-child/cp1-child.ts",
      "cp1-host/cp1-host.ts",
    ],
    files: {
      "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><cp1-host></cp1-host><script type="module" src="/app.js"></script></body></html>`,
      "cp1-child/cp1-child.html": `<template><div class="child-box" data-mode="{{config.mode}}"><span>{{items.length}}</span></div></template>`,
      "cp1-child/cp1-child.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class Cp1Child extends WebUIElement {
          @observable items: string[] = [];
          @observable config: { mode?: string } = {};
        }
        Cp1Child.define("cp1-child");
      `,
      "cp1-host/cp1-host.html": `<template>
        <div class="surface" data-empty="" data-title="{{vm.brief.title}}" data-sub="{{vm.brief.subtitle}}" data-badge="{{vm.brief.badge}}">
          <input w-ref={fieldRef} type="text" name="q" disabled="" />
          <a class="home-link" href="/">Root</a>
          <a class="search-link" href="./search?a=1&b=2">Search</a>
          <a class="query-link" href="https://x.test/?a=1&b=2">Query</a>
          <svg class="ic" width="16" height="16" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true"><path d="M1 2" fill="none" /><use href="/icons.svg#mail"></use></svg>
          <svg class="fo-svg"><foreignObject><input class="fo-input" type="text" disabled="" /></foreignObject><rect class="fo-rect" data-a="" /></svg>
          <math class="eq"><mrow><mi class="var">x</mi><mo>=</mo><mn>1</mn></mrow></math>
          <cp1-child w-ref={childRef} :items="{{items}}" :config="{{cfg}}"></cp1-child>
          <span class="deep-val">{{vm.meta.deep.label}}</span>
          <p class="pb-row"><span>{{k1}}</span><span>{{k2}}</span><span>{{k3}}</span><span>{{k4}}</span></p>
          <if condition="open"><div class="dd-box" w-ref={innerRef}><em>{{d1}}</em><em>{{d2}}</em><em>{{d3}}</em></div></if>
        </div>
      </template>`,
      "cp1-host/cp1-host.ts": `
        import { WebUIElement, observable } from "@microsoft/webui-framework";
        export class Cp1Host extends WebUIElement {
          fieldRef?: HTMLInputElement;
          childRef?: HTMLElement & { items: string[]; config: { mode?: string } };
          innerRef?: HTMLElement;
          @observable items: string[] = [];
          @observable cfg: { mode?: string } = {};
          @observable vm: {
            brief?: { title?: string; subtitle?: string; badge?: string };
            meta?: { deep?: { label?: string } };
          } = {};
          @observable k1 = "";
          @observable k2 = "";
          @observable k3 = "";
          @observable k4 = "";
          @observable open = true;
          @observable d1 = "";
          @observable d2 = "";
          @observable d3 = "";
          protected override hydratedCallback(): void {
            (window as Record<string, unknown>).__CP1_HOST__ = this;
          }
        }
        Cp1Host.define("cp1-host");
      `,
    },
  });

  // Verify the compiler actually emitted compacted HTML5 template strings in AOT output.
  const compiledHostJs = Object.values(dual.jsClientFiles).find((c) => c.includes("cp1-host")) ?? "";
  assert.ok(compiledHostJs.includes("class=surface"), "expected compacted unquoted class=surface");
  assert.ok(compiledHostJs.includes("data-empty"), "expected compacted empty data-empty attr");
  assert.ok(compiledHostJs.includes("type=text name=q disabled>"), "expected compacted void <input>");
  assert.ok(compiledHostJs.includes('href=\\"/\\"') || compiledHostJs.includes('href="/"'), "expected preserved quotes on trailing-slash href");
  assert.ok(compiledHostJs.includes("data-a/>"), "expected preserved SVG self-closing <rect>");

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));

  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__CP1_HOST__));

    const res = await page.evaluate(async (init) => {
      const serializeTree = (root) => {
        const walk = (n) => {
          if (n.nodeType === 3) return { t: 3, v: n.data };
          if (n.nodeType === 1) {
            const attrs = [...n.attributes]
              .map((a) => [a.name, a.value])
              .sort((a, b) => a[0].localeCompare(b[0]));
            return {
              t: 1,
              tag: n.localName,
              ns: n.namespaceURI,
              attrs,
              ch: [...n.childNodes].map(walk).filter(Boolean),
            };
          }
          return null;
        };
        return [...root.childNodes].map(walk).filter(Boolean);
      };

      const readCompiledCases = (root) => ({
        svgUseNs: root.querySelector("use")?.namespaceURI,
        svgUseHref: root.querySelector("use")?.getAttribute("href"),
        homeHref: root.querySelector(".home-link")?.getAttribute("href"),
        searchHref: root.querySelector(".search-link")?.getAttribute("href"),
        queryHref: root.querySelector(".query-link")?.getAttribute("href"),
        emptyAttr: root.querySelector(".surface")?.getAttribute("data-empty"),
        foInputNs: root.querySelector(".fo-input")?.namespaceURI,
        foInputDisabled: root.querySelector(".fo-input")?.disabled,
        rectNs: root.querySelector(".fo-rect")?.namespaceURI,
        rectEmptyAttr: root.querySelector(".fo-rect")?.getAttribute("data-a"),
        mathNs: root.querySelector("math")?.namespaceURI,
        mathMiNs: root.querySelector("math mi")?.namespaceURI,
        mathText: root.querySelector("math")?.textContent,
      });

      // 1. Compare REAL Rust SSR DOM against REAL `html_compact.rs`-compiled client mount
      //    for identical initial state across every element, attribute, text, and namespaceURI.
      const host = window.__CP1_HOST__;
      const freshInitial = document.createElement("cp1-host");
      Object.assign(freshInitial, structuredClone(init));
      document.body.appendChild(freshInitial);
      await freshInitial.$whenRendered();
      const ssrTree = serializeTree(host.querySelector(".surface"));
      const compiledTree = serializeTree(freshInitial.querySelector(".surface"));
      const ssrVsCompiledTreeEqual = JSON.stringify(ssrTree) === JSON.stringify(compiledTree);
      const ssrCompiledCases = readCompiledCases(host);
      const freshInitialCompiledCases = readCompiledCases(freshInitial);
      freshInitial.remove();

      // 2. Verify SSR hydration via `_db` refs tuple, `:prop` prime, and client mount clone!
      const ssrChildLen = host.childRef?.querySelector("span")?.textContent;
      const ssrChildMode = host.childRef?.querySelector(".child-box")?.getAttribute("data-mode");
      const ssrRefsOk = host.fieldRef?.tagName === "INPUT"
        && host.fieldRef.disabled === true
        && host.childRef?.localName === "cp1-child"
        && host.innerRef?.className === "dd-box";

      // 3. Mutate 2-hop `_o1`/`_po`, 4-seg `_ob`, `_pb`, `_dd` descent, `:prop`, and toggle `<if>`!
      host.items = ["a", "b", "c", "d"];
      host.cfg = { mode: "expanded" };
      host.vm = {
        brief: { title: "Updated", subtitle: "Sub2", badge: "HOT" },
        meta: { deep: { label: "Deep-2" } },
      };
      host.k1 = "X";
      host.k4 = "Z";
      host.d1 = "Eins";
      host.d3 = "Drei";
      await host.$whenRendered();
      const updated = {
        childLen: host.childRef?.querySelector("span")?.textContent,
        childMode: host.childRef?.querySelector(".child-box")?.getAttribute("data-mode"),
        title: host.querySelector(".surface")?.getAttribute("data-title"),
        sub: host.querySelector(".surface")?.getAttribute("data-sub"),
        badge: host.querySelector(".surface")?.getAttribute("data-badge"),
        deep: host.querySelector(".deep-val")?.textContent,
        pb: [...host.querySelectorAll(".pb-row span")].map((s) => s.textContent),
        dd: [...host.querySelectorAll(".dd-box em")].map((s) => s.textContent),
        ...readCompiledCases(host),
      };

      // Toggle `<if>` off -> `innerRef` must clear cleanly via `_db` refs teardown, then back on!
      host.open = false;
      await host.$whenRendered();
      const refCleared = host.innerRef === undefined;
      host.open = true;
      await host.$whenRendered();
      const refRestored = host.innerRef?.className === "dd-box";

      // Client-side fresh mount (exercises `_bm` with compacted HTML5, refs tuple, and `:prop`)!
      const fresh = document.createElement("cp1-host");
      fresh.items = ["one"];
      fresh.cfg = { mode: "fresh" };
      fresh.vm = { brief: { title: "Fresh", subtitle: "FSub", badge: "F" }, meta: { deep: { label: "DF" } } };
      fresh.k1 = "1"; fresh.k2 = "2"; fresh.k3 = "3"; fresh.k4 = "4";
      fresh.open = true;
      fresh.d1 = "A1"; fresh.d2 = "A2"; fresh.d3 = "A3";
      document.body.appendChild(fresh);
      await fresh.$whenRendered();
      const freshCheck = {
        refOk: fresh.fieldRef?.tagName === "INPUT" && fresh.innerRef?.className === "dd-box",
        childMode: fresh.childRef?.querySelector(".child-box")?.getAttribute("data-mode"),
        childLen: fresh.childRef?.querySelector("span")?.textContent,
        deep: fresh.querySelector(".deep-val")?.textContent,
        ...readCompiledCases(fresh),
      };
      fresh.remove();

      return {
        ssrVsCompiledTreeEqual,
        ssrCompiledCases,
        freshInitialCompiledCases,
        ssrChildLen,
        ssrChildMode,
        ssrRefsOk,
        updated,
        refCleared,
        refRestored,
        freshCheck,
      };
    }, initialState);

    const expectedCompiledCases = {
      svgUseNs: "http://www.w3.org/2000/svg",
      svgUseHref: "/icons.svg#mail",
      homeHref: "/",
      searchHref: "./search?a=1&b=2",
      queryHref: "https://x.test/?a=1&b=2",
      emptyAttr: "",
      foInputNs: "http://www.w3.org/1999/xhtml",
      foInputDisabled: true,
      rectNs: "http://www.w3.org/2000/svg",
      rectEmptyAttr: "",
      mathNs: "http://www.w3.org/1998/Math/MathML",
      mathMiNs: "http://www.w3.org/1998/Math/MathML",
      mathText: "x=1",
    };

    assert.equal(
      res.ssrVsCompiledTreeEqual,
      true,
      "Chromium DOM from compiled html_compact.rs output must be 100% identical to Rust SSR DOM",
    );
    assert.deepEqual(res.ssrCompiledCases, expectedCompiledCases);
    assert.deepEqual(res.freshInitialCompiledCases, expectedCompiledCases);
    assert.equal(res.ssrChildLen, "2");
    assert.equal(res.ssrChildMode, "compact");
    assert.equal(res.ssrRefsOk, true);
    assert.deepEqual(res.updated, {
      childLen: "4",
      childMode: "expanded",
      title: "Updated",
      sub: "Sub2",
      badge: "HOT",
      deep: "Deep-2",
      pb: ["X", "B", "C", "Z"],
      dd: ["Eins", "Two", "Drei"],
      ...expectedCompiledCases,
    });
    assert.equal(res.refCleared, true);
    assert.equal(res.refRestored, true);
    assert.deepEqual(res.freshCheck, {
      refOk: true,
      childMode: "fresh",
      childLen: "1",
      deep: "DF",
      ...expectedCompiledCases,
    });
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("Derived routeLoaders runtime parity: generated routes.client.mjs _bL()/_j joining, ancestor chains, and single-loader reuse", async () => {
  const { buildWebuiProtocol } = await loadWorkspaceWebui();
  const cleanups = [];

  const evalGeneratedRoutes = async (files) => {
    const tmp = await mkdtemp(resolve(os.tmpdir(), "webui-routes-eval-"));
    cleanups.push(() => rm(tmp, { force: true, recursive: true }));
    const srcDir = resolve(tmp, "src");
    await mkdir(srcDir, { recursive: true });
    for (const [rel, content] of Object.entries(files)) {
      const full = resolve(srcDir, rel);
      await mkdir(dirname(full), { recursive: true });
      await writeFile(full, content, "utf8");
    }
    const built = buildWebuiProtocol({
      appDir: srcDir,
      entry: "index.html",
      css: "style",
      dom: "light",
      plugin: "webui",
    });
    const routesCode = built.jsClientFiles?.["aot/routes.client.mjs"];
    assert.ok(routesCode, "expected generated aot/routes.client.mjs");

    const events = [];
    globalThis.__WEBUI_ROUTE_TEST_LOG__ = events;

    const stubRuntimePath = resolve(tmp, "stub-runtime.mjs");
    await writeFile(
      stubRuntimePath,
      `export function _rb(fn) { globalThis.__WEBUI_ROUTE_TEST_LOG__.push("batch:start"); fn(); globalThis.__WEBUI_ROUTE_TEST_LOG__.push("batch:end"); }\n`,
      "utf8",
    );

    const aotRoutesDir = resolve(tmp, "aot", "routes");
    await mkdir(aotRoutesDir, { recursive: true });
    for (const relPath of Object.keys(built.jsClientFiles)) {
      if (relPath.startsWith("aot/routes/") && relPath.endsWith(".client.mjs")) {
        const slug = relPath.slice("aot/routes/".length, -".client.mjs".length);
        await writeFile(
          resolve(tmp, relPath),
          `globalThis.__WEBUI_ROUTE_TEST_LOG__.push(${JSON.stringify(`import:${slug}`)});\nexport const routePath = ${JSON.stringify(slug)};\nexport function registerRoute() { globalThis.__WEBUI_ROUTE_TEST_LOG__.push(${JSON.stringify(`register:${slug}`)}); }\n`,
          "utf8",
        );
      }
    }

    const rewritten = routesCode.replace(
      /["']@microsoft\/webui-framework\/aot-runtime\.js["']/,
      JSON.stringify(pathToFileURL(stubRuntimePath).href),
    );
    const routesFile = resolve(tmp, "aot", "routes.client.mjs");
    await writeFile(routesFile, rewritten, "utf8");

    const mod = await import(`${pathToFileURL(routesFile).href}?t=${Date.now()}`);
    return { mod, events };
  };

  try {
    // 1. Nested routes: `./profile` -> `/account/profile`, absolute `/settings` -> `/settings`,
    //    dynamic `/users/:id`, and ancestor+leaf chain loading.
    const nested = await evalGeneratedRoutes({
      "index.html": `<!DOCTYPE html><html><body>
        <route path="/account" component="account-shell">
          <route path="./profile" component="profile-view"></route>
          <route path="/settings" component="settings-view"></route>
        </route>
        <route path="/users/:id" component="user-detail"></route>
      </body></html>`,
      "account-shell.html": `<template><section class="acct"><outlet></outlet></section></template>`,
      "account-shell.ts": `export class AccountShell {}`,
      "profile-view.html": `<template><p>{{bio}}</p></template>`,
      "profile-view.ts": `export class ProfileView {}`,
      "settings-view.html": `<template><p>{{theme}}</p></template>`,
      "settings-view.ts": `export class SettingsView {}`,
      "user-detail.html": `<template><h2>{{userName}}</h2></template>`,
      "user-detail.ts": `export class UserDetail {}`,
    });

    const keys = Object.keys(nested.mod.routeLoaders).sort();
    assert.deepEqual(keys, ["/account", "/account/profile", "/settings", "/users/:id"]);
    assert.equal(Object.hasOwn(nested.mod.routeLoaders, "/account/settings"), false);
    assert.equal(Object.hasOwn(nested.mod.routeLoaders, "/account/./profile"), false);

    // Loading `/account/profile` must load and batch-register both ancestor `account` and leaf `account-profile`.
    nested.events.length = 0;
    const profileMod = await nested.mod.routeLoaders["/account/profile"]();
    assert.equal(profileMod.routePath, "/account/profile");
    profileMod.registerRoute();
    assert.deepEqual(nested.events, [
      "import:account",
      "import:account-profile",
      "batch:start",
      "register:account",
      "register:account-profile",
      "batch:end",
    ]);

    // Dynamic `/users/:id` matching via `loadRouteAotClient` loads `users-id`.
    nested.events.length = 0;
    const matched = await nested.mod.loadRouteAotClient("/users/42");
    assert.equal(matched, true);
    assert.deepEqual(nested.events, [
      "import:users-id",
      "batch:start",
      "register:users-id",
      "batch:end",
    ]);

    // 2. Reused layout component (`/a` -> `b` both using `shell-view`): `/a/b` reuses `/a`'s single loader directly.
    const reused = await evalGeneratedRoutes({
      "index.html": `<!DOCTYPE html><html><body>
        <route path="/a" component="shell-view">
          <route path="b" component="shell-view" exact></route>
        </route>
      </body></html>`,
      "shell-view.html": `<template><div class="sh">{{title}}<outlet></outlet></div></template>`,
      "shell-view.ts": `export class ShellView {}`,
    });

    assert.deepEqual(Object.keys(reused.mod.routeLoaders).sort(), ["/a", "/a/b"]);
    assert.equal(
      reused.mod.routeLoaders["/a/b"],
      reused.mod.routeLoaders["/a"],
      "/a/b with empty delta (-1) must reuse parent _l[0] directly",
    );
    reused.events.length = 0;
    const abMod = await reused.mod.routeLoaders["/a/b"]();
    abMod.registerRoute();
    assert.deepEqual(reused.events, ["import:a", "register:a"]);

    // 3. Large route graph (>= 24 routes) exercises derived `_bL()`/`_j` runtime evaluation
    //    with nested `./profile`, absolute `/settings`, dynamic `/users/:id`, and reused `/a/b`.
    const largeFiles = {
      "account-shell.html": `<template><section class="acct"><outlet></outlet></section></template>`,
      "account-shell.ts": `export class AccountShell {}`,
      "profile-view.html": `<template><p>{{bio}}</p></template>`,
      "profile-view.ts": `export class ProfileView {}`,
      "settings-view.html": `<template><p>{{theme}}</p></template>`,
      "settings-view.ts": `export class SettingsView {}`,
      "user-detail.html": `<template><h2>{{userName}}</h2></template>`,
      "user-detail.ts": `export class UserDetail {}`,
      "shell-view.html": `<template><div class="sh">{{title}}<outlet></outlet></div></template>`,
      "shell-view.ts": `export class ShellView {}`,
    };
    const extraRoutes = [];
    for (let i = 0; i < 20; i++) {
      const tag = `extra-page-${i}`;
      extraRoutes.push(`<route path="/section-workspace-${i}/item-${i}" component="${tag}"></route>`);
      largeFiles[`${tag}.html`] = `<template><p>{{v${i}}}</p></template>`;
      largeFiles[`${tag}.ts`] = `export class ExtraPage${i} {}`;
    }
    largeFiles["index.html"] = `<!DOCTYPE html><html><body>
      <route path="/account" component="account-shell">
        <route path="./profile" component="profile-view"></route>
        <route path="/settings" component="settings-view"></route>
      </route>
      <route path="/users/:id" component="user-detail"></route>
      <route path="/a" component="shell-view">
        <route path="b" component="shell-view" exact></route>
      </route>
      ${extraRoutes.join("\n")}
    </body></html>`;
    const large = await evalGeneratedRoutes(largeFiles);
    assert.equal(Object.hasOwn(large.mod.routeLoaders, "/account/profile"), true);
    assert.equal(Object.hasOwn(large.mod.routeLoaders, "/settings"), true);
    assert.equal(Object.hasOwn(large.mod.routeLoaders, "/users/:id"), true);
    assert.equal(Object.hasOwn(large.mod.routeLoaders, "/account/settings"), false);
    assert.equal(Object.hasOwn(large.mod.routeLoaders, "/account/./profile"), false);
    assert.equal(large.mod.routeLoaders["/a/b"], large.mod.routeLoaders["/a"]);
    large.events.length = 0;
    const largeProfile = await large.mod.routeLoaders["/account/profile"]();
    assert.equal(largeProfile.routePath, "/account/profile");
    largeProfile.registerRoute();
    assert.deepEqual(large.events, [
      "import:account",
      "import:account-profile",
      "batch:start",
      "register:account",
      "register:account-profile",
      "batch:end",
    ]);
  } finally {
    delete globalThis.__WEBUI_ROUTE_TEST_LOG__;
    await Promise.all(cleanups.map((fn) => fn()));
  }
});

test("Checkpoint 2 _cl() tuple-collision regression: plain pairs, inline members, and 0 owner shorthand with shared 3-tuples", async () => {
  const { _cl } = await import("../dist/element/dom.js");
  const { requireComponentStyles } = await import("../dist/element/style-catalog.js");

  const sm5 = ["_tier-5", "_tier-5.abc.webui.css", ["comp-x", "comp-y"]];
  const sm6 = ["_tier-6", "_tier-6.def.webui.css", ["comp-z", "comp-w"]];

  // Case 1: plain (id, href) immediately followed by shared 3-tuples `_sm5`, `_sm6`, then owner `(0, href)`
  const s1 = _cl("owner-a", ["comp-a", "comp-a.hash.webui.css", sm5, sm6, 0, "owner-a.hash.webui.css"]);
  assert.doesNotThrow(() => requireComponentStyles(s1));
  assert.deepEqual(s1.closures, { "owner-a": ["comp-a", "_tier-5", "_tier-6", "owner-a"] });
  assert.deepEqual(s1.resources["comp-a"], { kind: "link", href: "comp-a.hash.webui.css" });
  assert.deepEqual(s1.resources["_tier-5"], { kind: "link", href: "_tier-5.abc.webui.css", members: ["comp-x", "comp-y"] });
  assert.deepEqual(s1.resources["_tier-6"], { kind: "link", href: "_tier-6.def.webui.css", members: ["comp-z", "comp-w"] });
  assert.deepEqual(s1.resources["owner-a"], { kind: "link", href: "owner-a.hash.webui.css" });

  // Case 2: plain (id, href, inlineMembers) immediately followed by shared 3-tuple (both 2- and 3-member inline arrays)
  const s2 = _cl("owner-b", [
    "chunk-inline2", "chunk2.hash.webui.css", ["m1", "m2"],
    "chunk-inline3", "chunk3.hash.webui.css", ["m3", "m4", "m5"],
    sm5,
    0, "owner-b.hash.webui.css",
  ]);
  assert.doesNotThrow(() => requireComponentStyles(s2));
  assert.deepEqual(s2.closures, { "owner-b": ["chunk-inline2", "chunk-inline3", "_tier-5", "owner-b"] });
  assert.deepEqual(s2.resources["chunk-inline2"], { kind: "link", href: "chunk2.hash.webui.css", members: ["m1", "m2"] });
  assert.deepEqual(s2.resources["chunk-inline3"], { kind: "link", href: "chunk3.hash.webui.css", members: ["m3", "m4", "m5"] });
  assert.deepEqual(s2.resources["_tier-5"], { kind: "link", href: "_tier-5.abc.webui.css", members: ["comp-x", "comp-y"] });

  // Case 3: owner `(0, href)` immediately followed by shared 3-tuple
  const s3 = _cl("owner-c", [0, "owner-c.hash.webui.css", sm5]);
  assert.doesNotThrow(() => requireComponentStyles(s3));
  assert.deepEqual(s3.closures, { "owner-c": ["owner-c", "_tier-5"] });
  assert.deepEqual(s3.resources["owner-c"], { kind: "link", href: "owner-c.hash.webui.css" });
  assert.deepEqual(s3.resources["_tier-5"], { kind: "link", href: "_tier-5.abc.webui.css", members: ["comp-x", "comp-y"] });

  // ISSUE-002 regression: passing `undefined` (`false || undefined`) to `_cond`/`_ce`/`_pc`
  // must keep `cascade = 0` and forward `descendKey` with `fl = false` (never escalate to full cascade).
  const { _cond, _ce, _pc, _vp } = await import("../dist/element/diff.js");
  const { _evs } = await import("../dist/element/dom.js");
  const calls = [];
  const makeChild = (tag) => ({
    s: undefined,
    n: [],
    rp: [],
    cd: [],
    t: [],
    up(_h, _v, _s, k, rk, fl) { calls.push({ tag, k, rk, fl }); },
  });
  const owner = { cd: [makeChild("c0"), undefined, makeChild("c2")], s: undefined };
  const fakeHost = { $us: false };
  _cond(fakeHost, owner, 0, true, {}, false, undefined, "pane");
  _ce(fakeHost, owner, 0, true, {}, {}, false, undefined, "pane", "pane");
  _pc(fakeHost, owner, { a: true }, 2, false, undefined, [(2 << 2) | 2, "a", {}], "pane");
  assert.deepEqual(calls, [
    { tag: "c0", k: "pane", rk: false, fl: false },
    { tag: "c0", k: "pane", rk: false, fl: false },
    { tag: "c2", k: "pane", rk: false, fl: false },
  ]);

  // Single-listener `_evs` must store listener directly on `view.ls` without allocating a 1-element array.
  const added = [];
  const fakeTarget = { nodeType: 1, addEventListener: (ev, l) => added.push([ev, l]) };
  const listenerHost = { onTap() {}, onOther() {} };
  const singleView = { ls: undefined };
  _evs(listenerHost, singleView, undefined, fakeTarget, [fakeTarget], [0, "click", "onTap", 0, 0]);
  assert.equal(Array.isArray(singleView.ls), false, "single-listener _evs must not allocate an array");
  assert.equal(singleView.ls?.e, "click");
  const multiView = { ls: undefined };
  _evs(listenerHost, multiView, undefined, fakeTarget, [fakeTarget], [
    0, "click", "onTap", 0, 0,
    0, "focus", "onOther", 0, 0,
  ]);
  assert.equal(Array.isArray(multiView.ls), true);
  assert.equal(multiView.ls.length, 2);

  // O(1) cursor `_vp` attaches plan fields directly to `rep` with zero tuple allocation.
  const fakePlan = { v: 1 };
  const fakeSticky = () => true;
  const fakeRep = {};
  const scrollEl = { nodeType: 1 };
  const ret = _vp(fakeRep, [undefined, scrollEl], fakeTarget, [_vp, 0, fakePlan, 1, fakeSticky], 1);
  assert.equal(ret, undefined);
  assert.equal(fakeRep.vp, fakePlan);
  assert.equal(fakeRep.vs, scrollEl);
  assert.equal(fakeRep.vsk, fakeSticky);
});

test("Checkpoint 2 Chromium runtime parity: _ce complementary pairs, _pc table-driven conds, non-adjacent root grouping, child-block _po hoist, and unified _rll", async () => {
  const files = {
    "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><cp2-live></cp2-live><script type="module" src="/app.js"></script></body></html>`,
    "cp2-live/cp2-live.html": `<template>
      <section class="wrap" ?data-has-items="{{vm.items.length > 0}}" ?data-many="{{vm.items.length > 3}}">
        <span class="pa" data-a="{{pane.a}}">{{pane.title}}</span>
        <cp2-leaf :label="{{leafLabel}}"></cp2-leaf>
        <p class="pb" data-b="{{pane.b}}">{{pane.sub}}</p>
        <if condition="pane.mode == 'edit'">
          <div class="edit-box" data-x="{{layout.x}}" data-y="{{layout.y}}">{{layout.z}}</div>
        </if>
        <if condition="pane.mode != 'edit'">
          <span class="read-box">readonly</span>
        </if>
        <if condition="pane.a && pane.b"><b class="both">BOTH</b></if>
        <if condition="!pane.a || !pane.b"><i class="not-both">NOT_BOTH</i></if>
        <if condition="flags.s1"><em class="f1">F1:{{flags.tag}}</em></if>
        <if condition="!flags.s2"><em class="f2">F2_OFF</em></if>
        <if condition="flags.s3"><em class="f3">F3</em></if>
        <if condition="flags.s4"><em class="f4">F4</em></if>
        <if condition="!flags.s5"><em class="f5">F5_OFF</em></if>
        <cp2-sync w-ref={syncChild} :payload="{{syncPayload}}" @ready={onSyncReady()} @a={onNoop()} @b={onNoop()}></cp2-sync>
        <div class="guard-m" ?data-m1="{{vm.mode == 'a'}}" ?data-m2="{{vm.mode == 'b'}}"></div>
      </section>
    </template>`,
    "cp2-live/cp2-live.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class Cp2Live extends WebUIElement {
        syncChild?: HTMLElement;
        syncReadyCount = 0;
        syncRefPresentOnReady = false;
        @observable leafLabel = "Init";
        @observable syncPayload = "init";
        @observable vm = { items: [1, 2], mode: "a" };
        @observable pane = { a: "A", b: "", title: "T0", sub: "S0", mode: "read" };
        @observable layout = { x: "lx0", y: "ly0", z: "lz0" };
        @observable flags = { s1: true, s2: false, s3: false, s4: true, s5: false, tag: "v1" };
        onSyncReady(): void {
          this.syncReadyCount++;
          this.syncRefPresentOnReady = this.syncChild?.localName === "cp2-sync";
        }
        onNoop(): void {}
        protected override hydratedCallback(): void {
          (window as Record<string, unknown>).__CP2_HOST__ = this;
        }
      }
      Cp2Live.define("cp2-live");
    `,
    "cp2-sync/cp2-sync.html": `<template></template>`,
    "cp2-sync/cp2-sync.ts": `
      class Cp2Sync extends HTMLElement {
        private _payload: unknown;
        get payload(): unknown { return this._payload; }
        set payload(v: unknown) {
          this._payload = v;
          this.dispatchEvent(new CustomEvent("ready", { detail: v }));
        }
      }
      if (!customElements.get("cp2-sync")) customElements.define("cp2-sync", Cp2Sync);
    `,
    "cp2-leaf/cp2-leaf.html": `<template><u class="leaf-u">{{label}}</u></template>`,
    "cp2-leaf/cp2-leaf.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class Cp2Leaf extends WebUIElement {
        @observable label = "";
      }
      Cp2Leaf.define("cp2-leaf");
    `,
  };
  const initialState = {
    leafLabel: "SSRLeaf",
    syncPayload: "hydrated-payload",
    vm: { items: [1, 2], mode: "a" },
    pane: { a: "A1", b: "", title: "T1", sub: "S1", mode: "read" },
    layout: { x: "X1", y: "Y1", z: "Z1" },
    flags: { s1: true, s2: false, s3: false, s4: true, s5: false, tag: "t1" },
  };
  const dual = await compileAotApp({
    files,
    componentImports: ["cp2-sync/cp2-sync.ts", "cp2-leaf/cp2-leaf.ts", "cp2-live/cp2-live.ts"],
    initialState,
    dom: "light",
    css: "style",
  });

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));
  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__CP2_HOST__));
    const res = await page.evaluate(async () => {
      const h = window.__CP2_HOST__;
      const snap = () => ({
        hasItems: h.querySelector(".wrap").hasAttribute("data-has-items"),
        many: h.querySelector(".wrap").hasAttribute("data-many"),
        pa: [h.querySelector(".pa").getAttribute("data-a"), h.querySelector(".pa").textContent],
        pb: [h.querySelector(".pb").getAttribute("data-b"), h.querySelector(".pb").textContent],
        leaf: h.querySelector(".leaf-u").textContent,
        edit: h.querySelector(".edit-box")
          ? [
            h.querySelector(".edit-box").getAttribute("data-x"),
            h.querySelector(".edit-box").getAttribute("data-y"),
            h.querySelector(".edit-box").textContent,
          ]
          : null,
        read: Boolean(h.querySelector(".read-box")),
        both: Boolean(h.querySelector(".both")),
        notBoth: Boolean(h.querySelector(".not-both")),
        f1: h.querySelector(".f1")?.textContent ?? null,
        f2: Boolean(h.querySelector(".f2")),
        f3: Boolean(h.querySelector(".f3")),
        f4: Boolean(h.querySelector(".f4")),
        f5: Boolean(h.querySelector(".f5")),
        syncReadyCount: h.syncReadyCount,
        syncRefPresentOnReady: h.syncRefPresentOnReady,
        m1: h.querySelector(".guard-m").hasAttribute("data-m1"),
        m2: h.querySelector(".guard-m").hasAttribute("data-m2"),
      });
      const initial = snap();

      h.leafLabel = "LiveLeaf";
      h.vm = { items: [1, 2, 3, 4], mode: "b" };
      h.pane = { a: "A2", b: "B2", title: "T2", sub: "S2", mode: "edit" };
      h.layout = { x: "X2", y: "Y2", z: "Z2" };
      h.flags = { s1: true, s2: true, s3: true, s4: false, s5: true, tag: "t2" };
      await h.$whenRendered();
      const toggled = snap();

      h.flags = { s1: true, s2: false, s3: false, s4: true, s5: false, tag: "t3" };
      h.pane = { a: "", b: "B3", title: "T3", sub: "S3", mode: "read" };
      await h.$whenRendered();
      const restored = snap();

      return { initial, toggled, restored };
    });

    assert.deepEqual(res.initial, {
      hasItems: true,
      many: false,
      pa: ["A1", "T1"],
      pb: ["", "S1"],
      leaf: "SSRLeaf",
      edit: null,
      read: true,
      both: false,
      notBoth: true,
      f1: "F1:t1",
      f2: true,
      f3: false,
      f4: true,
      f5: true,
      syncReadyCount: 1,
      syncRefPresentOnReady: true,
      m1: true,
      m2: false,
    });
    assert.deepEqual(res.toggled, {
      hasItems: true,
      many: true,
      pa: ["A2", "T2"],
      pb: ["B2", "S2"],
      leaf: "LiveLeaf",
      edit: ["X2", "Y2", "Z2"],
      read: false,
      both: true,
      notBoth: false,
      f1: "F1:t2",
      f2: false,
      f3: true,
      f4: false,
      f5: false,
      syncReadyCount: 1,
      syncRefPresentOnReady: true,
      m1: false,
      m2: true,
    });
    assert.deepEqual(res.restored, {
      hasItems: true,
      many: true,
      pa: ["", "T3"],
      pb: ["B3", "S3"],
      leaf: "LiveLeaf",
      edit: null,
      read: true,
      both: false,
      notBoth: true,
      f1: "F1:t3",
      f2: true,
      f3: false,
      f4: true,
      f5: true,
      syncReadyCount: 1,
      syncRefPresentOnReady: true,
      m1: false,
      m2: true,
    });
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});

test("Inert <template> Chromium DOM parity: SSR hydration, CSR mount, <template> host bindings/refs, sibling ordinals, <if>/<for>, and foreign <svg><template>", async () => {
  const files = {
    "index.html": `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><inert-demo></inert-demo><svg-tpl-demo></svg-tpl-demo><script type="module" src="/app.js"></script></body></html>`,
    "inert-demo/inert-demo.html": `<template shadowrootmode="open">
      <div class="shell">
        <template id="{{tplId}}" data-kind="{{tplKind}}" ?data-active="{{tplActive}}" w-ref={tpl}>
          <div class="row"><span>Static A</span><template><b>Nested Static</b></template><i>Static B</i></div>
        </template>
        <template id="second-static"><p>Second Static</p></template>
        <section class="{{sibClass}}" w-ref={sib}>
          <p class="sib-text">{{sibText}}</p>
          <div class="sib-raw">{{{sibRaw}}}</div>
          <button class="sib-btn" @click={onClick()}>Hit</button>
          <if condition="showExtra">
            <div class="extra"><template><em>Extra Static</em></template><span class="extra-val">{{extraText}}</span></div>
          </if>
          <ul class="items">
            <for each="item in items" key="{{item.id}}">
              <li class="{{item.cls}}"><template><small>Row Static</small></template><strong class="item-label">{{item.label}}</strong></li>
            </for>
          </ul>
        </section>
      </div>
    </template>`,
    "inert-demo/inert-demo.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class InertDemo extends WebUIElement {
        tpl?: HTMLTemplateElement;
        sib?: HTMLElement;
        clicks = 0;
        @observable tplId = "tpl-0";
        @observable tplKind = "card";
        @observable tplActive = false;
        @observable sibClass = "s0";
        @observable sibText = "init";
        @observable sibRaw = "<u>r0</u>";
        @observable showExtra = false;
        @observable extraText = "e0";
        @observable items: Array<{ id: string; cls: string; label: string }> = [];
        onClick(): void {
          this.clicks++;
        }
        protected override hydratedCallback(): void {
          if (!((window as Record<string, unknown>).__INERT_SSR__)) {
            (window as Record<string, unknown>).__INERT_SSR__ = this;
          }
        }
      }
      InertDemo.define("inert-demo");
    `,
    "svg-tpl-demo/svg-tpl-demo.html": `<template>
      <svg class="scene"><template class="svg-tpl"><rect class="{{rectCls}}" /></template><circle class="{{circleCls}}" /></svg>
      <template id="html-tpl"><svg><template><path /></template></svg></template>
      <div class="{{afterCls}}">{{afterText}}</div>
    </template>`,
    "svg-tpl-demo/svg-tpl-demo.ts": `
      import { WebUIElement, observable } from "@microsoft/webui-framework";
      export class SvgTplDemo extends WebUIElement {
        @observable rectCls = "r0";
        @observable circleCls = "c0";
        @observable afterCls = "a0";
        @observable afterText = "t0";
        protected override hydratedCallback(): void {
          if (!((window as Record<string, unknown>).__SVG_TPL_SSR__)) {
            (window as Record<string, unknown>).__SVG_TPL_SSR__ = this;
          }
        }
      }
      SvgTplDemo.define("svg-tpl-demo");
    `,
  };
  const initialState = {
    tplId: "tpl-ssr",
    tplKind: "row",
    tplActive: true,
    sibClass: "sib-ssr",
    sibText: "SSR Text",
    sibRaw: "<em>SSR Raw</em>",
    showExtra: true,
    extraText: "SSR Extra",
    items: [
      { id: "1", cls: "li-1", label: "One" },
      { id: "2", cls: "li-2", label: "Two" },
    ],
    rectCls: "rect-ssr",
    circleCls: "circle-ssr",
    afterCls: "after-ssr",
    afterText: "After SSR",
  };
  const dual = await compileAotApp({
    files,
    componentImports: ["inert-demo/inert-demo.ts", "svg-tpl-demo/svg-tpl-demo.ts"],
    initialState,
    dom: "light",
    css: "style",
    keepClientTemplates: true,
  });

  const server = await startFixtureServer(new Map([
    ["/index.html", { type: "text/html; charset=utf-8", body: dual.ssrHtml }],
    ["/app.js", { type: "text/javascript; charset=utf-8", body: dual.aotJs }],
  ]));
  const chromium = loadChromium();
  const browser = await chromium.launch({ args: CHROMIUM_BENCH_ARGS, headless: true });
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  try {
    await page.goto(`${server.url}/index.html`, { waitUntil: "load" });
    await page.waitForFunction(() => Boolean(window.__INERT_SSR__ && window.__SVG_TPL_SSR__));

    const res = await page.evaluate(async () => {
      const snapInert = (h) => {
        const sr = h.shadowRoot;
        const tpl = sr.querySelector("template");
        const nestedTpl = tpl.content.querySelector("template");
        const sec = sr.querySelector("section");
        return {
          tplRefOk: h.tpl === tpl,
          sibRefOk: h.sib === sec,
          tplId: tpl.id,
          tplKind: tpl.getAttribute("data-kind"),
          tplActive: tpl.hasAttribute("data-active"),
          tplLightChildCount: tpl.childNodes.length,
          tplStaticSpan: tpl.content.querySelector("span")?.textContent ?? null,
          nestedStaticB: nestedTpl?.content.querySelector("b")?.textContent ?? null,
          secondStaticP: sr.querySelector("#second-static")?.content.querySelector("p")?.textContent ?? null,
          sibClass: sec.getAttribute("class"),
          sibText: sr.querySelector(".sib-text").textContent,
          sibRawHtml: sr.querySelector(".sib-raw").firstElementChild?.outerHTML ?? null,
          extraVal: sr.querySelector(".extra-val")?.textContent ?? null,
          extraTplText: sr.querySelector(".extra template")?.content.querySelector("em")?.textContent ?? null,
          items: Array.from(sr.querySelectorAll(".items li")).map((li) => ({
            cls: li.getAttribute("class"),
            label: li.querySelector(".item-label")?.textContent ?? null,
            tplSmall: li.querySelector("template")?.content.querySelector("small")?.textContent ?? null,
          })),
          clicks: h.clicks,
        };
      };
      const snapSvg = (h) => ({
        rectCls: h.querySelector("svg.scene rect")?.getAttribute("class") ?? null,
        circleCls: h.querySelector("svg.scene circle")?.getAttribute("class") ?? null,
        htmlTplInnerPath: Boolean(
          h.querySelector("#html-tpl")?.content.querySelector("svg template path"),
        ),
        htmlTplLightChildren: h.querySelector("#html-tpl")?.childNodes.length ?? -1,
        afterCls: h.querySelector("div")?.getAttribute("class") ?? null,
        afterText: h.querySelector("div")?.textContent ?? null,
      });

      const ssrHost = window.__INERT_SSR__;
      const ssrSvg = window.__SVG_TPL_SSR__;
      const ssrInitial = snapInert(ssrHost);
      const ssrSvgInitial = snapSvg(ssrSvg);

      // Click + reactive updates on SSR-hydrated instances
      ssrHost.shadowRoot.querySelector(".sib-btn").click();
      ssrHost.tplId = "tpl-live";
      ssrHost.tplKind = "grid";
      ssrHost.tplActive = false;
      ssrHost.sibClass = "sib-live";
      ssrHost.sibText = "Live Text";
      ssrHost.sibRaw = "<b>Live Raw</b>";
      ssrHost.showExtra = false;
      ssrHost.items = [
        { id: "2", cls: "li-2-upd", label: "Two+" },
        { id: "3", cls: "li-3", label: "Three" },
      ];
      ssrSvg.rectCls = "rect-live";
      ssrSvg.circleCls = "circle-live";
      ssrSvg.afterCls = "after-live";
      ssrSvg.afterText = "After Live";
      await Promise.all([ssrHost.$whenRendered(), ssrSvg.$whenRendered()]);
      const ssrUpdated = snapInert(ssrHost);
      const ssrSvgUpdated = snapSvg(ssrSvg);

      // Fresh CSR client-mounted instances with the exact same updated state
      const csrHost = document.createElement("inert-demo");
      csrHost.tplId = "tpl-live";
      csrHost.tplKind = "grid";
      csrHost.tplActive = false;
      csrHost.sibClass = "sib-live";
      csrHost.sibText = "Live Text";
      csrHost.sibRaw = "<b>Live Raw</b>";
      csrHost.showExtra = false;
      csrHost.items = [
        { id: "2", cls: "li-2-upd", label: "Two+" },
        { id: "3", cls: "li-3", label: "Three" },
      ];
      const csrSvg = document.createElement("svg-tpl-demo");
      csrSvg.rectCls = "rect-live";
      csrSvg.circleCls = "circle-live";
      csrSvg.afterCls = "after-live";
      csrSvg.afterText = "After Live";
      document.body.append(csrHost, csrSvg);
      await Promise.all([csrHost.$whenRendered(), csrSvg.$whenRendered()]);
      csrHost.shadowRoot.querySelector(".sib-btn").click();
      const csrMounted = snapInert(csrHost);
      const csrSvgMounted = snapSvg(csrSvg);

      // Re-open <if> on CSR instance to confirm <template> inside <if> mounts cleanly
      csrHost.showExtra = true;
      csrHost.extraText = "CSR Extra";
      await csrHost.$whenRendered();
      const csrWithExtra = snapInert(csrHost);

      return {
        ssrInitial,
        ssrUpdated,
        csrMounted,
        csrWithExtra,
        ssrSvgInitial,
        ssrSvgUpdated,
        csrSvgMounted,
      };
    });

    assert.deepEqual(res.ssrInitial, {
      tplRefOk: true,
      sibRefOk: true,
      tplId: "tpl-ssr",
      tplKind: "row",
      tplActive: true,
      tplLightChildCount: 0,
      tplStaticSpan: "Static A",
      nestedStaticB: "Nested Static",
      secondStaticP: "Second Static",
      sibClass: "sib-ssr",
      sibText: "SSR Text",
      sibRawHtml: "<em>SSR Raw</em>",
      extraVal: "SSR Extra",
      extraTplText: "Extra Static",
      items: [
        { cls: "li-1", label: "One", tplSmall: "Row Static" },
        { cls: "li-2", label: "Two", tplSmall: "Row Static" },
      ],
      clicks: 0,
    });
    assert.deepEqual(res.ssrUpdated, {
      tplRefOk: true,
      sibRefOk: true,
      tplId: "tpl-live",
      tplKind: "grid",
      tplActive: false,
      tplLightChildCount: 0,
      tplStaticSpan: "Static A",
      nestedStaticB: "Nested Static",
      secondStaticP: "Second Static",
      sibClass: "sib-live",
      sibText: "Live Text",
      sibRawHtml: "<b>Live Raw</b>",
      extraVal: null,
      extraTplText: null,
      items: [
        { cls: "li-2-upd", label: "Two+", tplSmall: "Row Static" },
        { cls: "li-3", label: "Three", tplSmall: "Row Static" },
      ],
      clicks: 1,
    });
    assert.deepEqual(res.csrMounted, res.ssrUpdated, "CSR mount must match SSR hydrated state 1:1");
    assert.equal(res.csrWithExtra.extraVal, "CSR Extra");
    assert.equal(res.csrWithExtra.extraTplText, "Extra Static");

    assert.deepEqual(res.ssrSvgInitial, {
      rectCls: "rect-ssr",
      circleCls: "circle-ssr",
      htmlTplInnerPath: true,
      htmlTplLightChildren: 0,
      afterCls: "after-ssr",
      afterText: "After SSR",
    });
    assert.deepEqual(res.ssrSvgUpdated, {
      rectCls: "rect-live",
      circleCls: "circle-live",
      htmlTplInnerPath: true,
      htmlTplLightChildren: 0,
      afterCls: "after-live",
      afterText: "After Live",
    });
    assert.deepEqual(res.csrSvgMounted, res.ssrSvgUpdated, "Foreign <svg><template> CSR mount must match SSR 1:1");
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.close();
    await dual.cleanup();
  }
});


