---
description: Budget WebUI server rendering, browser code, state payloads, and DOM work, then measure the complete application.
---

# Performance

WebUI moves template parsing and expression compilation to build time, then
renders the compiled protocol with request state. This page is a practical
optimization guide, not a cross-framework ranking. For the uniform official
campaign and its methodological limits, see [Benchmarks](/reference/benchmarks/).

Start by measuring your application. Then reduce the state, JavaScript, or DOM
work responsible for its bottleneck.

## Keep components scriptless by default

A component needs a `.ts` file only when it owns browser behavior:

- an event handler
- a `w-ref` used by an imperative browser API
- lifecycle work
- a network request
- a public property or method used by another module

Bindings, `<if>`, and `<for>` work without authored JavaScript. Scriptless
components use compiler-owned hosts and do not need empty `WebUIElement`
classes.

Use `@observable` only when TypeScript reads or writes the value after
hydration. Use `@attr` only for a public component attribute. Template-only
values belong in server state.

```typescript
// Needed: TypeScript changes count after a click.
@observable count = 0;

increment(): void {
  this.count += 1;
}
```

```json
{
  "heading": "Rendered by the server",
  "description": "No client observable needed"
}
```

Removing unnecessary decorators can reduce projected state and client
bookkeeping. Scriptless HTML still has transfer, parsing, layout, paint, and
memory costs.

## Client runtime bundle budgets

WebUI separates optional browser capabilities into distinct entry points and
enforces production bundle ceilings in CI (minified ESM with
`__WEBUI_DEV__ = false`) so runtime growth is caught before release:

| Entry / mode | Runtime scope | CI enforcement |
| --- | --- | --- |
| Scriptless SSR page | No browser runtime required | Omit `@microsoft/webui-framework` on static pages |
| Default buffered runtime (`startRuntime()` + `WebUIElement`) | Includes Link, Style, and Module CSS handling while keeping optional coordinators separate | Raw and gzip startup ceilings enforced in `packages/webui-delivery/src/bundle-boundaries.test.ts` |
| Feature-pruned runtime (`__WEBUI_FEATURES__` / `createRuntimeDefines()`) | Drops unused CSS engines (Shadow Link, Inline Style, CSS Module — and **0 B** client CSS on Light DOM SSR-only Link/Style apps), `$whenRendered()` tracking, `<for>` diffing, raw HTML, `<if>`, streaming hooks, and dormant static hosts automatically in `webui app build` or via `createRuntimeDefines()` in custom bundlers | Per-profile exclusions and gzip ceilings enforced in `bundle-boundaries.test.ts` and Rolldown DCE tests |
| Per-island event delegation (`island-delegation.js`) | ~1.4 KB gzip global document-level event delegator (`installIslandDelegation()`) with zero framework core imports, zero `customElements.define()`, and zero `#webui-data` parse at page load; loads and replays clicks per interacted island | Raw/gzip ceilings and core-exclusion assertions enforced in `bundle-boundaries.test.ts` and `island-delegation.spec.ts` |
| Progressive streaming early bootstrap (`streaming.js`) | Streams and gates checkpoints before the application bundle loads, without pulling in authored rendering or routing | Raw and gzip bootstrap ceilings enforced in `bundle-boundaries.test.ts` and `streaming-bootstrap.spec.ts` |
| Optional `<if lazy>` runtime (`lazy.js`) | Added over the buffered runtime only when lazy template packs are used, with no routing dependency | Incremental Brotli ceiling enforced in `bundle-boundaries.test.ts` |
| Component-assets startup (`--emit-component-assets`) | Startup graph for non-routed deferred UI; deferred component chunks load on demand | Startup and cold-chunk ceilings enforced in `examples/app/component-assets/tests/performance-budget.mjs` |
| Optional client router (`@microsoft/webui-delivery/router.js`) | Tree-shakeable by policy; JSON-only excludes NDJSON decoding, cache, actions, preloading, boundaries, and transitions, and shares template/style code once with the framework | Tree-shaking and shared-code boundaries enforced in `bundle-boundaries.test.ts` |

Always set `__WEBUI_DEV__` to `false` and enable minification and tree-shaking
in production builds so development diagnostics and unselected router or
hydration coordinators are excluded.

### Automatic and manual runtime tree-shaking

`webui app build` derives a compile-time `__WEBUI_FEATURES__` bitmask from the
compiled protocol (and bounded source scan of `$whenRendered` usage) and passes
it to Rolldown automatically — no application code changes are required. For
Light DOM SSR-only Link/Style apps (including `@scope`), client CSS runtime
bytes drop to **0 B** automatically because SSR already emits every stylesheet
into `<head>`.

For custom Vite, Rollup, Rolldown, or esbuild builds, pass
`createRuntimeDefines()` from `@microsoft/webui/build.js` (or
`@microsoft/webui/chunks.js`) into your bundler's `define` config:

```typescript
import { createRuntimeDefines, prepareBuild } from '@microsoft/webui/build.js';

const prepared = prepareBuild({ appDir: './src', plugin: 'webui', css: 'link', dom: 'light' });
// Passes { __WEBUI_DEV__: "false", __WEBUI_FEATURES__: "<bitmask>" }
const define = createRuntimeDefines(prepared, { renderCompletion: false });
```

Without a bundler `define`, standalone consumers can also call
`startMinimalRuntime({ styles })` from `@microsoft/webui-framework/runtime.js`
with a single explicit CSS strategy subpath (`styles/light-link.js`,
`styles/link.js`, `styles/style.js`, or `styles/module.js`), and opt into
`$whenRendered()` via `@microsoft/webui-framework/render-completion.js`.
Unconfigured `startRuntime()` keeps all built-in strategies enabled for full
backwards compatibility.

For content/feed pages with scattered interactive islands,
`installIslandDelegation()` from `@microsoft/webui-framework/island-delegation.js`
(also re-exported from `interaction-hydration.js`) ships a ~1.4 KB gzip
document-level delegator with zero framework core code at startup — loading,
hydrating, and replaying clicks per interacted island tag (plus optional
`on: 'visible'` / `on: 'idle'` triggers).

### SSR-only template HTML elision & inert static hosts

When a component is proven SSR-only at build time (never referenced inside
`<for>`, `<if>`, `<route>`, lazy fragments, or `--emit-component-assets`),
WebUI elides its root `TemplateMeta.h` static HTML string from initial buffered
`#webui-data` and streaming checkpoints while retaining the full template in
`protocol.bin` for partial navigation. Completely inert SSR-only scriptless
components (no script, no bindings, no roots, non-streaming) are omitted from
initial `#webui-data.templates` altogether — avoiding both wire bytes and
custom-element upgrades while leaving semantic tags intact for CSS `@scope`.
Nested `<if>`/`<for>` block templates inside an SSR-only shell remain intact.
Pass `--keep-client-templates` (or `keepClientTemplates: true` in
`BuildOptions`) if a host imperatively creates SSR-only tags via
`document.createElement()`.

## Project only the state hydration needs

The WebUI plugin projects client state automatically:

```bash
webui build ./src --out ./dist --plugin webui
```

For proven components, WebUI narrows initial state to the `@observable` and
`@attr` properties — and omits non-boolean `@attr` keys from `#webui-data.state`
when build-time call-site proof shows every call-site already supplies that
HTML attribute on the host element (preserving `navigation_keys`, boolean
`@attr`, `:complex` props, and `@observable` state intact). Read the [source requirements](/build/hydration#build-time-state-projection)
if a build reports a full-state fallback.

Projection is a payload optimization, not a secrecy boundary. Never place
credentials or private tokens in render state.

Keep state route-scoped as well. A page that renders one account should not
receive the application's complete account collection.

For [desktop apps](/build/desktop), keep canonical collections in
shared Rust storage and borrow them for read-only route preparation. Keep
global seed settings separate from those collections. Loading browser-derived
copies of the same data only to recompute them in Rust adds startup allocations
without improving the page.

## Defer only work that can safely wait

Keep visible, first-use-critical UI eager. Move work off the startup path only
when the product can accept a later activation:

- Use lazy rendering for repeated or numerous offscreen rows/cards. It reduces
  browser layout/paint work and delays hydration until relevance.
- Use hydration-only deferral when rendering containment could break layout.
- Use interaction hydration for one optional shell or island when startup
  JavaScript/heap matter more than cold first-use latency.
- Combine lazy rendering and interaction hydration only for one optional
  offscreen singleton. Do not use interaction boundaries for repeated items.

The exact syntax, required size reservation, combinations, and instance
overrides live in the
[Lazy Component Policy](/learn/directives/lazy) reference. The
[Hydration](/build/hydration) guide explains activation lifecycle and
router prefetch handoff.

## Prefer view models over repeated template decisions

Conditions are inexpensive, but hundreds of repeated branches still require
state lookups, condition evaluation, markers, and client bindings.

Instead of sending raw records and asking every row to derive the same display
state, prepare a render-focused view model on the server:

```json
{
  "todo": {
    "title": "Ship release",
    "statusLabel": "Blocked",
    "badges": [
      { "id": "blocked", "label": "Blocked" },
      { "id": "priority", "label": "High priority" }
    ]
  }
}
```

```html
<strong>{{todo.title}}</strong>
<span>{{todo.statusLabel}}</span>
<for each="badge in todo.badges">
  <todo-badge key="{{badge.id}}" label="{{badge.label}}"></todo-badge>
</for>
```

This keeps business logic out of the client runtime. Compare the resulting
payload and rendered work rather than assuming a larger view model is always
cheaper. Preserve real booleans and stable IDs so interactions remain
straightforward.

<span id="light-dom-vs-shadow-dom"></span>

## Choose Light and Shadow DOM deliberately

Use Light DOM for shells, document layout, and large repeated surfaces where
global CSS is intentional. It avoids per-root wrappers, reduces HTML response
size and per-component style ownership work, and lets one stylesheet serve the
page. Compare Light DOM and Shadow DOM on the same Rust/Actix host in the
JSON-driven [benchmark results](/reference/benchmarks/).

Use Shadow DOM selectively when a component needs strong style isolation,
slots, or host encapsulation. Every declarative Shadow root adds markup and
style ownership work, so deeply repeated leaf components should earn that
boundary.

Use the same CSS strategy when comparing the two modes. `--css link` (default)
keeps stylesheets cacheable and avoids repeating complete CSS text in every
Shadow root; `--css style` embeds CSS inline, and `--css module` uses CSS
modules with an SSR fallback. Add `--css-bundle` with `link` or `style` to
group compatible stylesheets into shared chunks (including bundled Light DOM
CSS) without changing cascade order:

```bash
webui build ./src --out ./dist --plugin webui --css link --dom light --css-bundle
webui build ./src --out ./dist-shadow --plugin webui --css link --dom shadow
```

For component-level style isolation in Light DOM without Shadow DOM wrapper
overhead or synthetic HTML attributes, opt into build-time CSS `@scope` donut
scoping (`--light-css-scope` / `--light-css-scope at-scope`, or
`css_scope = "at-scope"` with `dom = "light"` in `webui.toml`):

```bash
webui build ./src --out ./dist --plugin webui --css link --dom light --light-css-scope --css-bundle --minify
```

Each Light DOM component's paired CSS is wrapped in `@scope (<tag>)` (leaf
components) or `@scope (<tag>) to (<direct-child-tags>)` (parent components),
hoisting `@import`, `@keyframes`, `@property`, and `@font-face` cleanly outside
`@scope` and preserving `@scope` through Pass 2 CSS minification and
`--css-bundle`. Default Light DOM builds remain global.

A common architecture is a Light DOM application shell with selected Shadow DOM
widgets where encapsulation provides concrete value.

## Batch state changes before observing rendering

Make related state changes together, then await `$whenRendered()` only if
subsequent code needs the updated DOM. Awaiting after each item in a loop
serializes rendering instead of letting writes coalesce. Use the closest
component that owns the affected DOM rather than a page-wide ancestor.
See [post-render DOM work](/learn/interactivity#wait-for-affected-rendering).

## Prefer Rust on the hottest SSR path

Supported hosts use the WebUI renderer, but host-side state preparation,
serialization, native-boundary calls, JS runtime heap/GC, and HTTP dispatch
still cost CPU and memory. Direct Rust rendering removes the host-to-native
serialization boundary and runs without a server-side JavaScript engine, JIT
warmup, or garbage collector, keeping per-request CPU time and server RSS low
while maximizing complete and streaming request throughput.

When rendering throughput or server memory is the measured bottleneck:

- load and index `protocol.bin` once and share the immutable `Protocol` across requests
- render directly from borrowed state and reuse request-state shapes and output buffers where safe
- prefer Light DOM (`--dom light`) on large repeated surfaces to avoid per-root Shadow markup and style overhead
- render directly in Rust (`webui-handler`) to avoid host-to-native serialization and runtime GC overhead

Compare Rust/Actix against Bun and Node running the same Light DOM protocol on
the live JSON-driven [benchmark page](/reference/benchmarks/): keeping
rendering inside Rust removes host-boundary serialization and JS runtime heap
overhead while delivering identical browser HTML and client memory behavior.

Node, Bun, Python, .NET, and Go bindings remain useful when backend
integration cost matters more than removing a host boundary. Measure cold and
warm requests, including data access and serialization, with the deployment
host you intend to run. A native renderer does not eliminate your host's own
costs.

<span id="stream-slow-data-not-already-fast-pages"></span>

## Stream slow data with bounded memory

Progressive boundaries help when data dependencies complete at different
times. They do not make a small, warm, buffered render intrinsically cheaper,
so keep already-fast pages buffered when one render completes immediately.

When you do stream, WebUI is built to preserve high throughput and avoid the
memory growth common in document-buffering SSR streams:

- `StreamingResponse` writes completed chunks directly into a flush-capable,
  backpressured writer rather than buffering the entire response in memory.
- Across `<boundary>` checkpoints, the session retains only a bounded
  projection of parent state instead of cloning the whole state tree on every
  resume.
- On the browser, `@microsoft/webui-framework/streaming.js` ships as a separate,
  CI-budgeted early bootstrap that activates completed regions before slower
  parent sections finish and before the full application bundle loads.

Compare complete and progressive streaming throughput on the
[benchmark page](/reference/benchmarks/). For Rust streaming integrations, move
freshly loaded state into `StreamingResponse::start` and `resume` when the
caller no longer needs it. Passing owned state avoids cloning its retained
projection. Keep borrowed state when caller ownership is required. See
[Rust streaming SSR](/build/integrations/rust#streaming-ssr).

## Measure the path you are optimizing

Server and browser measurements answer different questions:

- **RPS and latency** describe the tested server, concurrency, response, and
  load profile. Record the CPU allocation and response mode.
- **CPU per request and server RSS** describe server work and process memory,
  not browser cost.
- **FCP** and **LCP** measure browser paint milestones.
- **JS heap** measures managed JavaScript memory. Report the sampling point
  and whether the harness forced garbage collection.
- **Renderer private memory** measures Chromium renderer-process private bytes;
  it is not interchangeable with JS heap.
- **Request to hydrated** includes the dynamic server response, HTML transfer,
  external assets, JavaScript execution, and startup hydration.

Use the built-in hydration marks for local investigation:

```javascript
window.addEventListener("webui:hydration-complete", () => {
  for (const entry of performance.getEntriesByType("measure")) {
    if (entry.name.startsWith("webui:hydrate:")) {
      console.log(entry.name, entry.duration);
    }
  }
});
```

Use the same browser, viewport, CPU/network settings, cache state, and assets
for before/after comparisons. Record multiple runs and variability. A single
server round cannot estimate run-to-run uncertainty, and browser navigations
are not extra server-throughput rounds.

Paint milestones are frame-scheduled and can overlap run noise. Do not treat a
small ordering difference as a server-speed claim. Lab observations also do
not establish real-user Core Web Vitals compliance.

## Evidence and benchmarks

The dedicated [benchmark page](/reference/benchmarks/) renders the uniform
official campaign directly from the synced JSON snapshot exported from
[microsoft/webui-benchmarks](https://github.com/microsoft/webui-benchmarks):
every listed configuration is measured from one clean public source revision
rather than a selective refresh. The page and its downloadable JSON extract
disclose exact versions, response modes, sampling counts, partial
renderer-private sample availability, and saturation probe warnings. Do not
treat a single measured server round as statistical proof of a universal
framework winner.

A publishable comparison needs inspectable source and revisions, versions,
environment, workload, response mode, sample counts, uncertainty, exclusions,
and raw artifacts. Keep server and browser metrics separate.
