---
title: "Node.js and Bun"
description: "Render with the native npm binding, reuse protocols and prepared state, and choose buffered or host-paced streaming responses."
---

<a id="webui-native-node-module-handler"></a>
<a id="nodejs-bun-and-deno"></a>

# Node.js and Bun

`@microsoft/webui` exposes the Rust renderer through a platform-specific native
addon for Node.js and Bun. Load `protocol.bin` once, reuse the `Protocol`,
and pass JSON state for each render. Buffered output is a UTF-8 `Buffer`.

## Installation

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

```bash
npm install @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
pnpm add @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
yarn add @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
bun add @microsoft/webui
```

</webui-press-tab-panel>
</webui-press-tabs>

Keep optional dependencies enabled so your manager can install the matching native
package. This API needs native-addon support; it is not a browser or
JavaScript-only edge-runtime package. For zero-addon JavaScript runtimes (Node.js,
Bun, and Cloudflare Workers) or direct JS-object rendering without
`JSON.stringify` state crossing, pass `--emit-js-ssr` to `webui build` to emit a
self-contained ESM module (`protocol.ssr.mjs` and `protocol.ssr.d.mts`) directly
from the compiled protocol IR:

```js
import {
  render,
  renderToBytes,
  renderStreaming,
  streamResponse,
  renderPartial,
} from './dist/protocol.ssr.mjs';

const html = render({ title: 'Home', items }, { requestPath: '/items' });
```

The generated module uses no `eval` or `new Function()`, has zero external
runtime dependencies, and matches the Rust handler on buffered renders and
partials (and progressive streaming except for `stateRef`/`stateDelta` checkpoint
modes, which are native-only). Protocols using `<if lazy>` or virtualized `<for>`
repeats are rejected by `--emit-js-ssr` before outputs are written; omit the
flag and use native `Protocol` SSR for those templates. Custom Node build
scripts can also emit `.ssr.mjs` and `.ssr.d.mts` programmatically via
`build({ appDir, emitJsSsr: true })`, `prepared.finish({ emitJsSsr: true })`, or
`emitJsSsr(protocolBytes, options?)` from `@microsoft/webui/build.js` (see
[Programmatic AOT JS SSR codegen](#programmatic-aot-js-ssr-codegen) and the
[build CLI reference](/reference/cli/#webui-build)).

### Choose an entry point

One npm package ships both native addons. Import runtime APIs (`Protocol`,
streaming, and `inspect`) from `@microsoft/webui`. Import compiler and
verification APIs (`build`, `prepareBuild`, `emitJsSsr`, `compileProjection`,
`verifyRuntimeCapabilities`, `assertClientCapabilities`, `createRuntimeDefines`,
`createManualChunks`, `createAdvancedChunks`, `createViteConfig`,
`createRolldownOptions`, and `createEsbuildOptions`) from
`@microsoft/webui/build.js`; the root does not export them. Bundler configs that
consume a pre-generated `--metafile` JSON can import `createManualChunks`,
`createAdvancedChunks`, `createRuntimeDefines`, `createViteConfig`,
`createRolldownOptions`, and `createEsbuildOptions` directly from
`@microsoft/webui/chunks.js` without loading any native addon.

```typescript
import { Protocol } from '@microsoft/webui';
import { build, type BuildOptions } from '@microsoft/webui/build.js';
```

Each entry loads only its own native addon when its API is used. A server that
loads prebuilt protocols does not load the compiler addon. Compiler types,
including `BuildOptions`, `BuildResult`, `PreparedBuild`, and
the `Client*` bundling/projection types, also come from `/build.js`; runtime
types come from the root.

For source builds or custom artifact locations, `WEBUI_ADDON_PATH` selects the
runtime addon (`libwebui_node.dylib`, `libwebui_node.so`, or `webui_node.dll`).
`WEBUI_BUILD_ADDON_PATH` independently selects the compiler variant. Source
builds use the same library filename in a separate `target/node-build` root;
packaged addons are named `webui.node` and `webui-build.node`.
Loading errors are reported by the selected API.
The `webui` CLI is installed from the same package as before.

## Scaffold an application

Node and Bun hosts use native frontend tooling:

```bash
webui init my-app --server node --no-interactive
cd my-app
npm install
webui app check
webui app dev
```

For Bun, select `--server bun` and restore with `bun install`. Native Bun
defaults to Bun for runtime package restoration; native Node defaults to npm.
`--package-manager` can override that choice.

Install the matching [native toolchain](/start/installation#native-toolchain)
separately. Browser bundling and TypeScript checking use native tools, not
Node/esbuild build scripts. These hosts still require their server runtime,
the native addon, a root runtime `package.json`, and `server/http.mjs`.
Application templates and browser sources live in `web/`; `webui.toml`
selects the host. There is no `scripts/` build orchestration.

Use `webui app build` then `webui app start` for production. `webui app build`
automatically verifies bundled client runtime capabilities against the compiled
protocol. Start verifies the recorded host entry and protocol and does not
restore packages or compile. Serve only `dist/public/` as static files. See
[app commands](/reference/cli/#webui-app).

## Examples

<webui-press-tabs>
<webui-press-tab slot="tab" active>Node.js</webui-press-tab>
<webui-press-tab slot="tab">Bun</webui-press-tab>
<webui-press-tab-panel active>

```js
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { Protocol } from '@microsoft/webui';

const protocol = new Protocol(
  readFileSync('./dist/protocol.bin'),
  { plugin: 'webui' },
);

const server = createServer((req, res) => {
  res.writeHead(200, { 'Content-Type': 'text/html' });
  protocol.renderStream(
    { title: 'Home' },
    (chunk) => res.write(chunk),
    { entry: 'index.html', requestPath: req.url },
  );
  res.end();
});

server.listen(3000);
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```ts
import { Protocol } from '@microsoft/webui';

const protocol = Bun.file('./dist/protocol.bin');
const protocolData = Buffer.from(await protocol.arrayBuffer());
const runtimeProtocol = new Protocol(protocolData);

Bun.serve({
  port: 3000,
  fetch(req) {
    const url = new URL(req.url);
    const html = runtimeProtocol.render({ title: 'Home' }, {
      entry: 'index.html',
      requestPath: url.pathname,
    });
    return new Response(html, {
      headers: { 'Content-Type': 'text/html' },
    });
  },
});
```

</webui-press-tab-panel>
</webui-press-tabs>

## API Reference

| API | Description |
|----------|-------------|
| `new Protocol(protocol, options?)` | Decode and index protocol bytes once and bind the selected plugin |
| `Protocol.fromShell(shellBytes, options?)` | Load an opt-in route-split `shell.<hash>.bin` protocol for on-demand shard loading (`prepareShardRoute`, `loadShard`, `evictShard`, `loadedShards`, `setMaxLoadedShards`, `isSharded`, `buildId`); call `route.free()` / `route.release()` (or `using route = ...`) on each `PreparedShardRoute` to release shard reservations deterministically |
| `protocol.render(state, options?)` | Render into a UTF-8 `Buffer` for direct HTTP writes |
| `protocol.prepareState(state)` | Parse an immutable, process-local native state snapshot once |
| `protocol.prepareLocalePack(server)` | Prepare a [compiled server locale](#localized-messages) for reuse across requests |
| `protocol.prepareLocalePackAsync(serverJson)` | Snapshot a JSON string or UTF-8 bytes and prepare a large pack off the event loop |
| `protocol.renderPrepared(state, options?)` | Render a prepared snapshot without serializing or parsing it again |
| `protocol.renderPreparedWithPatch(state, patch, options?)` | Render a prepared snapshot overlaid with a small per-request top-level JSON patch without re-serializing or re-parsing the base snapshot |
| `protocol.renderStream(state, onChunk, options?)` | Render buffered-mode HTML with callbacks coalesced around a 16 KiB target before crossing into JavaScript |
| `protocol.renderStreaming(state, onChunk, options?)` | Render a one-shot [progressive streaming](#progressive-streaming) HTML response synchronously, committing every `<boundary>` inline as `"final"` and invoking `onChunk` with UTF-8 `Buffer` chunks at boundary checkpoints and terminal |
| `protocol.streamResponse(options?)` | Open a host-driven [progressive streaming session](#progressive-streaming) that returns one `Buffer` per host call |
| `protocol.renderPartial(state, entry, requestPath, inventory, localePack?)` | Produce partial-navigation JSON. Pass the document's prepared locale for localized builds, including on warm routes |
| `protocol.tokens()` | Return CSS token names in build order |
| `inspect(protocol)` | Convert protocol to JSON for debugging |
| `partialContentType(accept, options?)` | Negotiate partial-navigation `Content-Type` (`application/json` when accepted for buffered partials; `application/x-ndjson` when `{ streaming: true }` and accepted) |
| `acceptsPartial(accept, options?)` | Return `true` when an `Accept` header accepts a partial response over HTML |
| `createCompressionFilter(fallback?)` | Wrap Express `compression.filter` so `application/x-ndjson` is compressed alongside standard compressible types |
| `isCompressibleContentType(contentType)` | Return `true` for compressible text, JSON, NDJSON, JS, CSS, SVG, XML, and WASM types |
| `isImmutableAssetPath(assetPath, options?)` | Return `true` for compiler-owned hashed `.webui.css` / `.webui.js` chunks or trusted build-emitted `immutableAssets` |
| `createImmutableCacheHeaders(options?)` | Create an `express.static` `setHeaders` callback pre-bound with trusted `immutableAssets` and optional `root` directory |
| `setImmutableCacheHeaders(res, assetPath)` | Set `Cache-Control: public, max-age=31536000, immutable` on compiler-owned immutable WebUI assets; plugs into `express.static({ setHeaders })` |
| `PARTIAL_JSON_CONTENT_TYPE`, `PARTIAL_NDJSON_CONTENT_TYPE`, `IMMUTABLE_CACHE_CONTROL` | Canonical header constants for partial responses and immutable static assets |

Compiler and bundler-helper APIs from `@microsoft/webui/build.js` (with chunk helpers also exported standalone from `@microsoft/webui/chunks.js`):

| API | Description |
|----------|-------------|
| `build(options)` | Build templates into a protocol and (for `plugin: "webui"`) generated client ES modules. Returns `{ protocol, protocolShards?, cssFiles, cssManifest, componentAssetFiles, lazyPackFiles, lazyScriptsModule?, chunkGroups, runtimeFeatures, requiredCapabilities, jsSsr?, jsSsrDeclaration?, jsClientEntry?, jsClientRoutesEntry?, jsClientRouteModules?, jsClientFiles?, metafile?, warnings, stats }` |
| `prepareBuild(options)` | Compile once before client bundling; returns a single-use `PreparedBuild` with `cssManifest`, `chunkGroups`, `runtimeFeatures`, `requiredCapabilities`, `lazyScriptsModule`, pre-projection `lazyPackFiles`, and generated client modules |
| `emitJsSsr(protocolBytes, options?)` | Compile `protocol.bin` bytes (`Uint8Array` or `Buffer`) into `{ code, declaration }` (`.ssr.mjs` and `.ssr.d.mts`) |
| `verifyRuntimeCapabilities(built, options)` | Verify client bundle evidence (`{ metafile }`, `{ modules }`, or `{ sources }`, plus optional `{ checkRuntime, checkHydrate, checkStreaming }`; `{ checkHydrate: false }` opts out when building a client-only bundle with `{ hydrate: false }`) against `built.requiredCapabilities` without throwing |
| `assertClientCapabilities(built, options)` | Verify client bundle evidence against `built.requiredCapabilities` (accepting the same options including `{ checkHydrate: false }`) and throw an actionable error if any required capability or hydration support is missing |
| `compileProjection(input)` | Generate a validated manifest from captured external bundle evidence |
| `createRuntimeDefines(input?, overrides?)` | Build production bundler defines (`__WEBUI_DEV__` and protocol-derived runtime pruning defines) from a `PreparedBuild`, `BuildResult`, or metafile |
| `createEsbuildOptions(input?, options?)` | Build an esbuild options fragment with auto-wired `createRuntimeDefines()` (`{ defines: false }` opts out) |
| `createRolldownOptions(input, options?)` | Build a Rolldown options fragment combining auto-wired `transform.define` (`createRuntimeDefines()`) and `output.codeSplitting` (`createAdvancedChunks()`) |
| `createViteConfig(input, options?)` | Build a Vite config fragment combining auto-wired `createRuntimeDefines()` with Rollup `manualChunks` (or Rolldown `codeSplitting` when `bundler: "rolldown"`) |
| `createManualChunks(input, options?)` | Create a Rollup / Vite `output.manualChunks` function from WebUI `chunkGroups` without crossing `<if lazy>` boundaries |
| `createAdvancedChunks(input, options?)` | Create a Rolldown / Vite 8 `output.codeSplitting` (or `output.advancedChunks`) config from WebUI `chunkGroups` |

### RenderOptions

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `entry` | `string` | `"index.html"` | Fragment ID to start rendering from |
| `localePack` | `PreparedLocalePack` | - | Prepared translations, required when the build has server messages |
| `requestPath` | `string` | `"/"` | URL path to match routes against |
| `nonce` | `string` | - | CSP nonce written onto framework `<script>` and `<style>` elements |
| `headInject` | `string` | - | Raw HTML injected immediately before `</head>` |
| `bodyInject` | `string` | - | Raw HTML injected immediately before `</body>` |
| `styleInventory` | `string` | - | Client style resource inventory (`"<buildId>:<hex>"` or `"<hex>"`) omitting `componentStyles` resources already registered in the current document. Responses rendered with `styleInventory` depend on per-client state and must use `Cache-Control: private` / `no-store` (or `Vary` on the header/cookie carrying it) so shared caches never serve warm HTML to cold clients; never pass `styleInventory` across a fresh full-page navigation from HTTP-cached `.css` files alone, because `link`, `style`, and `module` strategies still need `componentStyles` resource entries registered in the new `Document` |
`state` accepts a JavaScript object (auto-serialized), a pre-stringified JSON
string, or a UTF-8 `Buffer` / `Uint8Array` (borrowed zero-copy across N-API into
a flat JSON tape).

### ProtocolOptions

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `plugin` | `string` | - | Handler plugin bound for the lifetime of the protocol |

## Single-compilation builds

When your client imports generated lazy or component modules, retain one
compilation across bundling. Call `writeModules()` before running your
bundler and `finish()` afterward. Automatic source projection does not
require a manifest:

```typescript
import { prepareBuild } from '@microsoft/webui/build.js';
import { writeFileSync } from 'node:fs';

const prepared = prepareBuild({
  appDir: './src', plugin: 'webui', modulesOut: './.webui',
});
prepared.writeModules();
// Run your browser bundler and publish its outputs to dist.
const result = prepared.finish();
writeFileSync('./dist/protocol.bin', result.protocol);
```

Publish `result.cssFiles` and `result.lazyPackFiles` with the protocol as
described below. `writeModules()` uses `modulesOut`, or `appDir` when omitted,
preserving unchanged generated files and publishing dependencies before their
entry modules. For virtual bundler inputs, read `componentAssetFiles` and
`lazyScriptsModule` instead. `lazyPackFiles` also exposes the prepared payloads;
requested compression measurements are available in the final result.

`prepareBuild()` accepts `BuildOptions`. `finish()` accepts
`projectionManifests`, `projectionManifestObjects`, and `emitJsSsr` (emitting
`result.jsSsr` and `result.jsSsrDeclaration` directly from the retained
protocol), merged with any supplied during preparation. Omitting projection
manifests uses automatic source projection with the WebUI plugin. Supplied proof
is checked for matching hashes and scripted-component coverage before
finalization.
The retained templates/CSS are a snapshot: start a new preparation when editing
them. A `finish()` attempt consumes the handle, even if manifest validation
fails; subsequent methods or getters throw. Native retained data is released
when consumed, or when an abandoned handle is garbage-collected.
`stats.durationMs` counts WebUI preparation and finalization, not time spent
in your client bundler.

## Localized messages

Use `build()` or `prepareBuild().finish()` to get the optional
`i18nManifest` for [localized templates](/learn/directives/signals#localized-messages).
Compile the flat catalogs for a release with `compileLocale()` from the
build entry or [the CLI](/reference/cli/#webui-i18n). Choose fallback
translations before this step. For example, for `{{@files count}}`:

```js
import { build, compileLocale } from '@microsoft/webui/build.js';
import { Protocol } from '@microsoft/webui';

const built = build({ appDir: './src', plugin: 'webui' });
const packs = compileLocale(built.i18nManifest, 'en', {
  files: { '=0': 'No files', one: '{count} file', other: '{count} files' },
});
const protocol = new Protocol(built.protocol, { plugin: 'webui' });
const localePack = protocol.prepareLocalePack(packs.server);
const html = protocol.render({ count: 3 }, { localePack });
```

`prepareLocalePack` accepts the compiled server object, JSON string or
UTF-8 `Buffer` / `Uint8Array`. Loading `server.json` as bytes avoids building
a dictionary in JavaScript. Prepare once per build, release, full locale
and wording variant; bound the number of resident packs. The handle is
process-local and its native storage is shared across requests. Neither
the input bytes nor the JS object need to stay alive.

On a request-time cache miss, prefer
`await protocol.prepareLocalePackAsync(serverBytes)` for a large catalog.
This snapshots the string or bytes before returning, then parses and prepares
the pack on a worker. Share the pending promise for concurrent requests for
the same variant. Use synchronous preparation for small packs or at startup.

Pass `{ localePack }` to `render`, `renderPrepared`, `renderPreparedWithPatch`,
`renderStream`, `renderStreaming` or `streamResponse`. For SPA navigation,
use `protocol.renderPartial(state, entry, requestPath, styleInventory, localePack)`.
For a pinned shard route, use `route.render(state, { localePack })` or
`route.renderPartial(state, styleInventory, localePack)`. You can prepare
the pack from a shell before loading route shards.

Even a one-off render needs a prepared pack if the build has server messages.
A missing or mismatched handle fails before output. Do not pass
`$webui.i18n` in state, `prepareState()`, or stream patches. Host-driven
sessions keep their language across resumes; setting `$webui.bodyEnd` for
one request does not change it.

For [zero-addon JS SSR](#programmatic-aot-js-ssr-codegen), prepare against
the generated module instead of using a native handle. A localized module
accepts the compiled server object or its JSON string:

```js
import * as page from './dist/protocol.ssr.mjs';

const localePack = page.prepareLocalePack(serverJson);
const html = page.render({ count: 3 }, { localePack });
const partial = page.renderPartial({ count: 4 }, 'index.html', '/files', '', { localePack });
```

Use the same module instance for `renderToBytes`, `renderStreaming` and
`streamResponse`. Neither a different module instance nor a native `Protocol`
can use that handle. Use native SSR for templates with `<if lazy>` or
virtualized repeats.

Publish `packs.client` by scope ID. The product owns the loader: it can
return a pack synchronously from boot data, or use its own cache, native
bridge or endpoint. For an entry that exports `i18nScopes`:

```js
import { configureI18n, prepareI18n } from '@microsoft/webui-framework/i18n.js';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { i18nScopes, registerAotClient } from './aot/entry.client.mjs';

const locale = document.documentElement.lang;
configureI18n({
  locale,
  async load(id) {
    const file = id.slice('sha256:'.length);
    const response = await fetch(`/release-17/${locale}/client/${file}.json`);
    if (!response.ok) throw new Error(`Cannot load ${id}: ${response.status}`);
    return response.json();
  },
});
await prepareI18n(i18nScopes);
startRuntime({ client: registerAotClient });
```

Keep the entry's usual styles, static hosts and router options. If only
deferred modules need translations, configure the loader but omit the
entry `i18nScopes` import and preparation. Generated route and lazy
loaders prepare their data before registration. For a standalone
`componentAssetRoots` module, await `prepareI18n(asset.i18nScopes)` if
exported before `asset.register()` and mounting the element.

Repeated preparations share work. A failed load or wrong locale or scope
ID rejects preparation; handle that error before mounting. To release
unused data, call `collectI18n(liveIds)` with a `Set` containing the union
needed by the entry, active and retained routes, open lazy regions,
component assets and pending mounts. It returns the number of released
packs. Skip collection when you cannot prove that union. Registering code
does not pin a translation. Keep the release, locale and wording fixed for
the document; reload to switch languages.

## Programmatic AOT JS SSR codegen

Custom Node build pipelines can generate the zero-addon ESM SSR module
(`.ssr.mjs`) and its matching TypeScript declaration (`.ssr.d.mts`) directly from
`@microsoft/webui/build.js`:

```ts
import { build, emitJsSsr, assertClientCapabilities } from '@microsoft/webui/build.js';

// Option A: emit both files during build()
const built = build({ appDir: './src', plugin: 'webui', emitJsSsr: true });
// built.jsSsr, built.jsSsrDeclaration, built.requiredCapabilities

// Option B: emit from existing protocol.bin bytes
const { code, declaration } = emitJsSsr(built.protocol, {
  plugin: 'webui',
  defaultEntry: 'index.html',
});
```

- **Integrated emission (`emitJsSsr: true`):** Pass `emitJsSsr: true` to
  `build({ appDir, emitJsSsr: true })` or `prepared.finish({ emitJsSsr: true })`
  to generate `result.jsSsr` (the ESM `.ssr.mjs` source string) and
  `result.jsSsrDeclaration` (the `.ssr.d.mts` TypeScript declaration string)
  together. Builds with server messages declare `prepareLocalePack` and
  require `localePack` on renders and streams; unlocalized modules omit them.
- **Standalone emission (`emitJsSsr(protocolBytes, options?)`):** Accepts any
  `Uint8Array` or `Buffer` of compiled `protocol.bin` bytes plus optional
  `{ plugin?: 'webui' | 'none' | null, defaultEntry?: string }` (defaults:
  `plugin: 'webui'`, `defaultEntry: 'index.html'`) and returns
  `{ code, declaration }`.
- Supported for plain SSR (`plugin: 'none'` / `null`) and `plugin: 'webui'`.
  Protocols using `<if lazy>` or virtualized `<for>` repeats are rejected; use
  native `Protocol` SSR for those templates.

## Generated client ES modules (default for `plugin: 'webui'`)

For `plugin: 'webui'`, `build()` and `prepareBuild()` compile component
templates, `<if>`, `<if lazy>`, `<for>`, and routes into code-splittable,
strict CSP and Trusted Types compatible ES modules:

```ts
import { build } from '@microsoft/webui/build.js';

// Emitted by default during build() (and prepareBuild() / finish())
const built = build({ appDir: './src', plugin: 'webui' });
// built.jsClientEntry        -> "aot/entry.client.mjs"
// built.jsClientRoutesEntry  -> "aot/routes.client.mjs" (present when <route> is used)
// built.jsClientRouteModules -> { "/mail/:folderId": ["aot/routes/..."], ... } (ordered, deduplicated route modules for modulepreload wiring)
// built.jsClientFiles        -> Record<relativePath, content>
```

Import `WebUIElement`, `observable`, `attr`, `flush`, `getSSRState`, and
`retainSSRState` directly from `@microsoft/webui-framework`, and start the
runtime from `@microsoft/webui-framework/runtime.js` by passing
`registerAotClient` from `aot/entry.client.mjs` (and for routed apps, pass
`loadRouteAotClient` from `aot/routes.client.mjs` to `router.start()`):

```ts
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { registerAotClient } from './aot/entry.client.mjs';
// For routed apps (when built.jsClientRoutesEntry is emitted), also import:
// import { loadRouteAotClient } from './aot/routes.client.mjs';
import './my-app.ts';

// Routed apps: pass `aotRoutes: loadRouteAotClient` to `router.start(...)`,
// or call `await loadRouteAotClient(location.pathname)` before starting.

// Pass `client: registerAotClient`, the stylesheet installer matching your build's `css` strategy,
// and `staticHosts` when `requiredCapabilities.staticHosts` is true.
startRuntime({ client: registerAotClient, styles: linkStyles, staticHosts, renderCompletion });
```

Optional WebUI features compose via tree-shakeable subpaths:

- **Form-associated custom elements (FACE):** extend `WebUIFormElement` from
  `@microsoft/webui-framework/form.js`.
- **Virtualized `<for>` lists, tables, and 2D grids:** import
  `@microsoft/webui-framework/virtual.js`.
- **Deferred hydration & streaming:** import `@microsoft/webui-framework/lazy-hydration.js`
  (for `w-hydrate="lazy"` / `w-render="lazy"`) and `@microsoft/webui-framework/streaming-runtime.js`
  (for progressive `<boundary>` streaming).
- **`<if lazy>` code-splitting:** `registerAotClient` wires dynamic `import()`
  loaders automatically so each `<if lazy>` region and its child components
  split into separate on-demand ES chunks.
- **Soft navigation (`@microsoft/webui-delivery`):** pass
  `aotRoutes: loadRouteAotClient` (or `withRouteLoaders(loadRouteAotClient, loaders)`
  from `@microsoft/webui-framework/runtime.js` when route component classes are
  code-split) to `startRuntime(...)` and `router.start(...)` so shell and
  initial route hydrate in a single batch and subsequent soft navigations load
  per-route modules on demand.

## Build-time capability verification

Every `build()` and `prepareBuild()` result exposes `requiredCapabilities`
describing which optional `@microsoft/webui-framework` runtime and streaming
subpaths the compiled templates require:

```ts
// built.requiredCapabilities
{
  styles: 'link' | 'light-link' | 'style' | 'module' | null,
  styleStrategies: ('link' | 'light-link' | 'style' | 'module')[],
  staticHosts: boolean,
  streaming: boolean,
  streamingSpans: boolean,
  streamingStyles: boolean,
  streamingStaticHosts: boolean,
}
```

Native `webui app build` checks these capabilities automatically. In custom
bundler pipelines (esbuild, Rollup, Rolldown, Vite, Rspack, or Webpack), verify
your client bundle at build time with `verifyRuntimeCapabilities()` (returns
the check result without throwing) or `assertClientCapabilities()` (throws an
actionable error naming the exact missing imports):

```ts
import {
  assertClientCapabilities,
  build,
  verifyRuntimeCapabilities,
} from '@microsoft/webui/build.js';

const built = build({ appDir: './src', plugin: 'webui' });

// Accepts { metafile }, { modules }, or { sources }, plus optional
// { checkRuntime?: boolean, checkHydrate?: boolean, checkStreaming?: boolean }:
assertClientCapabilities(built, { metafile: clientBundle.metafile });

// When bundling a separate early streaming coordinator entry:
assertClientCapabilities(built, {
  metafile: appBundle.metafile,
  checkStreaming: false,
});
assertClientCapabilities(built, {
  metafile: streamingBundle.metafile,
  checkRuntime: false,
});

// Or inspect programmatically without throwing:
const report = verifyRuntimeCapabilities(built, { modules: bundledModuleIds });
```

### Client runtime capabilities and 1:1 migration equivalents

`@microsoft/webui-framework` has no package-root side effects. Pass only the
capabilities your app uses to `startRuntime()` and `startStreaming()` so unused
engines tree-shake automatically:

**Full-featured `startRuntime()` setup:**

Pass the style installer matching your build's `--css` flag (`link`, `style`, or
`module`), or an array of installers when per-component `.link.css`,
`.style.css`, or `.module.css` overrides mix strategies in one build (include
only the installers listed in `requiredCapabilities.styleStrategies` so unused
CSS engines tree-shake):

```ts
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { registerAotClient } from './aot/entry.client.mjs';
// Match your build's --css flag: linkStyles (styles/link.js),
// lightLinkStyles (styles/light-link.js), inlineStyles (styles/style.js),
// or moduleStyles (styles/module.js).
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

startRuntime({
  client: registerAotClient,
  styles: linkStyles,
  staticHosts,
  renderCompletion,
});
```

Omit unused options to tree-shake bytes:

- `client: registerAotClient` from generated `aot/entry.client.mjs`.
- `styles: linkStyles` (`@microsoft/webui-framework/styles/link.js`) for Shadow + Light `--css link`.
- `styles: lightLinkStyles` (`@microsoft/webui-framework/styles/light-link.js`) for Light-only `--dom light --css link`.
- `styles: inlineStyles` (`@microsoft/webui-framework/styles/style.js`) for `--css style`.
- `styles: moduleStyles` (`@microsoft/webui-framework/styles/module.js`) for `--css module`.
- Omit `styles` for styleless apps or Light DOM SSR-only Link/Style pages where `<head>` owns CSS.
- `staticHosts` (`@microsoft/webui-framework/static-hosts.js`) only when scriptless components mount dynamically in routes, `<if>`, or `<for>`.
- `renderCompletion` (`@microsoft/webui-framework/render-completion.js`) only when calling `$whenRendered()` directly (auto-enabled by `@microsoft/webui-framework/virtual.js` or when the app registers `<if lazy>` regions).
- `renderCompletion: hydrationCompletion` (`@microsoft/webui-framework/hydration.js`) when calling `$whenHydrated()` or standalone `whenHydrated()`.

`startRuntime()` also validates required runtime and style capabilities
immediately at startup and throws an actionable error naming the exact missing
import if a required style strategy is omitted.

**Full-featured `startStreaming()` setup:**

```ts
import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';
import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js';
import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js';
import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js';

startStreaming({
  spans: streamingSpans,
  styles: streamingStyles,
  staticHosts: streamingStaticHosts(() =>
    import('@microsoft/webui-framework/static-hosts.js').then((m) => m.staticHosts()),
  ),
});
```

Omit unused streaming options to tree-shake unused code:

- Bare `startStreaming()` when `<boundary>` is only in the entry document with external `<link>` or no CSS and scripted/native elements.
- `spans: streamingSpans` when `<boundary>` lives inside reusable component templates.
- `styles: streamingStyles` when streaming `--css style` inline stylesheets.
- `staticHosts: streamingStaticHosts(...)` when boundaries stream scriptless custom-element hosts.

`startStreaming()` also fails immediately and loudly at runtime with exact
import instructions if any of these markers or records are encountered without
the matching capability. See [Hydration](/build/hydration#starting-the-runtime).

## Route and lazy-pack chunk grouping

In multi-route applications with per-component dynamic imports, default bundler
code splitting can emit a separate chunk per component and inflate cold network
requests. WebUI derives a bundler-agnostic `chunkGroups` manifest from your
compiled entry, `<route>`, and `<if lazy>` graph:

- Components reachable from the entry page stay in the `entry` group (kept in
  the main entry chunk by default so startup does not gain an extra request).
- Components exclusive to one `<route>` level coalesce into a single `route-*`
  group; multi-route shared components coalesce by exact consumer set into
  `shared-*` groups.
- Components used only inside `<if lazy>` packs stay strictly isolated in
  `lazy-*` (single pack) or `lazy-shared-*` (multiple lazy packs) groups and
  never merge with `entry`, `route`, or eager `shared` chunks.

Pass `prepared.chunkGroups`, `build().chunkGroups`, or a parsed
`webui build --metafile` JSON directly to `createManualChunks()` (Vite /
Rollup) or `createAdvancedChunks()` (Rolldown / Vite 8):

```typescript
// Vite / Rollup (using PreparedBuild before running Vite)
import { prepareBuild, createManualChunks } from '@microsoft/webui/build.js';

const prepared = prepareBuild({
  appDir: './src',
  plugin: 'webui',
  modulesOut: './.webui',
});
prepared.writeModules();

// vite.config.ts / programmatic vite build (Rollup 4.35+):
export const rollupOutput = {
  onlyExplicitManualChunks: true,
  manualChunks: createManualChunks(prepared.chunkGroups),
};
```

> **Rollup note:** Set `onlyExplicitManualChunks: true` alongside
> `manualChunks` so Rollup does not implicitly pull a helper shared between
> startup and a `<if lazy>` pack into the named lazy chunk. (`createAdvancedChunks`
> defaults `includeDependenciesRecursively` to `false` for Rolldown / Vite 8.)

```typescript
// Rolldown / Vite 8 (zero-addon import consuming `webui build --metafile`)
import { readFileSync } from 'node:fs';
import { createAdvancedChunks } from '@microsoft/webui/chunks.js';

const metafile = JSON.parse(readFileSync('./dist/meta.json', 'utf8'));

export const rolldownOutput = {
  codeSplitting: createAdvancedChunks(metafile, { modulesDir: './.webui' }),
};
```

Options shared by both helpers:

| Option | Default | Description |
|--------|---------|-------------|
| `prefix` | `"webui-"` | Prefix prepended to emitted chunk names (use `""` for raw group names) |
| `modulesDir` | `process.cwd()` | Base directory for resolving relative `component.module` entries when `file` is omitted |
| `entryChunk` | `false` | Keep `entry` components in the main entry chunk (`false`), emit `${prefix}entry` (`true`), or name a custom chunk |
| `groupLazyPacks` | `true` | Coalesce co-loaded components within each `<if lazy>` pack into one isolated lazy chunk; `false` leaves lazy components ungrouped while still preventing `fallback` from absorbing them |
| `resolve` | - | Optional `(specifier, importerDir) => string \| undefined \| null` hook for custom bundler aliases; a returned ID is authoritative and skips built-in file/package resolution |
| `conditions` | `["browser", "module", "import", "default"]` | Active `package.json` `exports` conditions used when resolving package specifiers on disk; only the first matching branch is claimed |
| `fallback` | - | (`createManualChunks` only) Fallback callback invoked only for non-WebUI modules such as `node_modules` |
| `includeDependenciesRecursively` | `false` | (`createAdvancedChunks` only) Passed to Rolldown group rules; defaults to `false` so route groups never pull in lazy or cross-route modules |

### Exact proof from an external bundler

For bundle-aware projection without a WebUI-managed bundler, call
`compileProjection(input)` after your bundler emits its final files. Use the
same bundler invocation to capture original source hashes, authored import
edges and their resolutions, final output hashes, and the contributing modules
in each output. Do not recover this evidence by re-resolving imports or
inspecting minified scripts.

#### Example with esbuild

```typescript
import { createHash } from 'node:crypto';
import { mkdir, readFile, realpath, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { build as bundle, version } from 'esbuild';
import {
  compileProjection,
  prepareBuild,
  type ProjectionInput,
} from '@microsoft/webui/build.js';

const framework = '@microsoft/webui-framework';
const project = await realpath(process.cwd());
const keyOf = async (file: string) =>
  path.relative(project, await realpath(file)).replaceAll('\\', '/');
const sha256 = (bytes: Uint8Array) =>
  `sha256:${createHash('sha256').update(bytes).digest('hex')}`;

// 1. Compile templates once and emit any generated browser modules.
const prepared = prepareBuild({
  appDir: path.join(project, 'src'),
  plugin: 'webui',
  modulesOut: path.join(project, '.webui'),
});
prepared.writeModules();

// 2. Bundle with esbuild and capture original pre-transform input hashes.
const inputHashes = new Map<string, string>();
const client = await bundle({
  absWorkingDir: project,
  entryPoints: { index: 'src/index.ts' },
  outdir: 'dist',
  bundle: true,
  format: 'esm',
  splitting: true,
  metafile: true,
  write: false,
  external: [framework],
  plugins: [
    {
      name: 'capture-original-inputs',
      setup(build) {
        build.onLoad({ filter: /\.(?:[cm]?[jt]sx?)$/ }, async ({ path: file }) => {
          const contents = await readFile(file);
          const loader = file.endsWith('tsx') ? 'tsx'
            : file.endsWith('ts') ? 'ts'
            : file.endsWith('jsx') ? 'jsx' : 'js';
          inputHashes.set(await keyOf(file), sha256(contents));
          return { contents, loader };
        });
      },
    },
  ],
});

// 3. Publish exact emitted bytes and record their final hashes and membership.
const inputKeys = new Map<string, string>();
for (const name of Object.keys(client.metafile.inputs)) {
  inputKeys.set(name, await keyOf(path.resolve(project, name)));
}
const outputs = await Promise.all(
  client.outputFiles.map(async (file) => {
    await mkdir(path.dirname(file.path), { recursive: true });
    await writeFile(file.path, file.contents);
    const key = await keyOf(file.path);
    const meta = client.metafile.outputs[key];
    const modules = Object.entries(meta?.inputs ?? {})
      .filter(([, info]) => info.bytesInOutput > 0)
      .map(([name]) => inputKeys.get(name)!);
    return { path: key, hash: sha256(file.contents), modules };
  }),
);

// 4. Compile projection proof and finalize the retained WebUI protocol.
const input: ProjectionInput = {
  schema: 'webui.projection-input/v1',
  project,
  manifestPath: 'dist/webui-projection.json',
  adapter: { name: 'esbuild', bundler: `esbuild@${version}` },
  entries: ['src/index.ts'],
  modules: Object.entries(client.metafile.inputs).map(([name, meta]) => {
    const id = inputKeys.get(name)!;
    return {
      id,
      hash: inputHashes.get(id),
      imports: meta.imports.map((edge) => ({
        specifier: edge.original ?? edge.path,
        resolved: edge.external ? undefined : inputKeys.get(edge.path),
        dynamic: edge.kind === 'dynamic-import',
        external: edge.external,
        packageName: edge.external && (edge.path === framework || edge.path.startsWith(`${framework}/`))
          ? framework : undefined,
      })),
    };
  }),
  outputs,
};

const proof = await compileProjection(input);
const result = prepared.finish({
  projectionManifestObjects: [{ path: proof.manifestPath, manifest: proof.manifest }],
});
await writeFile(path.join(project, 'dist/protocol.bin'), result.protocol);
```

#### Call-site pattern for Rspack

Bundlers such as Rspack or Webpack follow the same `webui.projection-input/v1`
contract from a compilation plugin. Capture pre-transform source hashes as
modules are read, then build and verify the proof after final assets are on
disk:

```javascript
import { writeFile } from 'node:fs/promises';
import { compileProjection } from '@microsoft/webui/build.js';

export function webuiProjectionPlugin({ project, manifestPath }) {
  return {
    name: 'app-rspack-projection',
    apply(compiler) {
      // Collect pre-transform SHA-256 input hashes in your loader/read hook.
      const inputHashes = new Map();

      compiler.hooks.afterEmit.tapPromise('app-rspack-projection', async (compilation) => {
        // Extract canonical project-relative entries, resolved module edges,
        // final emitted asset hashes, and contributing modules from compilation.
        const input = {
          schema: 'webui.projection-input/v1',
          project,
          manifestPath,
          adapter: {
            name: 'app-rspack-adapter',
            bundler: `rspack@${compiler.webpack.rspackVersion}`,
          },
          entries: ['src/index.ts'],
          modules: collectResolvedModules(compilation, inputHashes),
          outputs: collectEmittedOutputs(compilation),
          entryClosures: collectStaticEntryClosures(compilation),
        };
        const proof = await compileProjection(input);
        await writeFile(proof.manifestPath, JSON.stringify(proof.manifest));
      });
    },
  };
}
```

Pass the written manifest to `webui build --plugin=webui --projection-manifest dist/webui-projection.json`,
or pass `{ path: proof.manifestPath, manifest: proof.manifest }` inline to
`prepared.finish({ projectionManifestObjects })`.

#### Input contract notes

Physical IDs and output paths use canonical `/`-separated project-relative keys
(without `.` or `..` segments); use `sha256:` followed by 64 lowercase hex
characters for hashes. Outputs and `manifestPath` must resolve strictly inside
the canonical project root. Physical input modules under `node_modules/` (or
`<dir>/node_modules/` where `<dir>` is canonical inside `project`) may resolve
through a symlinked `node_modules` root (such as in a linked git worktree) or
bounded pnpm virtual-store, workspace, or ancestor `node_modules` package
symlinks; arbitrary outside-workspace symlink targets and multiple physical
module IDs resolving to the same canonical file are rejected.
Use original hashes before transforms and output hashes after all
postprocessing. A virtual input uses a NUL-prefixed ID and can carry original
text instead of a physical hash. Mark non-script assets as opaque, and supply
the bundler's established package identity when using aliases or external
framework imports. `manifestPath` is logical, but its parent directory and all
hashed files must already exist. To enable modulepreload hints, optionally
provide `entryClosures`: each emitted entry path maps to its ordered static
JavaScript dependencies, using the same keys as `outputs`.
The call does not publish files.

## Lazy regions & asset base

[Lazy bodies](/learn/lazy) need no request-time API. For `plugin: 'webui'`,
`build()` and `prepareBuild()` compile every `<if lazy>` region directly into
code-split ES modules in `result.jsClientFiles`, wired automatically through
`aot/entry.client.mjs`. Write `result.jsClientFiles` to `modulesOut` before
bundling your browser entry:

```typescript
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { build } from '@microsoft/webui/build.js';

const result = build({ appDir: './src', plugin: 'webui', modulesOut: './.webui' });
for (const [relPath, content] of Object.entries(result.jsClientFiles ?? {})) {
  const outPath = join('.webui', relPath);
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, content);
}
```

Relative module specifiers in generated client modules start at `modulesOut`,
or at `appDir` when omitted. `componentModules` maps a tag to a module
specifier for a component without a usable `.ts` or `.js` sibling.

To publish Link-mode stylesheets elsewhere, such as a CDN, pass `assetBase`
(ending in `/`) to `build()`, or set it per request in the render state:

```typescript
protocol.render({ ...state, $webui: { assetBase: 'https://cdn.example.com/b123/' } });
```

The request value overrides `assetBase`. Rendering prefixes stylesheet links
with the base and passes it to the browser, which resolves stylesheet paths
against it. Module preload hints keep their paths, because they name your own
scripts. An invalid request value throws before any output is produced.

### Bundler public path

The rendered document head carries the response's base as
`<meta name="webui-asset-base" content="...">`, so your entry can hand it to
your bundler before the WebUI runtime starts so code-split route and lazy
chunks load from the same base. With rspack or webpack, run this first in your
entry module:

```ts
__webpack_public_path__ =
  document.querySelector<HTMLMetaElement>('meta[name="webui-asset-base"]')?.content
  ?? __webpack_public_path__;
```

Static imports run before the statements of the module that imports them, so
if your entry has static imports, put the line in its own module and import
that module first. This steers chunks that the bundler's runtime loads. With
native ES module output, chunks load relative to the entry script's URL
instead, so serve the entry script from the same base.

## Compression and static caching

<webui-blockquote appearance="warning" title="application/x-ndjson is not compressed by default in Express compression()" icon="⚠️">

`@microsoft/webui-delivery`'s `ndjson()` transport sends
`Accept: application/x-ndjson, application/json`. Because `application/x-ndjson`
is not listed as compressible in `mime-db`, Express `compression()` silently
skips compression on any response with `Content-Type: application/x-ndjson`.

1. Return `Content-Type: application/json` for single-record buffered partials
   produced by `protocol.renderPartial()`. `ndjson()` transparently accepts
   `application/json`, and `compression()` compresses it automatically.
2. Reserve `Content-Type: application/x-ndjson` for genuine multi-record
   streaming partials, and configure `compression()` with
   `createCompressionFilter(compression.filter)` so NDJSON responses are
   compressed too.

</webui-blockquote>

### Express configuration

`@microsoft/webui` exports zero-dependency HTTP helpers that load no native
addon and work with Express, Connect, Fastify, or `node:http`:

```javascript
import compression from 'compression';
import express from 'express';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import {
  Protocol,
  createCompressionFilter,
  createImmutableCacheHeaders,
  partialContentType,
} from '@microsoft/webui';

const app = express();
const publicDir = path.resolve('./dist/public');
const protocol = new Protocol(
  readFileSync('./dist/protocol.bin'),
  { plugin: 'webui' },
);
// Optional trusted list of hashed CSS filenames emitted at build time
// (for example when using cssFileNameTemplate: '[name]-[hash].[ext]').
const hashedCssFiles = JSON.parse(
  readFileSync('./dist/immutable-css.json', 'utf8'),
);

// 1. Compress application/x-ndjson alongside mime-db's default compressible types.
app.use(compression({
  filter: createCompressionFilter(compression.filter),
}));

// 2. Serve *.webui.css / *.webui.js chunks and trusted build-emitted hashed
//    cssFiles with Cache-Control: public, max-age=31536000, immutable.
//    Unhashed or unlisted files keep express.static's default revalidation header.
app.use(express.static(publicDir, {
  setHeaders: createImmutableCacheHeaders({
    root: publicDir,
    immutableAssets: hashedCssFiles,
  }),
}));

// 3. Negotiate buffered partial responses as application/json.
app.get('/items/:id', (req, res) => {
  const state = loadItemState(req.params.id);
  const contentType = partialContentType(req.headers.accept);

  if (contentType) {
    const inv = req.get('X-WebUI-Style-Inventory') ?? '';
    const partial = protocol.renderPartial(state, 'index.html', req.path, inv);
    // Partials depend on X-WebUI-Style-Inventory (omitting already-loaded styles),
    // so prevent shared/browser caching or vary on both Accept and X-WebUI-Style-Inventory.
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('Vary', 'Accept, X-WebUI-Style-Inventory');
    res.type(contentType).send(partial);
    return;
  }

  const html = protocol.render(state, {
    entry: 'index.html',
    requestPath: req.path,
  });
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('Vary', 'Accept, X-WebUI-Style-Inventory');
  res.type('html').send(html);
});
```

When a handler genuinely streams multiple NDJSON records (metadata first,
deferred `states` records later), negotiate with `{ streaming: true }`:

```javascript
const contentType = partialContentType(req.headers.accept, { streaming: true });
if (contentType === 'application/x-ndjson') {
  res.setHeader('Content-Type', contentType);
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('Vary', 'Accept, X-WebUI-Style-Inventory');
  // Write metadata line, flush, then write deferred { states: [...] } line(s).
} else if (contentType === 'application/json') {
  // Client accepted application/json (default jsonTransport or higher q-weight).
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('Vary', 'Accept, X-WebUI-Style-Inventory');
  res.type(contentType).send(protocol.renderPartial(state, 'index.html', req.path, inv));
}
```

### Immutable caching for hashed `cssFiles`

Emit content-hashed CSS filenames at build time so stylesheets are safe to
cache immutably:

```javascript
import { writeFileSync } from 'node:fs';
import { build } from '@microsoft/webui/build.js';

// Option A: record emitted hashed CSS filenames as trusted build metadata.
const result = build({
  appDir: './src',
  plugin: 'webui',
  css: 'link',
  cssFileNameTemplate: '[name]-[hash].[ext]',
});
const hashedCssFiles = result.cssFiles.filter((_, index) => index % 2 === 0);
writeFileSync('./dist/immutable-css.json', JSON.stringify(hashedCssFiles));
```

If you prefer zero-config matching without a separate manifest file, use the
WebUI-namespaced template `cssFileNameTemplate: '[name].[hash].webui.[ext]'`
and pass `setImmutableCacheHeaders` directly to `express.static`:

```javascript
import express from 'express';
import { setImmutableCacheHeaders } from '@microsoft/webui';

app.use(express.static('./dist/public', {
  setHeaders: setImmutableCacheHeaders,
}));
```

With `node:http` (without Express), apply `IMMUTABLE_CACHE_CONTROL` using
`isImmutableAssetPath()` or `createImmutableCacheHeaders()`:

```javascript
import {
  IMMUTABLE_CACHE_CONTROL,
  isImmutableAssetPath,
} from '@microsoft/webui';

const cacheControl = isImmutableAssetPath(pathname, {
  immutableAssets: hashedCssFiles,
})
  ? IMMUTABLE_CACHE_CONTROL
  : 'no-cache';
res.setHeader('Cache-Control', cacheControl);
```

Without `immutableAssets`, `isImmutableAssetPath()` matches only compiler-owned
content-addressed paths: `components/<tag>.<16-hex>.webui.js` and
`<name>.<8-hex>.webui.css`. Generic `.css` filenames with hex-looking suffixes
(such as `app-20241101.css`) are never matched heuristically; supply trusted
build metadata in `immutableAssets` (plus `root` for filesystem paths) when
using custom hashed CSS templates like `[name]-[hash].[ext]`. Unhashed
stylesheets, entry scripts, and paths containing `..` return `false`.

## Reusing Protocol

Load `protocol.bin` once and construct one `Protocol` for the lifetime of the
server:

```js
const protocol = new Protocol(
  readFileSync('./dist/protocol.bin'),
  { plugin: 'webui' },
);

const server = createServer((req, res) => {
  const html = protocol.render(getState(req), {
    entry: 'index.html',
    requestPath: req.url,
  });
  res.end(html);
});
```

`Protocol` owns the loaded native artifact. The source `Buffer` can be released
or reused after construction; subsequent renders use the loaded object.

`protocol.render()` returns a UTF-8 `Buffer` so the native allocation can be
passed directly to `response.end()`. Call `.toString('utf8')` only when
JavaScript string operations are required. Use `protocol.renderStream()` when
the HTTP integration can make progress from callbacks; callbacks are batched
rather than invoked for every internal handler write. The callback is
synchronous and its return value is ignored. A `false` result from
`response.write()` cannot pause native rendering or wait for `drain`, so this
API does not provide transport backpressure. Callback exceptions abort the
render immediately and propagate to the caller.

### Reusing immutable state

When one state snapshot is rendered more than once, prepare it alongside the
protocol:

```js
const cachedState = protocol.prepareState(await loadCatalogState());

const server = createServer((_req, res) => {
  res.end(protocol.renderPrepared(cachedState));
});
```

Preparation performs serialization and native JSON parsing once.
`renderPrepared()` and `StreamingSession.start()` / `resume()` reuse the
immutable native state and produce the same bytes as passing plain state for
matching options. Later mutations to the source object are not visible; create
a new prepared state when request data changes.

The opaque handle is process-local and cannot be serialized. It retains the
native state tree until JavaScript garbage collection releases the handle, so
this API trades resident native memory for lower repeated-render CPU and
allocation pressure. Ordinary per-request state should continue to use
`render()`.

### BuildOptions

Import this type from `@microsoft/webui/build.js`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `appDir` | `string` | - | Path to app folder |
| `entry` | `string` | `"index.html"` | Entry file |
| `css` | `"link" \| "style" \| "module"` | `"link"` | CSS delivery strategy |
| `dom` | `"shadow" \| "light"` | `"shadow"` | Fallback for unwrapped components; Light builds retain authored Shadow islands |
| `cssBundle` | `boolean \| CssBundleOptions` | `false` | Merge component stylesheets into shared chunks, or configure declarative `{ tiers, pruneStandalone }`. Superseded standalone Link CSS files are pruned by default (`pruneStandalone: true`). Composes with `css`; rejected with `css: "module"` |
| `cssOrder` | `"pre-order" \| "post-order"` | `"pre-order"` | Light-DOM style closure cascade order (`"post-order"` emits shared leaves/primitives before enclosing components) |
| `lowerCascadeLayers` | `string[]` | `[]` | Opt-in build-time CSS `@layer` lowering order (lowest to highest priority). Sorts layered rules by layer and specificity and lowers selectors via `:where(...)` so zero `@layer` blocks ship to the browser. See constraints below |
| `plugin` | `string` | - | Parser plugin name (see [Plugins](/reference/plugins/) for the available identifiers) |
| `components` | `string[]` | - | External component sources |
| `componentAssetRoots` | `string[]` | - | Root component tags emitted as static `.webui.js` ESM assets |
| `metafile` | `boolean` | `false` | Return the build metafile (component asset graph and bundler-agnostic `chunkGroups`) |
| `componentModules` | `Record<string, string>` | - | Module specifiers keyed by custom element tag, for components without a usable `.ts` or `.js` sibling. Written verbatim in generated client modules |
| `modulesOut` | `string` | `appDir` | Directory you write generated client modules to; relative specifiers start here |
| `projectionManifests` | `string[]` | - | Optional bundle proof paths, checked for exact scripted-component coverage |
| `projectionManifestObjects` | `{ path: string; manifest: unknown }[]` | - | In-memory bundle proof with logical paths for validating files |
| `cssFileNameTemplate` | `string` | `"[name].[ext]"` | Emitted filename template for Link-mode CSS. Tokens: `[name]`, `[hash]`, `[ext]` |
| `assetBase` | `string` | - | Public URL or path ending in `/` that maps to the build output. Stored in the protocol; requests override it with `$webui.assetBase`. See [Asset base](/reference/cli/) |
| `legalComments` | `"inline" \| "none"` | `"inline"` | Preserve legal CSS comments inline, or strip all comments |
| `minify` | `boolean` | `false` | Minify component `.css` files and inline `<style>` tags during build |
| `theme` | `string` | - | Design token theme JSON path or npm package name. Missing required CSS tokens fail the build (literal `var()` fallbacks are exempt) |
| `emitJsSsr` | `boolean` | `false` | Also emit `result.jsSsr` (`.ssr.mjs`) and matching `result.jsSsrDeclaration` (`.ssr.d.mts`) from the compiled protocol in memory |
| `protocolShards` | `boolean \| ProtocolShardOptions` | `false` | Also emit route-split protocol shards (`result.protocolShards`: `outDir`, `shell`, `shards`, `offlineRoutes`, `routeHints`, `manifestJson`, `report`) alongside monolithic `protocol.bin`. Accepts `{ outDir?, sharedStrategy?, routeGroups?, lazyRegions?, offlineRoutes?, splitLazyOverlays? }` |

Unwrapped components default to generated open Shadow roots. Set `dom: "light"`
to make them global Light DOM; authored sole open Shadow roots remain Shadow.
Light CSS uses ordinary selectors, and `:host`, `:host-context`, and
`::slotted` fail with `unsupported-light-css`.

When `lowerCascadeLayers` is non-empty, builds fail explicitly instead of
silently altering CSS Cascade Level 5 precedence when:

- Lowered `@layer` rules span more than one emitted stylesheet in the same CSS
  tree (the Document Light-DOM tree or an isolated `ShadowRoot`), or can load
  after an unlayered stylesheet during SSR, client route navigation, or lazy
  activation (in practice, bundle all layered components for a tree into one
  first-loaded `cssBundle` tier or chunk).
- A layered selector retains residual specificity that cannot be reduced to its
  target floor (for example `:host .title`, `:host:hover`, or `::part(x):hover`).
- A lowered layer contains `!important`, `revert-layer`, nested style rules, an
  anonymous `@layer { ... }`, `@import ... layer(...)`, or an undeclared or
  conflicting `@layer` declaration.

```js
import { build } from '@microsoft/webui/build.js';

const result = build({
  appDir: './src',
  plugin: 'webui',
});
```

When `componentAssetRoots` is set, `componentAssetFiles` contains stable version
4 ESM inputs: one module per asset-owned component plus a thin root entry with
static imports for its closure. Entry-reachable dependencies stay external and
asset-only records are removed from `result.protocol`. Pass these inputs to the
application bundler, which owns final splitting, hashes, public paths, caching,
and delivery. Component assets cannot be combined with `<route>`.

Set `metafile: true` to receive
`result.metafile` when the build emits component assets or lazy packs. The JSON
uses esbuild's `inputs`/`outputs` schema, root `entryPoint` records, and static
`import-statement` edges, so it can be opened directly in an esbuild bundle
analyzer. Its `lazyPacks` array lists every lazy pack, sorted by path, with the
fields above except `fileName` and `content`; see
[Build metafile](/reference/cli/#webui-build).

The WebUI plugin [projects state from source](/build/hydration#build-time-state-projection)
by default, so you can keep your own bundler. The returned protocol is
self-contained, and `render()` does not load projection tooling.

The Node API requires the platform-specific native addon. Addon resolution and
loading errors are returned directly and never trigger a CLI subprocess. Use
the `webui` CLI explicitly when a filesystem-oriented build is preferred.

### BuildStats

| Field | Type | Description |
|-------|------|-------------|
| `durationMs` | `number` | Build time in milliseconds |
| `fragmentCount` | `number` | Total fragments |
| `componentCount` | `number` | Components registered |
| `cssFileCount` | `number` | CSS files produced |
| `protocolSizeBytes` | `number` | Protocol binary size |
| `tokenCount` | `number` | CSS tokens discovered |

## Progressive Streaming

Choose the streaming entry point that matches how your server loads data and
handles transport backpressure:

- **One-shot progressive SSR (`renderStreaming`):** when all request state is
  already in memory and every `<boundary>` commits inline in document order as
  `"final"`. Available on both native `Protocol` (`protocol.renderStreaming()`,
  delivering UTF-8 `Buffer` chunks) and emitted AOT JS modules
  (`renderStreaming()` from `protocol.ssr.mjs`, delivering UTF-8 `Uint8Array`
  or `Buffer` chunks). Flushes are coalesced to committed `<boundary>`
  checkpoints and the terminal record. Like `renderStream()`, `onChunk` runs
  synchronously and its return value is ignored, so it cannot await
  `response.write()` socket backpressure (`drain`) or perform async work between
  boundaries; any exception thrown by `onChunk` aborts rendering immediately and
  rethrows.
- **Host-driven progressive SSR (`streamResponse`):** when your server needs
  shell-first flushing, async data loading per boundary, out-of-order deferral,
  live `update()` patches, or explicit socket backpressure.

```js
// Native @microsoft/webui (Buffer chunks)
res.writeHead(200, {
  'Content-Type': 'text/html; charset=utf-8',
  'X-Accel-Buffering': 'no',
});
protocol.renderStreaming(state, (chunk) => {
  res.write(chunk);
}, { entry: 'index.html', requestPath: req.url });
res.end();
```

```js
// Emitted AOT JS module (Uint8Array / Buffer chunks, no native addon)
import { renderStreaming } from './dist/protocol.ssr.mjs';

res.writeHead(200, {
  'Content-Type': 'text/html; charset=utf-8',
  'X-Accel-Buffering': 'no',
});
renderStreaming(state, (chunk) => {
  res.write(chunk);
}, { entry: 'index.html', requestPath: req.url });
res.end();
```

`renderStream()` (non-progressive buffered HTML chunked at ~16 KiB) and
`renderStreaming()` (progressive `<boundary>` checkpoints) both invoke a
synchronous callback and ignore its return value, so neither can wait for
`response.write()` backpressure. Use `streamResponse()` when the host needs to
pace delivery or wait for boundary data.

`protocol.streamResponse()` (and `streamResponse()` on emitted `.ssr.mjs`)
inverts that. It opens a **session** whose methods return bytes, so your server
owns the socket and backpressure:

```js
const session = protocol.streamResponse({
  entry: 'index.html',
  requestPath: '/',
});

res.writeHead(200, {
  'Content-Type': 'text/html; charset=utf-8',
  'X-Accel-Buffering': 'no',
});

let step = session.start(initialState);
await write(res, step.bytes);

while (!step.done) {
  const boundary = step.boundary;
  if (boundary) {
    const state = await loadBoundaryState(
      boundary.owner,
      boundary.name,
      boundary.key,
    );
    step = session.resume(boundary.instanceId, state, 'final');
  } else {
    step = session.advance();
  }
  await write(res, step.bytes);
}
res.end();

async function write(res, chunk) {
  if (res.write(chunk)) return;
  // An aborted client never emits 'drain', and surfaces as 'close', not
  // 'error' — so waiting on 'drain' alone would hang forever.
  await new Promise((ok, fail) => {
    const done = (error) => {
      res.off('drain', onDrain);
      res.off('close', onClose);
      if (error) fail(error);
      else ok();
    };
    const onDrain = () => done();
    const onClose = () => done(new Error('client disconnected'));
    res.once('drain', onDrain);
    res.once('close', onClose);
  });
}
```

The same shape works behind Express, Fastify, Hapi, or a raw socket. Boundaries
are discovered at runtime through entries, reusable components, conditions, and
the selected route. A boundary-bearing subtree under `<for>` fails the build
with `boundary-in-repeat`; a whole `<for>` may sit inside one boundary.

For a coordinator-only head script, follow the
[bundler-independent delivery contract](/build/hydration#separate-coordinator-and-application-assets).
Configure script URLs through your existing asset handoff; the native
`StreamingSession` does not depend on a bundler or read asset manifests.
The application explicitly calls `startStreaming(options?)` from
`@microsoft/webui-framework/streaming-runtime.js` in its own early entry and registers
that entry with its bundler.
Application registrations may load later, but are required before their
components become interactive.

### StreamingSession

| Member | Description |
|--------|-------------|
| `start(state)` | Return `{ bytes, done, boundary? }` through the first occurrence or terminal; accepts an object, JSON string, UTF-8 bytes, or `PreparedState` |
| `resume(instanceId, state, mode?)` | Return only the targeted occurrence's bytes (inline in-order or out-of-order `<template for>` patch); accepts an object, JSON string, UTF-8 bytes, or `PreparedState` |
| `resumeCurrent(instanceId, mode?)` | Commit the pending or deferred occurrence against the session's retained state without supplying a new state payload |
| `advance()` | Return following parent bytes after a committed occurrence, defer a pending `deferrable` occurrence with its placeholder and flush onward, or emit terminal once all deferred occurrences have resumed |
| `deferredCount()` | Return the number of deferred occurrences still awaiting `resume()` or `resumeCurrent()` |
| `update(instanceId, patch)` | Return projected state bytes for a committed updatable occurrence |

A descriptor contains `instanceId`, `declarationId`, `owner`, `name`, `deferrable`, and an
optional string or numeric `key`. Use those fields to load state, then pass
`instanceId` back to `resume` / `resumeCurrent` (inline in order), or call
`advance()` while `boundary.deferrable` is `true` to defer the occurrence and
resolve it out of order once the shell reaches `body_end`.

Write and flush the boundary-only `resume` result before waiting for more data.
`advance` carries the following parent content; the final step includes the
document tail. `mode` is `"final"` by default or `"updatable"`.

An update never inserts markup or reruns hydration:

```js
const patch = session.update(searchInstanceId, { query: 'webui' });
await write(res, patch);
```

An update may be written between the occurrence's `resume` and `advance`.
Sessions are single-driver and independent. Hold one per in-flight request and
stop driving it after a rendering or transport failure.
