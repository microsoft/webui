# @microsoft/webui

High-performance server-side rendering framework. Compiles HTML templates into a binary protocol at build time and renders them with native speed at runtime - no JavaScript runtime overhead.

> 📖 **Full documentation, tutorials, and playground at [microsoft.github.io/webui](https://microsoft.github.io/webui)**

## Installation

```bash
npm install @microsoft/webui
```

The package automatically installs the correct platform-specific native binary
for your OS and architecture (Windows, macOS, Linux - x64 and arm64).
`@microsoft/webui` loads the handler addon only when used.
`@microsoft/webui/build.js` loads the separate template compiler addon.
One installation includes both, but a rendering server does not load the
compiler or Oxc. Each API surfaces loading errors directly. It never
falls back to a subprocess. Use the `webui` CLI explicitly for filesystem
builds.

## AI coding agents

The package includes `ai.md` and the developer-facing Markdown guides under
`docs/`, all matching the installed version. Install the loader in your project:

```bash
npx skills add microsoft/webui --skill webui-reference
```

Add `--global` to install the loader for your user account across projects.
The loader resolves `@microsoft/webui/ai.md` from your application, including
hoisted installations, then reads only the relevant local guides. Reference
navigation works offline; interactive site features and external links remain
online. Keep `@microsoft/webui` and `@microsoft/webui-framework` at matching
versions. Package upgrades update the reference without reinstalling the skill.
If you installed an older loader before local guide support, reinstall it once
in the same scope.

If `@microsoft/webui` or a requested guide is missing, install the matching
release instead of substituting documentation from the latest website. See
[AI Coding Agents](https://microsoft.github.io/webui/start/installation#ai-coding-agents)
for setup details.

## Quick start

```js
import { build } from "@microsoft/webui/build.js";
import { Protocol } from "@microsoft/webui";

// Build templates into a protocol
const result = build({ appDir: "./src" });

// Decode and index once, then render repeatedly
const protocol = new Protocol(result.protocol, { plugin: "webui" });
const html = protocol.render({ name: "World", items: ["a", "b"] });
console.log(html.toString("utf8"));
```

## API

### `build(options: BuildOptions): BuildResult`

Compiles an application directory of HTML templates into a binary protocol.

```js
const result = build({
  appDir: "./src",        // Path to the template directory
  entry: "index.html",   // Entry file (default: "index.html")
  css: "link",           // CSS strategy: "link", "style", or "module"
  dom: "light",          // Optional: global Light + authored Shadow islands
  cssBundle: true,       // Merge component stylesheets into shared chunks
  plugin: "webui",       // Parser plugin name
  components: [],        // Additional component sources
  componentAssetRoots: ["settings-dialog"], // Static .webui.js asset roots
  metafile: true, // Return the asset graph and lazy pack cost report
  componentModules: { "chart-panel": "@contoso/charts/panel.js" }, // Modules without a .ts/.js sibling
  modulesOut: "./.webui", // Where lazy.webui.js will be written; relative imports start here
  cssFileNameTemplate: "[name]-[hash].[ext]", // CSS/component asset filename template
  assetBase: "https://cdn.example.com/assets/", // Optional public URL or path for the output
  theme: "./themes/brand.json", // Optional design-token theme validation
  emitJsSsr: true,       // Optional: also emit AOT ESM SSR module + declaration in memory
});

// result.protocol  - Buffer containing the compiled protocol
// result.cssFiles  - Array of [filename, content, ...] pairs
// result.componentAssetFiles - Array of [filename, ESM content, ...] pairs
// result.lazyPackFiles - Lazy template packs and shared chunks (`owner === "_shared"`): { fileName, content, path, region, owner, trigger, hash, bytes, brotliBytes?, scripts, stylesheets, sharedPacks, moduleChunks }
// result.lazyScriptsModule - Optional { fileName: "lazy.webui.js", content, declaration: { fileName: "lazy.webui.d.ts", content }, sidecars: [{ fileName, content }] } loader for lazy region scripts
// result.chunkGroups - Bundler-agnostic route and lazy-pack component groups (also exposed on prepareBuild().chunkGroups)
// result.requiredCapabilities - { styles, staticHosts, streaming, streamingSpans, streamingStyles, streamingStaticHosts }
// result.jsSsr / result.jsSsrDeclaration - Optional AOT ESM SSR module (.ssr.mjs) and declaration (.ssr.d.mts) when emitJsSsr: true
// result.metafile - Optional metafile JSON: esbuild-compatible graph plus lazyPacks and chunkGroups
// result.warnings  - Array of non-fatal build advisory diagnostics (including lazy-static-import-defeat, native-control-attribute, and unsupported-condition-operators)
// result.stats     - { durationMs, fragmentCount, componentCount, cssFileCount, protocolSizeBytes, tokenCount }
```

When the application has `<if lazy>` regions, write each `lazyPackFiles` item's
`content` to its `path` under the output directory, and write
`lazyScriptsModule`, its `declaration`, and each entry in
`lazyScriptsModule.sidecars` to `modulesOut`. Import
`lazy.webui.js` before `startRuntime()`. Bare `lazy` is activation-only; use
selective `lazy="idle"` or `$prefetch(path)` to warm without opening a region.
Your bundler owns splitting and public paths. The generated declaration types the import without
`allowJs`. A component's
module is its `.ts` sibling, else its `.js` sibling; `componentModules`
overrides both.

Unwrapped components default to generated open Shadow roots. Set `dom: "light"`
to render unwrapped components as global Light DOM. A sole bare `<template>` is
also an explicit Light wrapper and is unwrapped; a sole
`<template shadowrootmode="open">` remains Shadow in either mode. Light CSS uses
ordinary selectors; `:host`, `:host-context`, and `::slotted` fail with
`unsupported-light-css`.

Static component assets use a root/chunk graph. Entry-reachable dependencies
remain external, dependencies used by one root stay inline, and dependencies
with an identical multi-root consumer set are emitted once as dynamic chunks.
Asset-only records are omitted from `result.protocol`. Component assets cannot
be combined with `<route>`.

When `theme` is provided, every required CSS token must exist in the theme
after local and ancestor custom-property definitions are excluded. A `var()`
usage with a literal fallback (e.g. `var(--brand, #000)`) is exempt. Missing
required tokens fail the build with a structured `missing-theme-token` error.
Misspelled literal-fallback tokens are returned as non-fatal warnings.

### Automatic state projection

With `plugin: "webui"`, `build()` automatically projects state from
component source. Keep your own browser bundler; no bundler plugin or manifest
is required. Unproven components retain full state and report a build warning.

For exact bundle-aware projection, capture your bundler's resolved graph,
original input hashes, final output hashes, and output membership. Compile that
evidence after writing the browser assets:

```js
import { compileProjection, build } from "@microsoft/webui/build.js";

const proof = await compileProjection(graphCapturedByYourBundler);
const result = build({
  appDir: "./src",
  plugin: "webui",
  projectionManifestObjects: [{ path: proof.manifestPath, manifest: proof.manifest }],
});
```

See the [Node integration guide](https://microsoft.github.io/webui/build/integrations/node#exact-proof-from-an-external-bundler)
for the versioned input contract and retained builds.

Projected keys are JavaScript `@observable` and `@attr` property names.
During hydration, an existing SSR host attribute wins over projected `@attr`
state.

### Route and lazy-pack chunk grouping

Use `@microsoft/webui/chunks.js` (zero native-addon dependency) or
`@microsoft/webui/build.js` with `prepareBuild().chunkGroups`,
`build().chunkGroups`, or a parsed `webui build --metafile` JSON to group
co-loaded route and lazy-pack components in Vite / Rollup / Rolldown without
crossing `<if lazy>` boundaries:

```js
import { createManualChunks, createAdvancedChunks } from "@microsoft/webui/chunks.js";

// Vite / Rollup (set onlyExplicitManualChunks: true so shared startup helpers
// are not implicitly pulled into named lazy chunks):
const rollupOutput = {
  onlyExplicitManualChunks: true,
  manualChunks: createManualChunks(prepared.chunkGroups),
};

// Rolldown / Vite 8:
const rolldownOutput = { codeSplitting: createAdvancedChunks(prepared.chunkGroups) };
```

### AOT JS SSR codegen and capability verification

`@microsoft/webui/build.js` also exports standalone `emitJsSsr()` and client
capability verification helpers:

```js
import { build, emitJsSsr, assertClientCapabilities } from "@microsoft/webui/build.js";

const built = build({ appDir: "./src", plugin: "webui", emitJsSsr: true });
const { code, declaration } = emitJsSsr(built.protocol, { plugin: "webui", defaultEntry: "index.html" });
assertClientCapabilities(built, { metafile: clientBundle.metafile });
```

`verifyRuntimeCapabilities(built, options)` and `assertClientCapabilities(built, options)`
accept `{ metafile }`, `{ modules }`, or `{ sources }` (plus optional
`{ checkRuntime, checkHydrate, checkStreaming }`) and verify that bundled
`@microsoft/webui-framework` `startRuntime()` / `startStreaming()` imports match
`built.requiredCapabilities`. See
[Programmatic AOT JS SSR codegen](https://microsoft.github.io/webui/build/integrations/node#programmatic-aot-js-ssr-codegen),
[Build-time capability verification](https://microsoft.github.io/webui/build/integrations/node#build-time-capability-verification),
and [Hydration](https://microsoft.github.io/webui/build/hydration#starting-the-runtime)
for options and 1:1 migration recipes from legacy side-effect imports.

### `new Protocol(protocol: Buffer, options?: ProtocolOptions)`

Decodes and indexes a compiled protocol once. Keep this object for the server
lifetime and use it for all runtime operations.

```js
const protocol = new Protocol(protocolBytes, { plugin: "webui" });
```

`Protocol` owns its decoded native state. The package does not keep a hidden
`WeakMap`, copy the source `Buffer`, or expose render functions that accept
protocol bytes on every request.

### `protocol.render(state: object | string, options?: RenderOptions): Buffer`

Renders state into a UTF-8 Node.js `Buffer`, the canonical buffered result for
direct HTTP, file, or socket writes:

```js
response.end(protocol.render({ title: "Hello" }));
```

Call `.toString("utf8")` explicitly when JavaScript string operations are
required.

### `protocol.prepareState(state)` / `protocol.renderPrepared(state, options?)`

Use an immutable prepared state only when the same snapshot will be rendered
repeatedly, such as a cached page shell or fan-out response:

```js
const state = protocol.prepareState({ title: "Cached" });
response.end(protocol.renderPrepared(state));
```

Preparation performs object serialization and native JSON parsing once.
`renderPrepared()` reuses the parsed native tree and returns bytes identical to
`render()` for the same state and options. The opaque handle is process-local,
cannot be serialized, and does not observe later mutations to the source object.

A prepared state retains its native tree until the handle is garbage-collected.
This trades resident native memory for avoiding repeated stringify/parse work.
Prepare a new snapshot whenever request state changes, and continue to use
`render()` for ordinary per-request state.

### `protocol.renderStream(state, onChunk, options?): void`

Renders buffered-mode HTML with streaming output. Internal handler writes are
coalesced around a 16 KiB target before the callback crosses into JavaScript.
The callback runs synchronously and its return value is ignored. In particular,
`response.write()` returning `false` does not pause native rendering, so this
API does not provide transport backpressure. A thrown callback error aborts
rendering immediately and is rethrown to the caller.

```js
protocol.renderStream(state, (chunk) => {
  response.write(chunk);
});
```

### `protocol.renderStreaming(state, onChunk, options?): void`

Renders a progressive `<boundary>` HTML response in one synchronous call when
all request state is already available. Every `<boundary>` commits inline in
document order as `"final"`, invoking `onChunk` with UTF-8 `Buffer` chunks at
committed boundary checkpoints and the terminal record. Like `renderStream()`,
the callback runs synchronously and ignores its return value, so it cannot await
socket backpressure (`drain`) or perform async work between boundaries; thrown
callback errors abort rendering immediately and rethrow. Emitted AOT JS modules
(`.ssr.mjs`) export a matching `renderStreaming(state, onChunk, options?)`
delivering UTF-8 `Uint8Array` / `Buffer` chunks. See
[Progressive Streaming](https://microsoft.github.io/webui/build/integrations/node#progressive-streaming)
to compare `renderStream()`, `renderStreaming()`, and host-driven
`streamResponse()`.

```js
protocol.renderStreaming(state, (chunk) => {
  response.write(chunk);
}, { entry: "index.html", requestPath: "/" });
```

### `protocol.streamResponse(options?): StreamingSession`

Opens a host-driven progressive session. Unlike `renderStream` and
`renderStreaming`, each session call returns bytes so your server keeps the
socket, async boundary pacing, out-of-order deferral, and backpressure. See
[Progressive Streaming](https://microsoft.github.io/webui/build/integrations/node#progressive-streaming).

```js
const session = protocol.streamResponse({
  entry: 'index.html',
  requestPath: '/',
});

res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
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

| Member | Returns | Description |
|--------|---------|-------------|
| `start(state)` | `StreamStep` | Bytes through the first occurrence or terminal |
| `resume(instanceId, state, mode?)` | `StreamStep` | Only the pending occurrence's bytes through its checkpoint (`'final'` \| `'updatable'`) |
| `advance()` | `StreamStep` | Following parent bytes through the next occurrence or terminal |
| `update(instanceId, patch)` | `Buffer` | Projected state for a committed updatable occurrence |

`StreamStep` contains `bytes`, `done`, and optional
`{ instanceId, declarationId, owner, name, key }`. A descriptor requires
`resume`; no descriptor with `done: false` requires `advance`; `done: true`
means complete. `resume` is boundary-only, while `advance` carries following
parent or tail bytes. No sibling boundary workaround is required. The completed
step already contains tail and terminal bytes. Updates are valid between
`resume` and `advance`, insert no markup, and never rerun hydration. Sessions
are single-driver and independent; hold one per request.

### `inspect(protocol: Buffer): string`

Returns a JSON representation of the protocol for debugging.

```js
const json = inspect(protocol);
console.log(JSON.parse(json));
```

### `protocol.renderPartial(state, entryId, requestPath, inventoryHex): string`

Produces a JSON partial response for client-side navigation, including state, compiled template metadata, and the route chain.

### `protocol.renderComponentTemplates(componentTags, inventoryHex): string`

Renders templates and styles for on-demand component loading (used by `Router.ensureLoaded()`). Returns a JSON string with `componentStyles`, `templates`, and `inventory`. Uses the same inventory bitfield as partial navigation to avoid sending duplicates.

```js
const json = protocol.renderComponentTemplates(["settings-dialog"], inventoryHex);
const { templates, componentStyles, inventory } = JSON.parse(json);
```

### HTTP partial, compression, and immutable cache helpers

`@microsoft/webui` exports zero-dependency HTTP helpers that do not load the
native addon:

- `partialContentType(accept, { streaming? })` and `acceptsPartial(accept, { streaming? })` -
  negotiate partial-navigation responses. Buffered single-record partials
  select `application/json` when accepted (including `ndjson()`'s
  `Accept: application/x-ndjson, application/json`) so standard compression
  middleware compresses them automatically, without violating explicit
  `application/json;q=0`; `application/x-ndjson` is reserved for `{ streaming: true }`.
- `createCompressionFilter(fallback?)` and `isCompressibleContentType(type)` -
  wrap Express `compression.filter` so streaming `application/x-ndjson`
  responses are compressed alongside `mime-db`'s default compressible types.
- `isImmutableAssetPath(assetPath, options?)`, `createImmutableCacheHeaders(options?)`,
  and `setImmutableCacheHeaders(res, assetPath)` - apply
  `Cache-Control: public, max-age=31536000, immutable` (`IMMUTABLE_CACHE_CONTROL`)
  to compiler-owned `_webui/packs/` files, hashed `.webui.css` / `.webui.js`
  chunks, and trusted build-emitted `immutableAssets` (for example with
  `express.static(publicDir, { setHeaders: createImmutableCacheHeaders({ root: publicDir, immutableAssets }) })`).

## CLI

The package also includes the `webui` CLI binary:

```bash
# Build templates to disk
npx webui build ./src --out ./dist

# Start a dev server
npx webui serve ./src --state ./data/state.json --port 3000

# Inspect a compiled protocol
npx webui inspect ./dist/protocol.bin
```

## Platform support

| OS | Architecture | Package |
|---|---|---|
| Windows | x64 | `@microsoft/webui-win32-x64` |
| Windows | arm64 | `@microsoft/webui-win32-arm64` |
| macOS | arm64 | `@microsoft/webui-darwin-arm64` |
| macOS | x64 | `@microsoft/webui-darwin-x64` |
| Linux | x64 | `@microsoft/webui-linux-x64` |
| Linux | arm64 | `@microsoft/webui-linux-arm64` |

Platform-specific packages are installed automatically as optional dependencies.

## License

[MIT](https://github.com/microsoft/webui/blob/main/LICENSE)
