---
title: "WebAssembly"
description: "Build browser WASM bundles and use the parser, loaded Protocol, or progressive streaming session without native host bindings."
---

<a id="webui-webassembly"></a>

# WebAssembly

Build WebUI's `wasm-bindgen` bundles for applications that compile or render in
the browser. Choose the handler for precompiled protocols, the parser for
virtual source files, or both for a playground. These are generated WASM assets,
not the native `@microsoft/webui` npm API.

Ordinary native SSR does not require browser WASM or a browser download of
`protocol.bin`. This integration deliberately moves that work to the client.

## Variants

| Variant | Import path | Exports | Use when |
|---------|-------------|---------|----------|
| Handler | `wasm/handler/webui_wasm_handler.js` | `Protocol` (full SSR, streaming, partial nav) | You already have protocol bytes and need full rendering + streaming + partial navigation |
| Handler Lite (`handler-lite` Cargo feature) | Custom `wasm-pack` build | `Protocol` (`withLocalePack`, `render`, `renderStream`, `tokens`) | You only need buffered SSR + WebUI hydration (with virtual repeat, MPA, lazy, and read-plan projection) |
| Handler Core (`handler-core` Cargo feature) | Custom `wasm-pack` build | `Protocol` (`withLocalePack`, `render`, `renderStream`, `tokens`) | You want the smallest pure buffered SSR + WebUI hydration bundle without optional virtual-SSR, MPA, lazy-region, or narrow read-plan features |
| Parser | `wasm/parser/webui_wasm_parser.js` | `build_protocol` | You need to compile virtual browser files into protocol bytes |
| All | `wasm/all/webui_wasm_all.js` | Parser and handler exports, plus `buildApp` | You need both sides in one module, such as the docs playground |

Use the narrowest bundle your application needs. The handler excludes the
parser and FAST hydration plugins (WASM supports plain SSR or the `'webui'`
plugin only), and the parser excludes the renderer.

## Lazy regions

[Lazy bodies](/learn/lazy) require application-level module generation, so
`build_protocol` rejects templates that contain them. Use
`buildApp(files, entry, options?)` from the combined bundle. `options` is an
optional object:

| Option | Type | Description |
|--------|------|-------------|
| `projectionManifests` | `object[]` | Bundler manifest fragments |
| `dom` | `"shadow" \| "light"` | Unwrapped-component fallback; defaults to `"shadow"` |
| `assetBase` | `string` | Public URL or path ending in `/` for the output. Stored in the protocol; a render can override it with `$webui.assetBase` |
| `componentModules` | `Record<string, string>` | Module specifiers keyed by custom element tag, written verbatim in generated client modules |
| `modulesOut` | `string` | Virtual directory that will receive generated client modules; relative specifiers start here, at the file map root by default |

Unknown options throw. `buildApp` returns
`{ protocol, lazyPackFiles, lazyScriptsModule?, i18nManifest?, warnings }`,
where `protocol` is a `Uint8Array`. WASM builds do not emit external Link CSS files
(they default to `CssStrategy::Style` and support `.style.css` and `.module.css`
overrides while rejecting `.link.css`). Rendering needs no lazy API.

## Building the WASM bundles

```bash
cargo xtask build-wasm
```

The output is generated under `docs/.webui-press/public/wasm/` for the documentation playground and release staging. Rebuild it when Rust code in `webui-wasm`, `webui-parser`, `webui-handler`, or `webui-protocol` changes.

## Handler-only API

Use the handler bundle when the protocol was built elsewhere and loaded as `WUP2` compact binary bytes (`protocol.bin`) in the browser. Existing v1 Protobuf `protocol.bin` files must be rebuilt with the matching `webui build` CLI (stale files fail fast at load time).

```js
import init, { Protocol } from './wasm/handler/webui_wasm_handler.js';

await init();

const protocolBytes = new Uint8Array(await (await fetch('/protocol.bin')).arrayBuffer());
const protocol = new Protocol(protocolBytes, 'webui');
const html = protocol.render(
  '{"title": "Hello"}',
  { entry: 'index.html', requestPath: '/' },
);
```

Keep the `Protocol` instance alive across renders rather than decoding the
same bytes repeatedly.

### `Protocol`

| Method | Description |
|--------|-------------|
| `withLocalePack(serverJson: string): Protocol` | Prepare the compiled server pack and return a new view bound to it |
| `render(stateJson, options?)` | Return complete rendered HTML as a string |
| `renderStream(stateJson, onChunk, options?)` | Invoke callbacks coalesced around a 16 KiB target |
| `streamResponse(entry, requestPath, options?)` | Open a progressive [`StreamingSession`](#streamingsession) returning one `Uint8Array` per call |
| `renderPartial(stateJson, entry, requestPath, inventoryHex)` | Return a complete JSON partial response with active-route projected state |
| `tokens()` | Return CSS token names in build order |
| `free()` | Release this protocol or view when no longer needed |

For a service-worker example that drives a progressive session and prepares
theme CSS at build time, see
[Serverless Architecture](/build/serverless-architecture).

### Prepared locale packs

If the build uses [localized messages](/learn/directives/signals#localized-messages)
on the server, bind a pack before rendering HTML, producing partials or opening
a stream. Use the text of [`server.json`](/reference/cli/#webui-i18n), or
`JSON.stringify(compiled.server)` from the release step's `compileLocale()`.
Do not pass a catalog, a client scope or the entire compiler result.

```js
const view = protocol.withLocalePack(serverJson);
try {
  const html = view.render('{"total":1}', { requestPath: '/mail' });
  const partial = view.renderPartial('{"total":2}', 'index.html', '/mail', '');
} finally {
  view.free();
}
```

Prepare once and reuse the view. `withLocalePack` validates the pack against
the build and throws on stale or malformed input. It shares the decoded
protocol without changing the original view's language. Concurrent documents
can use different views. Cache them by build, wording release, full locale and
variant. The host chooses the matching view for each document; changing its
language requires a new document.

Pass only request data and ordinary host settings to render calls.
`$webui.i18n` is rejected, including in stream start, resume and update data.
`renderStream` uses the same binding as `render`. Each prepared route and
`StreamingSession` keeps its own reference to the selected pack, even after
the originating view or route is freed. Call `free()` on each handle when
finished, including on error or cancellation.

### Route-split protocol sharding

When a build runs with `--protocol-shards` (or `protocolShards` in
`@microsoft/webui/build.js`), the handler bundle can load only the compact shell
and the active route's shards on demand instead of decoding the full
`protocol.bin`:

```js
import init, { Protocol } from './wasm/handler/webui_wasm_handler.js';

await init();

const manifest = await (await fetch('/protocol-shards/shards.json')).json();
const shellBytes = new Uint8Array(await (await fetch(`/${manifest.shell.href}`)).arrayBuffer());
const protocol = Protocol.fromShell(shellBytes, 'webui');
protocol.setMaxLoadedShards(3);

const shardsById = new Map(manifest.shards.map((s) => [s.id, s]));
const route = protocol.prepareShardRoute('index.html', '/mail', 'buffered');
try {
  for (const shardId of route.missingShardIds()) {
    const desc = shardsById.get(shardId);
    const bytes = new Uint8Array(await (await fetch(`/${desc.href}`)).arrayBuffer());
    protocol.loadShard(shardId, bytes);
  }
  route.refresh();
  const html = route.render(stateJson, { nonce });
} finally {
  route.free();
}
```

| API | Description |
|-----|-------------|
| `Protocol.fromShell(shellBytes, plugin?)` | Construct a sharded `Protocol` from `shell.<hash>.bin` |
| `protocol.isSharded()` / `protocol.buildId()` | Check sharded mode and read the build's content `buildId` |
| `protocol.prepareShardRoute(entry, requestPath, mode?)` | Plan and pin required shards for a route (`"buffered"` or `"streaming"`); returns a `PreparedShardRoute` |
| `protocol.loadShard(shardId, shardBytes)` | Verify and load one shard binary (idempotent) |
| `protocol.evictShard(shardId)` / `protocol.loadedShards()` | Evict a resident non-shell shard or inspect loaded shard IDs |
| `protocol.setMaxLoadedShards(cap?)` | Configure an automatic LRU residency cap on non-shell shards |
| `route.requiredShardIds()` / `route.missingShardIds()` / `route.isReady()` | Inspect required and missing non-shell shard IDs |
| `route.refresh()` | Refresh residency after calling `protocol.loadShard()` without rematching |
| `route.render(stateJson, options?)` | Render full HTML with optional `{ nonce, headInject, bodyInject, inventory, styleInventory }` |
| `route.renderPartial(stateJson, styleInventory)` | Render a partial-navigation JSON response |
| `route.streamResponse(options?)` | Open a progressive `StreamingSession` pinned to the prepared route |
| `route.free()` | Release the route handle and its shard reservations |

If an active `<if lazy>` region belongs to an unloaded shard, `render()` or
`renderPartial()` throws an error with `code === 'WEBUI_MISSING_SHARD'` and
`shardId`, `shardName`, `href`, and `fragmentId` properties. In Service Workers,
prefer the standalone
[`@microsoft/webui-delivery/sw-shards.js`](/build/routing#service-worker-protocol-shards)
helper (`createShardedProtocol`), which handles Cache Storage, 1-RTT `routeHints`
boot, speculative `webui:warm-route` prefetch, dynamic retry, and `release()`.

For localized routes, call `withLocalePack` on the shell **before**
`prepareShardRoute`, even if only unloaded shards contain messages. Views of
one shell share shard loads and eviction. With `createShardedProtocol`, return
the bound view from `fromShell` for the selected release and language. For
example, after WASM initialization, given the release's `manifest` and a
release-specific `serverUrl`:

```js
import { createShardedProtocol } from '@microsoft/webui-delivery/sw-shards.js';

const shards = createShardedProtocol({
  manifest,
  Protocol: async () => {
    const response = await fetch(serverUrl);
    if (!response.ok) throw new Error(`Locale pack: HTTP ${response.status}`);
    const serverJson = await response.text();
    return {
      fromShell(bytes, plugin) {
        const shell = Protocol.fromShell(bytes, plugin);
        try {
          return shell.withLocalePack(serverJson);
        } finally {
          shell.free();
        }
      },
    };
  },
});

const html = await shards.renderBuffered('/mail', '{"total":1}');
const partial = await shards.renderPartial('/mail', '{"total":2}');
```

Reuse the manager for that selection and call `await shards.release()` when
retiring it. `precacheToDisk()` covers protocol artifacts only. For offline
worker rendering, cache the matching server pack separately. Offline CSR
needs the document's client scopes, not the server pack.

### `StreamingSession`

`streamResponse()` opens a runtime-discovered session that maps directly onto a
`ReadableStream` controller:

```js
const session = protocol.streamResponse('index.html', '/');

const body = new ReadableStream({
  async start(controller) {
    let step = session.start(JSON.stringify(initialState));
    controller.enqueue(step.bytes);
    while (!step.done) {
      const boundary = step.boundary;
      if (boundary) {
        const state = await loadBoundaryState(
          boundary.owner,
          boundary.name,
          boundary.key,
        );
        step = session.resume(
          boundary.instanceId,
          JSON.stringify(state),
          'final',
        );
      } else {
        step = session.advance();
      }
      controller.enqueue(step.bytes);
    }
    controller.close();
  },
});
```

| Member | Description |
|--------|-------------|
| `start(stateJson)` | Return `{ bytes, done, boundary? }` through the first occurrence or terminal |
| `resume(instanceId, stateJson, mode?)` | Return only the targeted occurrence's bytes (inline in-order or out-of-order `<template for>` patch) |
| `resumeCurrent(instanceId, mode?)` | Commit a pending or deferred occurrence against retained state |
| `advance()` | Return following parent bytes after a commit, defer a pending `deferrable` occurrence with its placeholder, or emit terminal once all deferred occurrences have resumed |
| `deferredCount()` | Return the number of deferred occurrences still awaiting resume |
| `update(instanceId, patchJson)` | Return projected state bytes for an updatable occurrence |

Descriptors contain `instanceId`, `declarationId`, `owner`, `name`, and an
optional string or numeric `key`. A descriptor means `resume`; no descriptor
with `done: false` means `advance`; `done: true` means complete. `resume`
returns only the occurrence and checkpoint so it can be enqueued immediately.
`advance` returns the following parent or tail bytes. An update is valid
between `resume` and `advance`. The
final step's `Uint8Array` includes tail and terminal bytes. The contract is
identical on Node, C FFI, .NET, Go, and Dart.

The example above shows step ordering, not a bounded transport adapter.
For large responses, also handle stream cancellation and consumer backpressure;
enqueuing bytes does not by itself wait for the consumer.

## Parser-only API

Use the parser bundle when browser code needs to compile an in-memory file map into protocol bytes.

```js
import init, { build_protocol } from './wasm/parser/webui_wasm_parser.js';

await init();

const files = {
  'index.html': '<h1>{{title}}</h1>',
  'my-card.html': '<template shadowrootmode="open"><p><slot></slot></p></template>',
  'my-card.css': 'p { color: red; }',
};

const protocolBytes = build_protocol(
  files,
  'index.html',
  [projectionManifest],
  'light',
);
```

### `build_protocol(files, entry, projectionManifests?, dom?)`

Parse virtual files into a WebUI protocol without rendering.

| Parameter | Type | Description |
|-----------|------|-------------|
| `files` | `Record<string, string>` | Map of filenames to content |
| `entry` | `string` | Entry HTML filename |
| `projectionManifests` | `object[]` | Optional bundler manifest fragments |
| `dom` | `"shadow" \| "light"` | Optional unwrapped-component fallback; defaults to `"shadow"` |

Returns `WUP2` compact binary protocol bytes as a `Uint8Array`. Throws on missing entry files, invalid templates, invalid component authoring, or protocol serialization errors.

For [localized templates](/learn/directives/signals#localized-messages),
use `buildApp()` instead of the bytes-only `build_protocol()`. Its
`i18nManifest` describes the server slots, with an empty `client` map.
Use the CLI or Node build for the interactive AOT client graph.
Bind the matching [prepared locale pack](#prepared-locale-packs) on the
handler, including in a Service Worker.

Without manifests, initial and scripted navigation state remain full. With
manifests, WASM applies the shared schema/build-ID validation, fragment merge,
and strict coverage rules. Because virtual WASM builds have no filesystem, they
cannot repeat disk stale-file checks and never analyze JavaScript.

Component discovery follows the virtual file map convention: HTML files with a hyphen in the name are registered as components, such as `my-card.html` for `<my-card>`. Matching `.css` files default to `CssStrategy::Style`; per-component `.style.css` and `.module.css` overrides are supported, while `.link.css` is rejected because WASM builds do not emit external CSS files.

## Combined API

Use the combined bundle when you want parser and handler exports from one module.

```js
import init, { build_protocol, Protocol } from './wasm/all/webui_wasm_all.js';

await init();

const protocolBytes = build_protocol(files, 'index.html');
let html = '';
const protocol = new Protocol(protocolBytes);
protocol.renderStream(stateJson, (chunk) => {
  html += chunk;
}, { entry: 'index.html', requestPath: '/' });
```

The documentation playground imports this combined bundle and uses
`build_protocol` followed by `new Protocol(...)` so it can measure compile and
render time separately.

## Differences from server-side rendering

| Aspect | Server (CLI / Rust / Node) | WASM (Browser) |
|--------|---------------------------|----------------|
| Protocol format | `WUP2` compact binary | `WUP2` binary bytes |
| CSS strategy | Link by default, Style or Module when configured, plus per-component overrides | Style by default for virtual file builds; supports `.style.css` and `.module.css` overrides and rejects `.link.css` |
| File I/O | Filesystem and component discovery sources | Virtual file map |
| Streaming | Supported by native handlers | `Protocol.renderStream()` calls a batched JavaScript callback, and `Protocol.streamResponse()` returns progressive chunks |
| Bundle choice | Native crates/addons | Handler-only, parser-only, or combined WASM |
