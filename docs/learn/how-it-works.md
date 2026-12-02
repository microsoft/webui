---
description: Follow a WebUI template from compilation through native server rendering to optional browser hydration.
---

# How It Works

WebUI separates the files you author from the work each request and browser
must do. The important boundary is simple: **the server renders templates with
data, not by running your component TypeScript.**

<rendering-diagram></rendering-diagram>

The diagram describes responsibilities, not measured timings. In a normal SSR
deployment, `protocol.bin` stays on the server. The browser receives HTML and
the assets needed by the page.

## Build Phase

A small interactive app has these inputs:

| File | Responsibility |
| --- | --- |
| `src/index.html` | Page document and component placement |
| `src/my-counter/my-counter.html` | Component structure and bindings |
| `src/my-counter/my-counter.css` | Paired component styles |
| `src/my-counter/my-counter.ts` | Optional browser behavior |
| `src/index.ts` | Imports the component definitions used by the page |

`webui build` discovers templates, validates their syntax, and compiles them
into `protocol.bin`. It also prepares the chosen CSS output. Rebuild when those
sources change, not for each request.

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

```bash
npx webui build ./src --out ./dist --plugin webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
pnpm exec webui build ./src --out ./dist --plugin webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
yarn run webui build ./src --out ./dist --plugin webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
bun run webui build ./src --out ./dist --plugin webui
```

</webui-press-tab-panel>
</webui-press-tabs>

This low-level command **does not bundle application TypeScript**. Bundle the
browser entry with your bundler and load its output from the page. The
[Add interaction lesson](/start/add-interactivity#bundle-the-browser-entry) provides a
complete esbuild setup.

### Production builds

The lessons use a development browser bundle. Before deploying an interactive
app, define `__WEBUI_DEV__` as `false` and enable minification in your bundler
configuration, then rebuild the browser entry and the WebUI templates.

`webui build` emits `dist/protocol.bin` and component styles. The protocol is a
server artifact, not an HTML file to open in a browser. Your
[production host](/build/integrations/) loads it once and renders with request
data. Serve the browser bundle and generated styles at the URLs used by the
page.

For static HTML output instead of request-time rendering, use
[WebUI Press](/reference/webui-press/).

## Server Render Phase

Your production host loads the compiled protocol once at startup and reuses it
for requests. For each page it supplies JSON state and a request path. The
renderer combines static template content with bindings, conditions, and loops
to produce HTML.

The development command `webui serve` handles compilation and preview rendering
for you. In production, your [host integration](/build/integrations) owns
data access, request handling, asset delivery, and error responses.

### What the handler does NOT do

- Reparse your HTML templates on every request.
- Run component constructors, hooks, or TypeScript to discover initial values.
- Bundle browser code or replace your backend's authorization and data layer.

Native rendering is still computation: state preparation, condition evaluation,
loops, output allocation, and transport all contribute to the request cost.

### Light DOM, Shadow DOM, and CSS Strategies

Unwrapped component templates default to open Shadow DOM. A sole
`<template shadowrootmode="open">` makes that choice explicit (including for
Shadow islands inside a Light build). A sole bare `<template>` selects Light
DOM, and `--dom light` changes the fallback for unwrapped components.

| Mode | Authoring consequence |
| --- | --- |
| Light | Content renders inside the custom-element host. CSS is global in its containing tree; use ordinary selectors such as `my-card .title`, native `@layer`, and CSS custom properties. |
| Shadow | Content renders in an open declarative Shadow root. CSS has a native boundary; `:host` and `<slot>` are available. |

CSS delivery is orthogonal to DOM mode:

- **`--css link`** (default): emits external cacheable stylesheets referenced in
  cascade order.
- **`--css style`**: embeds CSS inline in rendered HTML so no separate
  stylesheet requests are needed.
- **`--css module`**: uses native CSS module scripts with an SSR `<style>`
  fallback.
- **`--css-bundle`**: composes with `link` or `style` to merge compatible
  component stylesheets into shared chunks (including bundled Light DOM CSS)
  without altering cascade order.
- **Design tokens (`--theme`)**: resolves CSS custom properties at build time;
  see [design tokens](/learn/css-tokens).

Both DOM modes display server-rendered content without component JavaScript in
a browser with the required platform support. The choice affects styling and
composition, not whether the server can render data.

## Client Hydration Phase

Importing a component definition registers a custom element. With
`@microsoft/webui-framework`, that element connects its behavior to the HTML
already rendered by the server.

### How hydration works

From an author's perspective:

1. The page loads the bundled entry module and calls `startRuntime()`.
2. The entry imports the interactive component definitions.
3. The runtime adopts their existing DOM and connects targeted bindings and
   direct `EventListenerObject` listeners without re-rendering first paint.
4. Changes to `@observable` and `@attr` properties schedule microtask-batched
   DOM updates, invoke `<property>Changed()` hooks synchronously when live, and
   can be observed with `await this.$whenRendered()`.

Use `hydratedCallback()` for behavior that needs the component's DOM or refs,
and `disconnectedCallback()` for cleanup. Components can also subscribe to any
framework-agnostic external client store in `hydratedCallback()` and assign
updates to `@observable` properties. Do not write initial display state in a
constructor and expect the server HTML to change.

### Islands, Layered Hydration, Lazy Packs, and Streaming

Components with no authored behavior need no matching module or empty class.
A scriptless page ships `0 B` of browser JavaScript. In an interactive
application, scriptless hosts may activate later for state updates or
navigation.

Beyond eager hydration for visible roots, WebUI provides distinct loading and
hydration controls:

- **Visibility-deferred hydration (`w-hydrate="lazy"`):** keeps SSR HTML in
  place and delays binding/listener attachment until viewport relevance.
- **Offscreen rendering + hydration deferral (`w-render="lazy"` +
  `w-reserve-block-size`):** pairs `content-visibility: auto` with visibility
  hydration for repeated offscreen items.
- **Interaction-triggered hydration (`w-hydrate="interaction"`):** keeps one
  visible shell or offscreen singleton unloaded until pointer, focus, keyboard,
  or click intent.
- **Progressive streaming hydration (`<boundary>`):** flushes independently
  paced server regions and activates completed children while slower parent
  regions are still streaming.
- **Lazy conditional template packs (`<if condition="..." lazy>`):** compiles
  inactive conditional UI and its exclusive CSS into static content-addressed
  template packs fetched on demand (or warmed via `intent`, `idle`, `eager`, or
  `$prefetch()`) alongside bundler-split component scripts.
- **Standalone component assets (`--emit-component-assets`):** compiles
  non-routed deferred root components into static ESM inputs for your
  application bundler without keeping them in `protocol.bin`.

Nested hydration respects parent ownership. See [Hydration](/build/hydration),
[Lazy component policies](/learn/directives/lazy), and
[Lazy template bodies](/learn/lazy) for lifecycle rules and tradeoffs.

## Nested Server-Authoritative Routing

Declare nested routes directly in HTML with `<route>` and place one
`<outlet />` per route level where child pages mount. Routes nest to arbitrary
depth with path parameters, allowlisted query attributes, and `keep-alive`.

On the first request, the native server renders the matched route chain and its
CSS closure. Adding the optional, tree-shakeable
`@microsoft/webui-delivery` router upgrades internal navigation to JSON or
NDJSON partial updates that keep unchanged parent shells mounted and unlock
opt-in policies:

- Client `static loader()` and `static action()` methods on route components
- Tagged navigation cache (`cache-tags`) and automatic mutation invalidation
  (`invalidates`)
- Hover/intent preloading (`routePreload`)
- Build-validated `pending` loading UI and `error` boundaries

See [Routing](/build/routing) for configuration and server contracts.

## The SSR Mental Model

### The server is the source of truth for the initial render

Every value needed by the initial template must be available in server state
or supplied through the component's template attributes. A TypeScript field
initializer is not a server-side data source.

```json
{ "title": "My counter", "count": 0 }
```

Missing text paths render empty. A whole-binding attribute is omitted for a
missing or `null` value; `""`, `0`, and `false` remain attribute values.
A missing condition identifier is falsy.

### Derived state belongs in the server or the template

Text bindings look up paths; they do not execute arbitrary JavaScript.
Conditions support a limited expression language:

```html
<h1>{{title}}</h1>
<p>{{items.length}} items</p>
<if condition="items.length > 0">
  <p>Your list is ready.</p>
</if>
```

Compute formatting, arithmetic, and other complex initial values in your
backend. The [directive reference](/learn/directives/) lists the
supported syntax.

### The client handles interactivity after hydration

Event handlers can update observables, call APIs, or move focus. Those client
changes do not automatically persist to the server. Your application decides
how to save changes and handle failed requests.

Treat hydration state as public. Automatic build-time state projection (and
`compileProjection()` from `@microsoft/webui/build.js` when supplying external
bundler proof) narrows initial browser payloads to proven `@observable`,
`@attr`, and event-argument reads; it is not a secrecy boundary. Never put
credentials or private tokens in render state.

## What Makes This Fast

Performance in WebUI comes from minimizing work and memory on both the server
and the browser:

- **High server throughput and low server memory:** `webui build` removes
  template parsing and expression compilation from the request path. Production
  hosts load and index `protocol.bin` once and share it immutably across
  requests. In Rust, the handler renders directly from borrowed state without a
  JavaScript runtime, JIT warmup, or garbage collector, keeping CPU per request
  and server RSS low.
- **Efficient streaming SSR:** `StreamingResponse` and `<boundary>` write
  incremental chunks directly into a backpressured transport writer instead of
  buffering full HTML documents, retaining only a bounded projection of parent
  state across checkpoints and pairing with a `<= 32 KiB` raw / `<= 11 KiB`
  gzip (~10.8 KiB gzip measured) early streaming bootstrap.
- **Low browser memory and startup cost:** Light DOM (`--dom light`) avoids
  per-component Shadow root markup and repeated style ownership on large lists.
  Scriptless components ship `0 B` of browser JavaScript, automatic build-time
  state projection narrows initial JSON state, deferred hydration and
  `<if lazy>` packs keep offscreen or inactive work out of startup, and
  hydration adopts live SSR DOM with shared `EventListenerObject` listeners and
  exact-capacity tracking arrays instead of rebuilding first paint or
  allocating per-binding closures. Client runtime bundle budgets are enforced
  in CI (see
  [client runtime bundle budgets](/build/performance#client-runtime-bundle-budgets)).

For coding agents, WebUI also ships an offline, version-matched
[AI authoring reference](/ai) (`webui init --ai-skill` / `webui-reference`) and
structured JSON build diagnostics (`--format json`).

These are mechanisms, not universal timing guarantees. Follow the
[performance guide](/build/performance) to measure server and browser
work separately, or inspect the official
[benchmark results](/reference/benchmarks/) (including Rust Light DOM
complete/streaming throughput, CPU/request, and server/browser memory).
