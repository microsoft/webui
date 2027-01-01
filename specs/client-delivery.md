# Client delivery and capability contract

This reference separates shared resource publication from navigation policy and
progressive HTML hydration. Public usage lives in the interactivity/routing
guides; `DESIGN.md` owns the high-level browser boundaries.

## Import boundaries

- The framework API entry (`@microsoft/webui-framework`) has no installation
  side effects. `startRuntime(options?)` from
  `@microsoft/webui-framework/runtime.js` is pure-ESM opt-in: calling
  `startRuntime({ client: registerAotClient })` installs only the compiled AOT
  client registry and parser-readiness tracking (0 B of CSS strategy runtime,
  `static-hosts.ts`, or `render-completion.ts`, which is sufficient for
  styleless apps and Light DOM SSR-only Link/Style pages). Callers compose only
  the capabilities they need: `{ client }` (`registerAotClient` from generated
  `aot/entry.client.mjs`), `{ styles }` (the single installer matching the
  build's effective CSS strategy - `lightLinkStyles`, `linkStyles`,
  `inlineStyles`, or `moduleStyles` - or an array of installers when
  per-component style overrides mix strategies, matching
  `requiredCapabilities.styleStrategies`), `{ staticHosts }` from
  `@microsoft/webui-framework/static-hosts.js` for scriptless dormant custom
  elements, and `{ renderCompletion }` for `$whenRendered()` (also installed
  automatically by `@microsoft/webui-framework/virtual.js` and by `<if lazy>`
  owner modules). Repeated startup calls reuse the same installed runtime and
  registration bridge.
- One router owns URL/history and authoritative-chain reconciliation.
  Its constructor takes no configuration. `start()` selects already-configured
  policies once (including `aotRoutes: loadRouteAotClient` from generated
  `aot/routes.client.mjs`); action/preload listeners and selected transports are
  ready before it returns. Reconfiguration while active is rejected. No
  singleton, constructor/start duplication, or hidden optional dynamic import
  remains.
- Lazy regions are not a delivery consumer. Each `<if lazy>` region compiles at
  build time into a bundler-split ES module (`aot/lazy/<slug>.client.mjs`)
  whose dynamic `import()` loader is registered directly by its owning
  component module (`aot/components/<owner>.client.mjs`) without an app-wide
  startup lazy index, JSON template packs, router code, transport code, or an
  NDJSON reader. Compile-time feature gating (`FEATURE_LAZY = 128` in
  `__WEBUI_FEATURES__`) eliminates lazy-loading hooks to 0 B in applications
  that do not use `<if lazy>`.
- JSON partial consumers import style/resource registration but not the NDJSON
  reader. Selecting NDJSON changes content negotiation and makes the decoder
  available before the first response.
- Progressive HTML coordination is a separate opt-in graph. It shares style
  and state data contracts, not route-state framing or navigation cancellation.
- The delivery package has two main-thread tasks — routing and shared resources —
  plus a standalone zero-import Service Worker subpath (`@microsoft/webui-delivery/sw-shards.js`)
  that contributes zero bytes to browser bundles. The `router/preload.js` subpath
  exports the same intent policy as `router.js` without a static dependency on the
  navigation engine; speculative partial requests set `X-WebUI-Prefetch: 1` so
  Service Workers and servers can warm route shards alongside navigation-ready
  partials, and `RoutePreload.warm(path)` emits an optional `webui:warm-route`
  Service Worker hint for explicit programmatic prewarming. Their pure named
  exports do not install features; private implementation-file layout is not the
  public API.

The framework's side-effect allowlist retains every explicit installer,
including streaming failure and resume-hook modules, and excludes pure API modules.
Source-test fixtures containing authored definitions remain side-effectful.
Public-import graph tests use package manifests without source-path aliases;
mixing source and installed runtime aliases can duplicate the renderer.

## Resource readiness and inventory

### Immutable translations

The [i18n contract](i18n.md) defines pack compatibility and readiness.
The delivery layer does not negotiate language or store message programs.
The route index exposes `getRouteI18nScopes(path)` when it has localized
deltas or boundaries. It uses the same path matcher as the code loader.
This reports route dependencies only. A style inventory or a registered
module cannot acknowledge a locale pack. A boundary loader that requires
data must complete successfully even when its custom element is already
defined. Failed preparation must not hide the current route to mount a
pending or error view. Code-only boundaries retain the existing fallback
to an already registered element.

### Style readiness

Publish trusted style resources using the framework's Document-owned style
catalog and readiness bridge. A response `styleInventory` is acknowledged only
after that registration succeeds. CSS readiness retains the selected strategy's
existing native-link and cascade semantics; warming bytes is not permission to
apply unverified CSS.

SSR bootstrap, component assets, lazy region modules, and router responses
share the framework's Document-owned style catalog and installation engine.
Component assets register prepared resources directly; route responses use the
shared registration bridge once normal bootstrap is active. Renderer-independent
consumers keep their wire validation and pre-bootstrap publication behavior;
they do not import a second DOM style engine.

For `--plugin webui`, `#webui-data`, JSON partials, NDJSON partials, and
streaming checkpoints carry `buildId`, `componentStyles`, `styleInventory`,
`chain`, `params`, `virtualSeeds`, compact `staticHosts` tag lists (when
scriptless static hosts exist), and projected `state` — never interpreted
`"templates"` JSON or template `"inventory"` bitstrings. Client component code
and condition logic ship in compiled AOT ES modules (`aot/*.client.mjs`), and
per-route AOT client modules load via `WebUIRouter.start({ aotRoutes })` (and
warm during speculative preload). FAST plugins (`--plugin fast-v2` /
`--plugin fast-v3`) retain `<f-template>` strings unchanged.

Within one inventory epoch, concurrently completing responses merge their
style-availability bitsets instead of replacing one another's bits. Initial and
partial payloads carry the compiler's deterministic `buildId`, and clients
validate response identity before resource mutation. An old bitset is never
reinterpreted against a new artifact. Full-page and progressive renders
optionally accept build-qualified `<buildId>:<hex>` `styleInventory` tokens
(degrading to cold emission when `<buildId>` mismatches or `<hex>` is
malformed). FAST availability remains its document-owned declarative template.

Application state is never inferred from inventory. Route cache freshness,
component instance state, and resource retention have distinct owners.
An optional navigation cache enforces both entry and estimated decoded-data
budgets. Accounting is a UTF-16 string/value-slot proxy, not compressed response
bytes or exact heap usage. Admission walks data without cloning or serializing;
reads only update LRU order. Oversize entries do not displace unrelated entries.
Incomplete streams account for their immutable metadata once and keep
per-route state sizes until completion. Each deferred record reaccounts only
replaced state slots; null slots preserve their prior state and charge.
Settlement can reuse that accounting after the adapter has applied and
accounted every record. A stale stream cannot charge, evict, or complete a
replacement entry. Eviction releases cache ownership without cancelling the
navigation's own response or discarding its state.

## Partial records and cancellation

Route consumers select a `PartialTransport`. JSON
returns one decoded value; optional NDJSON returns the initial value plus an
owned, bounded record tail. The transport does not inspect route components,
apply state, or choose navigation fallback. A common request lifetime propagates
external cancellation and bounds the complete operation; disposing it removes
its timer and external abort listener. A failed consumer aborts the request
before disposal so rejected HTTP responses or transports cannot leave unread
bodies active.

Early intent preparation requests bounded JSON without importing a decoder.
The same preload policy is adopted at router startup, replacing the early
listener with the selected active policy. Destruction releases both stages.
After startup the router uses its explicitly selected transport.

The independent `NdjsonReader` retains one transport chunk plus a reusable
record buffer. Its default limit is 256 KiB of UTF-8 record bytes, excluding LF.
Limits apply to each record, not to the sum of coalesced records in one network
read. Split UTF-8 and an unterminated final line are supported. Malformed JSON,
invalid UTF-8, oversize records, and concurrent reader use fail explicitly.

The reader never validates or applies route state. It exposes a synchronous
buffered-record read so a route adapter can fold a state record delivered with
the first resource record into commit data. It does not allocate an array of
every line in the transport chunk.

The route adapter expects chain/resources first and positional `states` later.
It publishes resource readiness before returning metadata to the router, and
starts the deferred tail only after commit. If state arrived with metadata, it
is applied by that one commit, not replayed again afterward. Authored route
loaders preserve their precedence over deferred server state.

A malformed, server-error, or missing state tail cannot mark a cache entry
complete. Failures after commit are reported without claiming completion.
Cancellation releases buffered data and the underlying reader. The request
deadline covers both metadata and the deferred tail, including an unread tail
held for a pending commit.

Resource work can be shared; navigation generations and request cancellation
are consumer-owned. Cancelling one reader does not cancel a shared stylesheet
preparation promise.

Routed Link builds publish the entry closure as `documentLinkRoot` on initial
bootstrap, including the first streaming checkpoint. The renderer claims and
installs native document links in closure order. Navigation waits on the
physical links covering the selected resource IDs (including bundle members)
and applies them at commit. Pending and error alternatives are not part of that
chain: their exclusive links apply only while the boundary is mounted.
A deadline abandons the wait, not the native load.
Shadow trees, inline styles and CSS modules keep their own installation paths.

## Lazy template bodies

`WebUIFragmentIf.lazy` extends the existing `<if>` instruction. `fragment_id`
still references its ordinary server body. Region ownership, dependencies, and
projected state surfaces live in the `client_fragments` table in `protocol.bin`
(without serialized `template_json`), while the build-time template IR compiles
directly into bundler-split ES modules under `aot/lazy/<slug>.client.mjs`
registered by each region's owning `aot/components/<owner>.client.mjs`; lazy
regions are not `ComponentData` entries or custom elements. Region identities
are compiler-owned and build-local (`<owner>::lazy:@<ordinal>`); authors write
no id.

Owner modules retain only eager blocks and dynamic loader references to
deferred roots. State, events, refs, and repeat scope always remain on the
existing owner. No new hydration root, state store, or component lifecycle is
created for the deferred body.

### Compiled lazy ES modules & triggers

A lazy condition records its prefetch trigger (`1` explicit `intent`, `2`
`idle`, `3` `eager`, `4` `demand` - the default for bare and empty `lazy`).
Activation evaluates the full compiled condition expression. The author-facing
name `load` is rejected with a hint to use `eager`.

Each lazy region compiles into `aot/lazy/<slug>.client.mjs` containing:

- its compiled mount, SSR hydration adoption, and update functions (minus what
  the enclosing owner already guarantees);
- static imports of any shared sub-blocks, exclusive component specs
  (`aot/components/<tag>.client.mjs`), and exclusive style definitions
  (`aot/styles/<id>.client.mjs`); and
- dynamic or static imports of authored custom-element scripts introduced by
  that region.

Each owning component module (`aot/components/<owner>.client.mjs`) registers
the dynamic `() => import('../lazy/<slug>.client.mjs')` loaders for its own
lazy regions when that owner loads (`aot/entry.client.mjs` never imports an
app-wide lazy index; `aot/lazy.client.mjs` is emitted only if orphan lazy
regions exist without an emitted owner component). The browser runtime consumes
split AOT lazy chunks directly rather than JSON lazy packs
(`_webui/packs/*.json`) or `lazy.webui.js` (which the compiler retains only as
build-report / legacy metadata artifacts); the application bundler splits,
deduplicates, fingerprints, and serves every lazy region chunk directly.

CSS closures cut lazy edges just as client module closures do. Each region has
an ordered style root for the Light descendants in its containing tree; Shadow
descendants keep their own roots, and nested regions remain separate. Bundling
treats lazy roots as independent consumers, so a chunk cannot promote exclusive
lazy rules into an eager closure. Initial HTML and partials select only active
lazy roots. SSR emits a region's styles before its body (marked with
`data-webui-lazy-style` so the style installer moves them into the containing
Document head or ShadowRoot's persistent style scope before hydration captures
disposable ranges); client activation installs the region closure into the
anchor's Document or ShadowRoot before mounting. Existing resources are reused,
and new rules append in region source order after already-installed rules.
Closing a region does not unload the containing tree's CSS.

### Asset base & FAST link markers

The browser resolves compiled stylesheet paths against
`window.__webui.assetBase` when the document has one, else against the document
base URL. The handler sends the response's asset base (the request's
`$webui.assetBase`, else the protocol's build default) as `assetBase` in the
`#webui-data` object, or in the first checkpoint record of a streamed response,
and omits it when there is none. Document renders, buffered or streamed, also
write it at the head-end boundary, right after `<meta name="webui-nonce">`, as
`<meta name="webui-asset-base" content="...">` (HTML-escaped so `/` becomes
`&#x2F;`). Module preload hints and bundler-split AOT ES modules follow the
application bundler's public path rather than WebUI's asset base.

FAST 2/3 Link templates carry a compiler-owned `data-webui-stylesheet` marker on
their injected root link. Stored hrefs remain deployment-relative. Buffered and
streamed SSR prefix only this marked href during payload emission; partial
strings remain relative, and delivery resolves the marked link against the
document's runtime asset base, or its response metadata before runtime startup,
before FAST consumes the inner template. A resource-only consumer does not need
router or renderer initialization. Invalid configured bases fail rather than
redirecting resource work to the document origin. Authored links are not marked
or relocated.

### Runtime activation & feature gating

Lazy region loading hooks are gated behind `FEATURE_LAZY = 128` (`1 << 7`) in
`__WEBUI_FEATURES__`, so applications without `<if lazy>` tree-shake them to
0 B via `createRuntimeDefines(prepared)`.

When a closed region's condition becomes true and its module is not yet loaded,
the runtime invokes the dynamic `import()` loader registered by the region's
owning component module, waits for module evaluation and style readiness, and
re-enters the owner to mount the conditional block. A region that closed
meanwhile stays unmounted, and a disposed owner cannot mount. Activation and
prefetch share one in-flight load per region. Installing the lazy engine also
installs `renderCompletion` so `$whenRendered()` works automatically on owners
with `<if lazy>`.

Triggers arm when the block containing a closed region renders or hydrates:
`intent` via delegated pointer/focus/touch listeners, `idle` in an idle
callback after window `load`, `eager` in the task after hydration, and `demand`
only on activation or explicit `$prefetch()`. Idle and eager prefetch yield to
`navigator.connection.saveData`, and speculative loads wait while
`document.prerendering` is true; activation never waits.

`$whenRendered()` waits for in-flight lazy activations in the component and
affected descendants, rejecting if a captured load fails. Activation failures
dispatch a cancelable `lazyerror` event on the owner (`{ region, url, error,
transient }`); successful mounts dispatch `lazyload` (`{ region, url,
recovered }`).

`resolveAsset` reads the base from `window.__webui.assetBase`, else from the
document's `<meta name="webui-asset-base">`, else uses the document base URL.

## Validation

Application-profile bundles use public package imports and test emitted static
and dynamic graphs, not just source filenames or parsed-but-eliminated inputs.
Helper-only imports must exclude renderer/navigation implementations and
perform no installation. JSON-only routing must exclude the NDJSON implementation,
and resource-only consumers must exclude route reconciliation and rendering.
Existing progressive-bootstrap size ceilings continue to apply to its initial
graph; they are not a whole-application budget.

Unit and real compiler/browser fixtures cover registration ordering, cache
collection, hidden dependencies, record framing, cancellation, and navigation
after collection. Memory probes report retained objects separately from raw
heap totals and do not require immediate garbage collection for correctness.
