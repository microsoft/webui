# Client delivery and capability contract

This reference separates shared resource publication from navigation policy and
progressive HTML hydration. Public usage lives in the interactivity/routing
guides; `DESIGN.md` owns the high-level browser boundaries.

## Import boundaries

- The framework API entry has no installation side effects. `startRuntime(options?)`
  is pure-ESM opt-in: calling `startRuntime()` with no options installs only the
  template registry bridge and parser-readiness tracking (0 B of CSS strategy
  runtime, `static-host.ts`, or `render-completion.ts`, which is sufficient for
  styleless apps and Light DOM SSR-only Link/Style pages). Callers compose only
  the capabilities they need: `{ styles }` (the single installer matching the
  build's effective CSS strategy - `lightLinkStyles`, `linkStyles`,
  `inlineStyles`, or `moduleStyles` - or an array of installers when
  per-component style overrides mix strategies, matching
  `requiredCapabilities.styleStrategies`), `{ staticHosts }` for scriptless dormant custom elements, and
  `{ renderCompletion }` for `$whenRendered()` (also installed automatically by
  `lazy.js` and `virtual/*`). Repeated startup calls reuse the same installed
  runtime and registration bridge.
- The template-data entry installs no rendering engine. Registration can notify
  an already selected renderer, but does not import one.
- One router owns URL/history and authoritative-chain reconciliation.
  Its constructor takes no configuration. `start()` selects already-configured
  policies once; action/preload listeners and selected transports are ready
  before it returns. Reconfiguration while active is rejected. No singleton,
  constructor/start duplication, or hidden optional dynamic import remains.
- Lazy regions are not a delivery consumer. The framework's optional `lazy.js`
  runtime fetches static template packs and registers them through the renderer
  bridge; it imports no router, transport, or NDJSON reader. Region component
  scripts are application code: a compiler-generated default module registers
  dynamic imports, or the application supplies tag-keyed loaders with the same
  pure generated dependency module. The application's bundler splits and serves them. The
  rendering core contains no lazy code beyond resolving string block references
  through an installable resolver; `lazy.js` extends the element itself, so
  pages without lazy regions ship nothing for them.
- JSON partial consumers import resource registration but not the NDJSON reader.
  Selecting NDJSON changes content negotiation and makes the decoder available
  before the first response.
- Progressive HTML coordination is a separate opt-in graph. It shares template
  and style data contracts, not route-state framing or navigation cancellation.
- The delivery package has two tasks: routing and shared resources. The
  `router/preload.js` subpath exports the same intent policy as `router.js`
  without a static dependency on the navigation engine. Their pure named
  exports do not install features; private
  implementation-file layout is not the public API.

The framework's side-effect allowlist retains every explicit installer,
including streaming failure and resume-hook modules, and excludes pure API modules.
Source-test fixtures containing authored definitions remain side-effectful.
Public-import graph tests use package manifests without source-path aliases;
mixing source and installed runtime aliases can duplicate the renderer.

## Resource readiness and inventory

Publish trusted template/style resources using the renderer's registration and
readiness bridge. A response inventory is acknowledged only after that
registration succeeds. CSS readiness retains the selected strategy's existing
native-link and cascade semantics; warming bytes is not permission to apply
unverified CSS.

SSR bootstrap, component assets, lazy packs, and router responses share the
framework's Document-owned style catalog and installation engine. Component
assets register prepared resources directly; route responses use the shared
registration bridge once normal bootstrap is active. Renderer-independent
consumers keep their wire validation and pre-bootstrap publication behavior;
they do not import a second DOM style engine.

JSON partials, NDJSON partials, and on-demand component responses share one
registration path. Condition plans belong to their compiled template metadata;
delivery publishes them as data and does not parse or execute them. The same
representation is available in SSR and static lazy packs. It has no side
channel, script sink, or additional resource request. Compiled template HTML
is still trusted build output, not untrusted HTML.

Within one inventory epoch, concurrently completing responses merge their
availability bitsets instead of replacing one another's bits. Explicit template
collection resets inventory and advances a document-local epoch. A request
captures the epoch before starting; after collection its resource data may still
be accepted, but its old inventory acknowledgement cannot resurrect evicted bits.
`ensureLoaded()` retains its requested resident metadata only for the operation,
restores requested entries removed during an awaited fetch, and verifies the
complete requested set before resolving. Its in-flight map contains no completed
payloads; later collection can release those entries normally. FAST availability
is its document-owned declarative template, not a WebUI metadata registry entry.

This local epoch is distinct from the compiler's deterministic artifact identity.
Initial and partial payloads carry the identity, and clients validate response
identity before resource mutation. An old bitset is never reinterpreted against
a new artifact. Full-page and progressive renders optionally accept
build-qualified `<buildId>:<hex>` template and style inventories (degrading to
cold emission when `<buildId>` mismatches or `<hex>` is malformed) alongside a
content-addressed shared template module (`templates.<hash>.js`) that validates
and publishes `buildId` before registering templates; both `#webui-data` and
router bootstrap preserve pre-registered shared-module template identities.
Lazy-region packs carry no identity: their URLs are
content-addressed and referenced only by their own build's metadata.

Template-resource and stylesheet-definition inventories are separate. Collection
can invalidate template availability without discarding document-owned styles.
They are acknowledgements of definitions/readiness, not of application-state
freshness, loaded route instances, or unloadable JavaScript modules.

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

`WebUIFragmentIf.lazy` extends the existing if instruction. `fragment_id`
still references its ordinary server body. Client payloads live in the
`client_fragments` table; they are not `ComponentData` entries or custom elements.
Region identities are compiler-owned and build-local
(`<owner>::lazy:@<ordinal>`); authors write no id.

Owner metadata retains only eager blocks and references to deferred roots.
A hostless resource bundles its private ordinary blocks. Nonnegative block
references select the owning component's eager table; negative references select
`-reference - 1` in the current fragment's private table; strings select another
resource. Shared named blocks can remain in the eager owner or in a shared
external section. State, events, refs, and repeat scope always remain on the
existing owner. No new hydration root, state store, or component lifecycle is
created for the deferred body.

### Compiled metadata

A lazy condition entry is `[condition, region, slot, trigger]`, where trigger
`1` is explicit intent, `2` idle, `3` eager, and `4` demand (the default for bare
and empty `lazy`). Activation evaluates the full condition expression. Path
prefetch selects its dependency paths, not expression text.
The author-facing name `load` is rejected with a hint to use `eager`.
The template JSON containing that entry, whether a component, a region, or a
shared block, carries `"lp": { region: path }` for the regions its conditions name.
Paths are `_webui/packs/<owner>.<16 hex digits of SHA-256>.json`, relative to the
asset base.

In link builds the same template also carries
`"lc": { region: [stylesheet path, ...] }`, for example
`"lc":{"app-shell::lazy:@0":["settings-form.css","theme-picker.css"]}`.
A region's list holds the `href` of every link resource its pack registers in
`componentStyles`, the same base-relative paths the pack carries, including
bundled chunks, in the order the pack's `closures` (sorted by root) first name
them, without duplicates. Regions whose packs register no link resource are
left out, and `lc` is omitted when none remains. Style and module builds never
emit it: their packs carry CSS text. Keys and order are deterministic, like `lp`.
The build report lists the same paths as each pack's `stylesheets`.

The browser resolves pack and stylesheet paths against `window.__webui.assetBase`
when the document has one, else against the document base URL. The handler
sends the response's asset base (the request's `$webui.assetBase`, else the
protocol's build default) as `assetBase` in the `#webui-data` object, or in the
first checkpoint record of a streamed response, and omits it when there is none.
Document renders, buffered or streamed, also write it at the head-end boundary,
right after `<meta name="webui-nonce">`, as
`<meta name="webui-asset-base" content="...">`. The attribute value is
HTML-escaped like the nonce (`/` becomes `&#x2F;`), so the element's `content`
reads back the base, and application code can read it before the runtime
parses `#webui-data`, for example to set a bundler's public path. Neither is
written without a base. Module preload hints never take the base: they name
the application's own entry-script imports, which WebUI does not relocate.

FAST 2/3 Link templates carry a compiler-owned `data-webui-stylesheet` marker on
their injected root link. Stored hrefs remain deployment-relative. Buffered and
streamed SSR prefix only this marked href during payload emission; partial and
component-template strings remain relative, and delivery resolves the marked
link against the document's runtime asset base, or its response metadata before
runtime startup, before FAST consumes the inner template. A resource-only
consumer does not need router or renderer initialization. Invalid configured
bases fail rather than redirecting resource work to the document origin.
Authored links are not marked or relocated. The marker is a literal
compiled substitution point, not a request-time HTML parsing step.

### Packs

A pack is `{ type: "webui-pack", version: 1, fragment, shared?, inventory,
styleInventory, required, bits, componentStyles?, templates? }`.
`templates` is the region's resource closure minus the
owner's eager closure and any ordinary components extracted into content-addressed
`_webui/packs/shared.<hash>.json` chunks listed in `shared`; nested regions are
separate packs (and when projection adds `lm` module-chunk hints, packs are
regenerated in dependency order so parent packs carry nested `lm` and updated
`lp` hashes). `required` lists
everything the region needs, including owner-provided and shared-chunk resources. `bits` maps
each serialized template to its inventory bit. `componentStyles` is omitted
when the region adds no style resources or closures. Packs follow the build's
CSS strategy and DOM fallback like route partials: link builds name stylesheet
paths, which the browser resolves against the asset base and which the
template holding the region's condition also lists in `lc`; style and module
builds carry CSS text. Packs contain no state, no build identity, and no
JavaScript.

CSS closures cut lazy edges just as template resource closures do. Each region
has an ordered style root for the Light descendants in its containing tree;
Shadow descendants keep their own roots, and nested regions remain separate.
Bundling treats lazy roots as independent consumers, so a chunk cannot promote
exclusive lazy rules into an eager closure. Packs publish the region's closure
as well as its component closures, omitting definitions guaranteed by the owner.
Initial HTML and partials select only active lazy roots. SSR emits a region's
styles before its body; client activation installs the region closure into the
anchor's Document or ShadowRoot before mounting. Existing resources are reused,
and new rules append in region source order after already-installed rules.
Closing or collecting a region does not unload the containing tree's CSS.
Buffered and resumable streaming SSR mark these elements with
`data-webui-lazy-style`; before hydration captures disposable ranges, the
style installer moves the marked elements into the containing Document head
or ShadowRoot's persistent style scope, retaining their emission order.
Staged client bodies resolve their eventual tree through the owning host.
Lazy Link installation waits for the installed native link's load/error,
not merely a speculative preload result. Failed links are removed from
installation bookkeeping so the ordinary activation failure/retry path can
retry them. Completed closures retain the synchronous installation fast path.

### Region scripts

Custom elements a region introduces are application code, delivered by the
application's bundler. When a build has lazy regions it emits `lazy.webui.js`
into the generated-modules directory:

```javascript
import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js';
registerGeneratedLazyScripts(
  { "<region>": ["<tag>"] },
  { "<tag>": () => import("<specifier>") },
);
```

A region's tags are the scripted components among the templates its pack
serializes (the same closure), except those the entry page loads at startup:
components the entry fragment reaches without crossing a lazy region or a
`<route>`. Packs still carry those templates. Components reached only through
routes stay listed, because they load with route partials. A component's
specifier is its sibling `.ts` or `.js` module, relative to the generated
module, or an explicit component-module mapping. Regions left without tags are
omitted. Each tag has one default loader even when several regions need it.
The call still runs with empty dependencies, so applications can always
import this default installer instead of `lazy.js`.

The registration bridge is internal to the generated installer, not an
application loader API. There is no separate dependency companion or callback
adapter. Registration starts no loads and does not walk component
dependencies. A missing generated mapping rejects when its region needs that tag, through
the same declaration-readiness check as a callback that resolves too early.
Each registration retains the original generated dependency object and callback
table once, with region lookups pointing to that shared registration, not a
copied per-region callback map or per-region tuple.

Next to it the build writes `lazy.webui.d.ts`, which is always:

```typescript
// Generated by WebUI. Do not edit.
import '@microsoft/webui-framework/lazy.js';
```

TypeScript resolves an import of `./lazy.webui.js` to this declaration, which
brings in the runtime's module augmentation (`$prefetch()`)
without `allowJs`. Declaration files are exempt from `rootDir`, so the
generated directory may sit outside it. Both files are published together and
rewritten only when their content changes.
CLI, `build_to_disk`, and watched rebuilds publish the module and declaration
transactionally, including collision checks and rollback.

One build registers startup- and route-reachable region/tag mappings in
`lazy.webui.js`, while nested regions owned by lazy-only components split into
co-imported `lazy.<owner>.webui.js` sidecars (with `"lazy:<owner>"` hooks in
`lazy.webui.js` so pre-declared or SSR-open owners still load their sidecar on
demand and consume the hook once resolved). Neither route code nor closed lazy
code is evaluated by registration. Independently built MPA documents own
independent graphs. Bare lazy installs no owner-wide intent listeners. Explicit
intent remains owner-wide; idle applies to its declaration. Nested lazy
boundaries keep independent packs.

The build reports every pack with its path, region, owner, trigger, raw size,
content hash, script specifiers, and stylesheet paths, in the build results
and, with brotli sizes, as `lazyPacks` in the metafile, so deployments can
upload, precache, and budget packs without reading them. A pack's
`stylesheets` is the `lc` list of its region; the build writes both from one
value, so they cannot differ. The field is always present: empty in style and
module builds, and for regions whose packs register no link resource, like
`scripts` for regions without scripts. Precaching a region needs its pack path,
its stylesheets, and the bundler's outputs for its scripts.

### Runtime

The rendering core resolves string block references through a resolver that
`lazy.js` installs and holds no other lazy logic. `lazy.js` extends the element:
when a closed region's condition becomes true and its template is not
registered, it loads the pack its container's `lp` names and re-enters the owner
once the pack is registered, which re-evaluates the condition. A region that
closed meanwhile stays unmounted, and a binding whose owner instance was
disposed cannot mount. Without the runtime, activation throws an error that
names the generated `lazy.webui.js`.

Activation and prefetch share one load per URL, with a 10 second deadline so a
stalled request fails and the next activation retries. Every load also starts
the region's scripts: one in-flight import per tag, skipped for tags already
declared. Settled successes are removed instead of retained in a fulfilled-load
cache. A failed loader retains only a retry marker so a declaration made before
its resource preparation failed cannot bypass that failure on the next load.
Synchronous callback exceptions reject through the same activation error path.
A callback must declare its tag before resolving; a pending WebUI declaration
waiting for template registration counts, but a resolved no-op does not.
Invoking a callback again does not clear native module-cache failures, and
template release never unloads JavaScript. In link builds it
also preloads the stylesheets the container's `lc` lists for the region,
resolved against the asset base, at the load's fetch priority, so they download
in parallel with the pack instead of after it arrives. A region mounts
only after its pack is installed and its scripts have resolved, so its custom
elements are defined before the body is inserted. A body that arrives open, in
SSR or a route partial, has its templates but not its scripts; they start while
it hydrates, and a later toggle waits for them. A region whose pack is
still loading or installing is not ready even after its templates are
published: activation and prefetch join that load instead of mounting early.
An install that fails after publishing leaves the region not ready and keeps
only the published template identities, so template collection can still free
them; the next load registers those templates again so their readiness and
resource preparation rerun.
Installation validates
the type, version, and region (including `fragment: "_shared"` for shared pack
chunks); loads and installs any `_webui/packs/shared.<hash>.json` chunks listed
in `shared` in parallel; registers only templates the document does not
already hold (registered, still held by the template cache, which registers
them again, or still alive after release); publishes their compiled data
through the registration event; joins its definition, shared-chunk, and style
readiness; and
then merges the pack's inventory bits only if the publication's epoch is still
current. Collection during either awaited step invalidates that acknowledgement
for the entire pack, including ordinary dependencies, even if a weak cache lookup
still finds its root. Reusable document-owned styles remain installed; suppressing
an old acknowledgement does not release them. Failed readiness leaves the pack
unready and unacknowledged so the next activation retries.

Triggers arm when the block containing a closed region renders or hydrates:
intent through one delegated document listener for pointer, focus, and touch
events whose composed path includes an element with the owner's tag; idle in an
idle callback after the window load event; eager in the task after hydration.
A pointer or focus move between two elements of one shadow tree is not
dispatched past that tree's host, so the document never sees it. Each owner
host with regions waiting for intent gets the same passive listeners after
mounting, hydration, or a structural update that reveals another block. An
event that enters the host's subtree from outside always reaches the host.
Repeated registration does not accumulate listeners. Once the owner's regions
are prefetched, those listeners find nothing to do.
Demand regions load only on activation or explicit prefetch. When arming finds
the focused element (followed through shadow roots) already inside an element
with the owner's tag, as with `autofocus`, that focus is not a gesture: the
owner's regions prefetch in the background once the window has loaded and the
browser is idle, unless an intent event arrives first. Idle and eager
prefetch yield to `navigator.connection.saveData` and skip regions that were
already released. Every speculative load (eager, idle, intent, and `$prefetch`)
waits while `document.prerendering` is true and runs on `prerenderingchange`;
activation never waits. Eager, idle, and background focus prefetches use fetch
priority `low`; intent and `$prefetch` use `low` until the document is complete
and `high` after it; activation uses `high`. Bundler `import()` takes no
priority and Chromium raises stylesheet preloads to at least high, so a
speculative load before the document is complete fetches only its pack and
starts the region's scripts and stylesheets at the window `load` event; its
readiness does not wait for that deferred work. Prefetch failures are silent;
activation surfaces errors and retries.

The runtime remembers, weakly, the bindings that mounted each region it
registered. After instances are removed, a region that none of them still shows
is deleted from the registry at idle, its inventory bit is cleared, and a weak
reference is kept. Mounting it again revives the same metadata, and its bit,
while it is alive; lookups and trigger arming do not. Otherwise activation
reloads the pack, normally from the HTTP cache. Regions loaded only by prefetch
stay registered until they are shown and closed. Shared blocks and component
templates from packs stay registered; ordinary template collection governs them.
Collection in a new epoch leaves the runtime's earlier registrations to that
collection.

Setting a lazy condition is the whole activation API. `lazy.js` adds one
optional method to elements and to their types through module augmentation.
`$prefetch(path?)` loads, without rendering, the regions whose conditions are in
the element's own template, all of them (including demand regions) or only
those whose compiled condition paths equal `path` or lie below it; it returns
nothing and its failures are silent. An optional
`@microsoft/webui-framework/lazy-prefetch.js` subpath provides a
Promise-returning `prefetchLazy(target, options?)` (`'assets-only'` HTTP/preload
warming using `lp`, `lc`, and projected `lm` hints without evaluating JS or
retaining `TemplateMeta`, `'compile'` pack installation without JS `import()`,
and `'ready'` full pack + script readiness) with bounded concurrency,
`AbortSignal` cancellation, and automatic yield while render/activation tasks
are pending. The core's `$whenRendered()` is a pure
render-completion observer: it waits for in-flight lazy activations in the
component and affected descendants, including nested regions and the scripts of
open bodies, and rejects if a captured load fails. It never retries failed
regions or starts network or script work. Transient failures (such as HTTP
`503` or network errors) retry on explicit condition re-activation. Immediately
terminal failures (HTTP `404`/`410` packs, pack mismatches, missing script
declarations, and native `import()` fetch/parse failures such as `SyntaxError`
or module-loading `TypeError`) are cached on the first failure, never retried,
and reported at most once. If a script loader rejects with an ordinary
evaluation error, the first rejection stays retryable in the runtime: an
explicit re-activation invokes the loader callback once more (the browser does
not refetch or re-evaluate a cached failed native module), and receiving the
identical (`Object.is`) cached error promotes the failure to terminal without
re-notifying so further re-activations do not invoke the loader.

While a region remains active, an activation failure dispatches `lazyerror` on
the owner: bubbling, composed, cancelable, with `{ region, url, error, transient }`
(`transient` is `false` for terminal failures and `true` for retryable failures,
dispatched at most once per owner for terminal failures). If no listener cancels
it, `detail.error` goes to `reportError` (or `console.error`), at most once
globally for terminal failures. Whenever a closed lazy conditional slot mounts
(whether after asynchronous pack/script/stylesheet readiness completes or
synchronously from already-warmed resources), the owner dispatches `lazyload`
(bubbling, composed, non-cancelable) with `{ region, url, recovered }`, where
`recovered` is `true` when that slot previously suffered a transient `lazyerror`
(preserving recovery state even if an intermediate retry completed while the
condition was closed). Internal promises never become unhandled rejections.
Failed activations, including SSR-open `hydrated()` script loads, are removed
from active tracking on settlement so they never remain wedged in a retryable
failure state. Closing or disposing a region retires its activation; a late
failure does not dispatch an error for that activation or affect a replacement.
Shared loads still report failures to any activations that remain active.

Development builds add two warnings, each issued once. After the
page loads and goes idle, the runtime warns for each tag in the script map that
is already defined or declared (waiting for its template) although no region
that lists it has requested its scripts, which indicates a static import in the
startup bundle. When a pack registers scripted components that have no loader
and are neither defined nor declared, it warns that the application imported
`lazy.js` instead of the generated module.

`resolveAsset` reads the base from `window.__webui.assetBase`, else from the
document's `<meta name="webui-asset-base">`, else uses the document base URL.

The WebUI adapter uses metadata identity for parsed DOM caching and weak
block-to-fragment ownership. Active views retain their fragment; disconnected
owners retain only fragments needed for a later reconnect. Closing a body
releases its view ownership. Unhydrated SSR owners are pinned conservatively
until the renderer can take over that ownership.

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
