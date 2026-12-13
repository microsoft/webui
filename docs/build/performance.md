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
| Default buffered runtime (`startRuntime()` + `WebUIElement`) | Pure-ESM minimal core (~54 KB raw / ~19.2 KB gzip) with **0 B** CSS strategy runtime, **0 B** `static-host`, and **0 B** `render-completion` — sufficient out of the box for styleless apps and Light DOM SSR-only Link/Style pages | Tight raw (55 KB) and gzip (20 KB) startup ceilings and module exclusions enforced in `packages/webui-delivery/src/bundle-boundaries.test.ts` |
| Opt-in capability composition (`startRuntime({ styles, staticHosts, renderCompletion })`) | Pure-ESM opt-in for only the CSS strategy your build uses (`lightLinkStyles`, `linkStyles`, `inlineStyles`, `moduleStyles`), dormant `staticHosts`, and `$whenRendered()` `renderCompletion` — tree-shakes in every bundler with zero defines | Per-strategy module exclusions and gzip ceilings enforced in `bundle-boundaries.test.ts` |
| Template-pruned runtime (`__WEBUI_FEATURES__` / `createRuntimeDefines()`) | 5-bit protocol-derived bitmask (`FOR`, `RAW_HTML`, `CLIENT_MOUNT`, `STREAMING`, `CONDITIONS`) dropping unused `TemplateElement` subsystems automatically in `webui app build` or via `createRuntimeDefines()` in custom bundlers | Per-profile exclusions, gzip ceilings, and Rolldown DCE tests enforced in `bundle-boundaries.test.ts` and `treeshake_defines.rs` |
| Per-island event delegation (`island-delegation.js`) | ~1.7 KB gzip global document-level event delegator (`installIslandDelegation()`) with zero framework core imports, zero `customElements.define()`, and zero `#webui-data` parse at page load; loads and replays clicks per interacted island | Raw/gzip ceilings and core-exclusion assertions enforced in `bundle-boundaries.test.ts` and `island-delegation.spec.ts` |
| Progressive streaming early bootstrap (`streaming.js`) | Streams and gates checkpoints before the application bundle loads, without pulling in authored rendering or routing | Raw and gzip bootstrap ceilings enforced in `bundle-boundaries.test.ts` and `streaming-bootstrap.spec.ts` |
| Optional `<if lazy>` runtime (`lazy.js`) | Added over the buffered runtime only when lazy template packs are used (automatically enabling `renderCompletion`), with no routing or unselected CSS dependency | Incremental and total Brotli ceilings enforced in `bundle-boundaries.test.ts` |
| Component-assets startup (`--emit-component-assets`) | Startup graph for non-routed deferred UI; deferred component chunks load on demand | Startup and cold-chunk ceilings enforced in `examples/app/component-assets/tests/performance-budget.mjs` |
| Optional client router (`@microsoft/webui-delivery/router.js`) | Tree-shakeable by policy; JSON-only excludes NDJSON decoding, cache, actions, preloading, boundaries, and transitions, and shares template/style code once with the framework | Tree-shaking and shared-code boundaries enforced in `bundle-boundaries.test.ts` |

Always set `__WEBUI_DEV__` to `false` and enable minification and tree-shaking
in production builds so development diagnostics and unselected router or
hydration coordinators are excluded.

### Pure-ESM opt-in capabilities and build-time template pruning

`startRuntime(options?)` is lean by default in every bundler without requiring
bundler defines:

- **Styleless or Light DOM SSR-only Link/Style apps:** call `startRuntime()`
  with no `styles` option — SSR already emits every stylesheet into `<head>`, so
  client CSS runtime is **0 B**.
- **Styled Shadow DOM or client-mounted components:** pass the single strategy
  matching your build — `lightLinkStyles` (`styles/light-link.js`), `linkStyles`
  (`styles/link.js`), `inlineStyles` (`styles/style.js`), or `moduleStyles`
  (`styles/module.js`). Pass an array (`styles: [linkStyles, inlineStyles]`)
  only if a single bundle dynamically serves multiple strategies.
- **Scriptless dormant hosts / `$whenRendered()`:** opt in via `staticHosts`
  (`@microsoft/webui-framework/static-hosts.js`) and `renderCompletion`
  (`@microsoft/webui-framework/render-completion.js`). Importing `lazy.js` or
  `virtual/*` enables `renderCompletion` automatically.

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';

startRuntime({ styles: linkStyles, staticHosts });
```

On top of pure-ESM capability selection, `webui app build` automatically derives
a 5-bit `__WEBUI_FEATURES__` bitmask from the compiled protocol (`FOR`,
`RAW_HTML`, `CLIENT_MOUNT`, `STREAMING`, `CONDITIONS`) and passes it to Rolldown
so unused `TemplateElement` subsystems (`element/diff.ts`, raw `Range` patching,
`$wire` cloning, streaming hooks, `<if>` conditions) are dead-code-eliminated.
For custom Vite, Rollup, Rolldown, or esbuild builds, pass
`createRuntimeDefines()` from `@microsoft/webui/build.js` (or
`@microsoft/webui/chunks.js`) into your bundler's `define` config:

```typescript
import { createRuntimeDefines, prepareBuild } from '@microsoft/webui/build.js';

const prepared = prepareBuild({ appDir: './src', plugin: 'webui', css: 'link', dom: 'light' });
// Passes { __WEBUI_DEV__: "false", __WEBUI_FEATURES__: "<bitmask>" }
const define = createRuntimeDefines(prepared);
```

For content/feed pages with scattered interactive islands,
`installIslandDelegation()` from `@microsoft/webui-framework/island-delegation.js`
(also re-exported from `interaction-hydration.js`) ships a ~1.7 KB gzip
document-level delegator with zero framework core code at startup — loading,
hydrating (ancestor-first for nested islands), and replaying clicks per
interacted island tag (plus optional `on: 'visible'` / `on: 'idle'` triggers).

### SSR-only template HTML elision & inert static hosts

When a component is proven SSR-only at build time (never referenced inside
`<for>`, `<if>`, `<route>`, lazy fragments, or `--emit-component-assets`, and
owning no `<if>`/`<for>` structural blocks), WebUI elides its root
`TemplateMeta.h` static HTML string from initial buffered `#webui-data` and
streaming checkpoints while retaining the full template in `protocol.bin` for
partial navigation. Completely inert styleless Light DOM SSR-only scriptless
components (no script, no CSS, no bindings, no roots, non-streaming) are
omitted from initial `#webui-data.templates` altogether — avoiding both wire
bytes and custom-element upgrades while leaving semantic tags intact for CSS
`@scope`. Pass `--keep-client-templates` to `webui build` or `webui serve` (or
`keepClientTemplates: true` in `BuildOptions`) if a host imperatively creates
SSR-only tags via `document.createElement()`; `webui app build` enables this
automatically when source scripts reference `createElement`.

### Compile-time inlining of pure Light-DOM scriptless leaves

On one-shot `--plugin webui` builds where client class ownership is complete
before template compilation (`webui build`, `webui serve`, or `webui::build()`
without `--keep-client-templates` or a pending projection manifest), pure
Light-DOM scriptless leaf components (effective Light DOM, no authored
`.ts`/`.js` module, no `w-render`/`w-hydrate` policy, and no `<boundary>`,
`<route>`, `<outlet>`, `<if lazy>`, or named `<for id>`) are automatically
inlined into their enclosing component templates at build time within strict
depth and size budgets. Split builds (`prepare_build` / `prepareBuild`, used by
`webui app build` and `webui app dev`) and builds with a pending projection
manifest disable this inlining pass separately from SSR-only template elision
so standalone templates stay available when late class ownership arrives at
`finish()`. Inlining is all-or-nothing per component tag:

- The outer `<my-leaf ...>` tag and all non-complex HTML attributes (`class`,
  `data-*`, `aria-*`, dynamic attributes) remain in SSR and client DOM, so CSS
  selectors and `@scope` rules match unchanged.
- `:prop` complex bindings are substituted directly into the parent's compiled
  flat slot table (`dp`/`p`/`tx`/`a`/`c`/`r`) and stripped from the host tag.
- Paired `.css` stylesheets remain registered in the enclosing style closure in
  exact cascade order across `Link`, `Style`, `Module`, and `--css-bundle`.
- Fully inlined leaves emit no `TemplateMeta` entry and never register via
  `customElements.define()`, eliminating per-instance custom-element upgrades,
  `TemplateInstance` allocations, and SSR component scope switches.
- `<for>`-owning leaves are never inlined directly into eagerly hydrating
  scripted parents so dormant SSR boundaries stay `O(1)` at startup, and
  `--keep-client-templates` opts out of inlining for imperative
  `document.createElement()` hosts.

## Project only the state hydration needs

The WebUI plugin projects client state automatically:

```bash
webui build ./src --out ./dist --plugin webui
```

For proven components, WebUI narrows initial state to the `@observable` and
`@attr` properties — and omits non-boolean `@attr` keys from `#webui-data.state`
when build-time call-site proof shows every call-site unconditionally
serializes that HTML attribute on the host element (static literals and mixed
template attributes; bare dynamic `attr="{{expr}}"` stays in state so `null`
values are preserved, along with `navigation_keys`, boolean `@attr`, `:complex`
props, and `@observable` state). Read the [source requirements](/build/hydration#build-time-state-projection)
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

When you want component-level style isolation in Light DOM without Shadow DOM
wrapper overhead or synthetic HTML attributes, author native CSS `@scope`
directly in your component `.css` (for example `@scope (my-card) { ... }` or
donut scoping `@scope (my-card) to (my-child) { ... }`). WebUI preserves native
`@scope` cleanly through `--minify` and `--css-bundle` with zero client JS.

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
