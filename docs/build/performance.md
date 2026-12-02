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

WebUI enforces production bundle ceilings in CI (minified ESM,
`__WEBUI_DEV__ = false`) so runtime growth is caught before release:

| Entry / mode | CI-enforced budget | Notes |
| --- | --- | --- |
| Scriptless SSR page | `0 B` | No browser runtime required |
| Default buffered runtime (`startRuntime()` + `WebUIElement`) | `<= 89,350 B` raw / `<= 29,619 B` gzip | Includes Link, Style, and Module CSS handling (~28.9 KB gzip measured) |
| Progressive streaming early bootstrap (`streaming.js`) | `<= 32 KiB` raw / `<= 11 KiB` gzip | Streams and gates checkpoints before the app bundle loads (~10.8 KiB gzip measured) |
| Optional `<if lazy>` runtime (`lazy.js`) | `<= 3,100 B` Brotli added | Added over the buffered runtime only when lazy template packs are used |
| Component-assets startup (`--emit-component-assets`) | `<= 94,500 B` raw / `<= 30,000 B` gzip (`<= 26,650 B` Brotli) | Startup graph for the component-assets app; deferred components load on demand |
| Optional client router (`@microsoft/webui-delivery/router.js`) | Tree-shakeable by policy | JSON-only excludes NDJSON decoding, cache, actions, preloading, boundaries, and transitions (~11.1 KB gzip standalone; shares template/style code once with the framework) |

Always set `__WEBUI_DEV__` to `false` and enable minification and tree-shaking
in production builds so development diagnostics and unselected router or
hydration coordinators are excluded.

## Project only the state hydration needs

The WebUI plugin projects client state automatically:

```bash
webui build ./src --out ./dist --plugin webui
```

For proven components, WebUI narrows initial state to the `@observable` and
`@attr` properties. Read the [source requirements](/build/hydration#build-time-state-projection)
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
size, and lets one stylesheet serve the page. In the uniform official 100-todo
campaign on the same Rust/Actix host, Light DOM vs Shadow DOM recorded
`1,741.15` vs `1,396.8 req/s` complete, `1,569.3` vs `1,185.75 req/s`
streaming, `118.64` vs `148.09 MiB` server peak RSS, `2.14` vs `2.47 MiB`
post-GC JS heap, `42.4` vs `49.28 MiB` renderer private memory, and `52` vs
`72 ms` LCP.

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
boundary and runs without a server-side JavaScript engine or garbage collector.

When rendering throughput or server memory is the measured bottleneck:

- load and index `protocol.bin` once and share the immutable `Protocol` across requests
- reuse request-state shapes and output buffers where safe
- prefer Light DOM (`--dom light`) on large repeated surfaces to avoid per-root Shadow markup and style overhead
- render directly in Rust (`webui-handler`) to avoid host-to-native serialization and runtime GC overhead

### Official campaign measurements (Rust Light DOM)

In the uniform official 100-todo campaign
([`microsoft/webui-benchmarks`](https://github.com/microsoft/webui-benchmarks)
commit `aee2a043de24f124fd9dddae228285f5964f731a`, WebUI `3.0.4`, 1 CPU, 64
connections, 1 x 20 s measured round per server mode; 10 isolated Chromium
156.0.8078.4 desktop runs), `WebUI / Light DOM / Rust / Actix` recorded:

| Metric | Rust Light DOM (`webui-rust-actix`) | Context in the same campaign |
| --- | --- | --- |
| Complete SSR throughput | **1,741.15 req/s** (`42.48 ms` p95) | `0.58 ms/req` CPU; `118.64 MiB` peak RSS (`68.19 MiB` load-delta RSS) |
| Streaming SSR throughput | **1,569.3 req/s** (`44.62 ms` p95) | Retains **90.1%** of complete RPS; `0.64 ms/req` CPU; `130.48 MiB` peak RSS; **36.19 MiB** streaming load-delta RSS |
| Browser JS heap (post-GC) | **2.14 MiB** | Tied lowest across Light DOM WebUI hosts (10 isolated runs) |
| Browser renderer private memory | **42.4 MiB** | 8/10 isolated runs (2 unavailable) |
| Browser pre-interaction LCP | **52 ms** | Unthrottled lab measurement across 10 isolated runs |

Compared with Node (`556.5 req/s` complete, `293.7 MiB` peak RSS) and Bun
(`685.65 req/s` complete, `167.07 MiB` peak RSS) running the same Light DOM
protocol in the same campaign, keeping rendering inside Rust delivered higher
throughput and substantially lower server RSS while keeping browser JS heap
(`2.14 MiB`) and LCP (`52 ms`) matched. See the full 15-configuration tables
and sampling limits on the [benchmark page](/reference/benchmarks/).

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

When you do stream, WebUI is built to avoid the throughput collapse and memory
growth common in document-buffering SSR streams:

- `StreamingResponse` writes completed chunks directly into a flush-capable,
  backpressured writer rather than buffering the entire response in memory.
- Across `<boundary>` checkpoints, the session retains only a bounded
  projection of parent state instead of cloning the whole state tree on every
  resume.
- On the browser, `@microsoft/webui-framework/streaming.js` keeps early
  bootstrap within `<= 32 KiB` raw / `<= 11 KiB` gzip (~10.8 KiB gzip measured)
  and hydrates completed regions before slower parent sections finish.
- In the official campaign above, Rust Light DOM streaming retained **90.1%**
  of complete throughput (**1,569.3 req/s** at `44.62 ms` p95, `0.64 ms/req`
  CPU) while adding only **36.19 MiB** load-delta RSS under 64 concurrent
  connections.

For Rust streaming integrations, move freshly loaded state into
`StreamingResponse::start` and `resume` when the caller no longer needs it.
Passing owned state avoids cloning its retained projection. Keep borrowed
state when caller ownership is required. See [Rust streaming SSR](/build/integrations/rust#streaming-ssr).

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

The dedicated [benchmark page](/reference/benchmarks/) publishes the uniform
official campaign from
[microsoft/webui-benchmarks](https://github.com/microsoft/webui-benchmarks):
all 15 configurations measured from one clean source revision against released
WebUI 3.0.4. It discloses the single 20-second measured server round per
response mode, 10 isolated Chromium desktop runs per configuration, partial
renderer-private sample counts, and 128-connection saturation probe warnings.
Do not treat one server round as statistical proof of a universal framework
winner.

A publishable comparison needs inspectable source and revisions, versions,
environment, workload, response mode, sample counts, uncertainty, exclusions,
and raw artifacts. Keep server and browser metrics separate.
