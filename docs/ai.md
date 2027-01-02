---
layout: page
title: "WebUI authoring reference"
description: "Core application-authoring rules for coding agents: composition, templates, CSS, state, browser behavior, and task-specific guides."
---

# WebUI Framework - AI Reference

> **Authoring reference for coding agents.** Read the rules before generating
> WebUI application code. Use the linked guides for detailed API options and
> platform-specific constraints.
>
> Install the project-local loader with `webui init my-app --ai-skill` for a
> native application, or
> `npx skills add microsoft/webui --skill webui-reference` for an SDK-consuming project.
> The latter accepts `--global` for use across projects. See
> [AI Coding Agents](/start/installation#ai-coding-agents).
> Native applications use `webui reference --path` to locate their
> version-matched offline reference and its adjacent `docs/` guides without
> Node/npm. In a package-consuming app the loader reads the installed
> `@microsoft/webui/ai.md` and the
> relevant guides bundled alongside it. Upgrading `@microsoft/webui` updates
> both. In the framework source checkout, it reads `docs/ai.md` and the
> corresponding source guides.
>
> In source Markdown, links starting with `/start/`, `/learn/`, `/build/`, or
> `/reference/` are relative to the `docs/` root. The installed package uses
> relative links to its local Markdown files. The
> [documentation site](https://microsoft.github.io/webui/) tracks the current
> release and may differ from an older installed version.

## How to use this reference

Use this page for everyday UI authoring and composition. Specialized features
are opt-in, not prerequisites for a WebUI application. Before implementing one,
read its guide rather than inferring setup or API details from this summary.
In the framework source checkout, use the corresponding file under `docs/`.
In a consuming app, follow local links to the adjacent version-matched guides.
Keep the native CLI aligned with `webui.toml`, or keep `@microsoft/webui` and
`@microsoft/webui-framework` at matching versions when using the Node SDK.
Do not substitute the latest website for a missing guide.

| When the task involves | Read before implementing |
|---|---|
| On-demand UI and lazy conditional bodies | [Lazy UI](/learn/lazy) |
| Deferred rendering or hydration | [Policy selection](/learn/directives/lazy) and [hydration setup](/build/hydration) |
| Large virtualized lists or 2D grids | [Virtualized lists and grids](/learn/directives/virtual) |
| Progressive streaming | [Boundary rules](/learn/directives/boundary) and [streaming integration](/build/hydration#progressive-streaming-hydration) |
| Routing or separately loaded component assets | [Routing](/build/routing) or [static component assets](/learn/interactivity#loading-static-component-assets) |
| Markdown sites built with WebUI Press | [Press reference](/reference/webui-press) |
| Server bindings or custom build pipelines | [Integrations](/build/integrations/) and the [CLI reference](/reference/cli/) |

### Capabilities and runtime budgets at a glance

- **DOM and CSS strategies:** Open Shadow DOM (default) or global Light DOM
  (`--dom light`, bare `<template>`, or explicit `<template shadowrootmode="open">`
  islands); `--css link`, `style`, or `module`; `--css-bundle` chunk grouping;
  `--minify` CSS minification for `.css` files and `<style>` tags;
  native `@layer` and author-written `@scope`; and build-time CSS tokens (`--theme`).
- **Layered hydration, lazy packs, and component assets:** Scriptless islands
  (no browser JavaScript required), visibility deferral (`w-hydrate="lazy"`),
  offscreen rendering + hydration deferral (`w-render="lazy"`), interaction
  hydration (`w-hydrate="interaction"`), progressive streaming (`<boundary>`),
  static conditional template packs (`<if lazy>`), and bundler-owned standalone
  component assets (`--emit-component-assets`).
- **Reactive state and optimized direct events:** Low-level `@observable` and
  `@attr` microtask-batched updates, `<property>Changed()`, `$whenRendered()`,
  automatic build-time state projection (`compileProjection()`), external store
  composition, and direct `EventListenerObject` listeners (shared dispatch with
  no per-binding closures, exact-capacity tracking arrays, deterministic
  cleanup, plus opt-in root host listeners).
- **Nested server-authoritative routing:** Multi-level `<route>` and
  `<outlet />` (one outlet per level), `keep-alive`, `static loader()`,
  `static action()`, tagged cache and invalidation, `routePreload`, pending and
  error boundaries, and tree-shakeable JSON or NDJSON partial navigation, plus
  an opt-in zero-JS MPA preset (`MpaNavigationConfig` / `webui-press`
  `mpaNavigation`) emitting CSP-nonced Speculation Rules and cross-document
  `@view-transition`.
  Light DOM routes using `--css link` handle stylesheet readiness on navigation;
  no host-side preload or filename convention is needed.
- **CI-enforced client bundle budgets:** Scriptless pages require no browser
  runtime; the default buffered runtime, separate progressive streaming early
  bootstrap, opt-in `<if lazy>` runtime, component-assets startup, and
  tree-shakeable router policies each enforce production size ceilings in CI
  (with development diagnostics stripped when `__WEBUI_DEV__` is `false`). See
  [Performance](/build/performance#client-runtime-bundle-budgets) and
  [Official cross-framework benchmarks](/reference/benchmarks/).

## Rules

Keep structure in templates, styling in CSS, and authored JavaScript focused
on browser behavior.

### 1. The template is the UI

All UI structure lives in `.html` template files. There is no other way to
create UI.

- Never `document.createElement()`, `innerHTML`, `insertAdjacentHTML`,
  `appendChild`, `cloneNode`, or `new DOMParser()` to build UI.
- Show and hide with `<if>`. Repeat with `<for>`. Swap regions with `<outlet>`.
- If the markup you need does not exist yet, add it to the template and gate it
  with `<if>` - do not build it from JavaScript.
- **The single exception** is mounting a lazily loaded component through the
  component-asset API into an explicit `w-ref` slot. Prefer template-driven
  mounting where available. See
  [Lazy component mounting](#lazy-component-mounting).

### 2. CSS owns all styling and animation

All styling lives in `.css` files. All animation is declarative CSS.

- Never `el.style.color = ...`, `classList.add/remove/toggle`,
  `setAttribute('style', ...)`, `adoptedStyleSheets`, or injected `<style>` tags.
- To style from state, bind an attribute in the template and select on it in CSS:
  `?data-active="{{isActive}}"` plus `[data-active] { ... }`.
- Animate with `transition`, `@keyframes`, `@starting-style`, and view
  transitions. Never `element.animate()`, `requestAnimationFrame` tweening,
  `setInterval` timers, or a JavaScript animation library.

### 3. JavaScript is opt-in, and only for interactivity

A component needs **no** `.ts` file at all unless something interactive happens
in it. Scriptless components still render bindings, `<if>`, and `<for>` on the
server, and still activate for browser state and soft navigation.

- `WebUIElement`, `@observable`, and `@attr` are **optional**. Add them only
  when JavaScript actually reads or writes the value, or when the value is part
  of the component's public API that another module sets.
- A value that only appears in the template belongs in the server state JSON,
  not in an `@observable`.
- JavaScript is for event handlers, network calls, focus management, and
  imperative browser APIs. Nothing else.

### 4. Use the web platform

Prefer a built-in HTML element or modern CSS feature over a hand-built one.

- `<dialog>` over a div-based modal. `popover` over a JS dropdown.
  `<details>` over a JS accordion.
- `:has()`, `@container`, `@starting-style`, `field-sizing`, `color-mix()`,
  `light-dark()`, `content-visibility`, `inert`, `@layer`.
- Native form validation, `<input type="...">` variants, `loading="lazy"`.
- No UI libraries, no CSS frameworks, no polyfills for baseline features.

## What to reach for

| You need | Use this | Not this |
|---|---|---|
| Show / hide a region | `<if condition="...">` | `el.hidden`, `style.display` |
| Render a list | `<for each="x in xs">` | `createElement` in a loop |
| Style from state | `?data-x="{{expr}}"` + CSS attribute selector | `classList.toggle` |
| Toggle a class-like variant | `?data-variant="{{mode == 'compact'}}"` | `className = ...` |
| Modal | `<dialog>` + `showModal()` | div overlay + z-index juggling |
| Dropdown / tooltip / menu | `popover` + `:popover-open` | JS positioning library |
| Accordion / disclosure | `<details><summary>` | click handler + height math |
| Tabs | radio inputs or `?data-selected` + CSS | JS show/hide of panels |
| Enter / exit animation | `@starting-style` + `transition-behavior: allow-discrete` | `element.animate()` |
| Looping animation | `@keyframes` | `requestAnimationFrame` loop |
| Page transition | `view-transition-name` + `::view-transition-*` | manual fade with JS |
| Responsive to container | `@container` | `ResizeObserver` + inline styles |
| Style a parent from a child | `:has()` | JS class propagation |
| Theme values | CSS custom properties + `--theme` | JS theme objects |
| Derived boolean | `<if condition="items.length">` | `@observable hasItems` |
| Text that never changes on the client | server state JSON | `@observable` |
| Focus / scroll / measure | `w-ref="{el}"` + a `.ts` file | `querySelector` |
| Custom form control (FACE) | `WebUIFormElement` from `@microsoft/webui-framework/form.js` | Manual `attachInternals()` + hand-rolled disabled/validity plumbing |
| High-frequency token streaming | `createStreamText()` from `@microsoft/webui-framework/stream-text.js` + `w-ref` | Reassigning a growing `@observable` string on every token |

## Mental model

**Trusted Types & CSP Nonces:** WebUI automatically uses its private `webui` policy for compiled
templates and generated CSS import maps by default (no setup call needed). Hosts with a
custom CSP policy allowlist can pass `trustedTypes: trustedTypesPolicy(name | policy | undefined)`
to `startRuntime()` or `startStreaming()` to select a custom policy name (cached per
window/name), inject a pre-created `{ createHTML, createScript? }` policy object, or
restore `'webui'`. To enforce Trusted Types, use `require-trusted-types-for 'script'; trusted-types webui` (or your custom
policy name) alongside a nonce CSP. Dynamic `<link>`/`<style>` elements resolve nonces via
`resolveCspNonce(doc?)` (`window.__webui.nonce` → `<meta name="webui-nonce">`). Share one
framework module across bundles. With `startRuntime()`, native WebUI routes support both
JSON and NDJSON partial navigation under enforcement, including compiled
conditions on cold routes. Rebuild and deploy compiler output and browser
packages together. Raw triple-brace state HTML, FAST strings, and arbitrary scripts/URLs are not promoted. See
[Trusted Types](/build/hydration#trusted-types).

```text
HTML + CSS                  -- build -->          protocol.bin
protocol.bin + JSON state    -- native render -->  HTML
HTML + optional browser JS   -- hydrate -->        interactive components
```

Native `webui app` commands build templates and bundle optional browser code
together. With the lower-level `webui build` command, bundle browser code separately.
A supported native host loads the protocol once and supplies JSON state for
each render. Ordinary SSR sends HTML and assets to the browser, not
`protocol.bin`. Browser interactivity uses the optional framework runtime;
static HTML still has transfer, parsing, layout, paint, and memory costs.

1. **Every template binding should exist in the server state JSON.** If the
   template uses `{{title}}`, the server must provide `{ "title": "..." }`.
   Missing text paths render empty. Whole-binding attributes are omitted for
   missing or `null` values; `""`, `0`, and `false` remain attribute values.
   Mixed attributes retain their static text. When a parent binds a forwarded
   whole-value component attribute (`href="{{missing}}"`) or property
   (`:items="{{missing}}"`) whose source does not resolve during SSR, the
   binding stays absent inside the component (shadowing any colliding global
   key) rather than forwarding `""`; ordinary host-only attributes (`class`,
   `style`, `role`, and `data-*`) stay on the host. A missing condition
   identifier is falsy, so `path` is false and `!path` is true. No error is
   raised.
2. **Derived state belongs in the template or the server.** Use expressions like
   `items.length` or `status == 'active'`. Compute complex values server-side.
3. **The server is the source of truth for the initial render.** The client
   takes over after hydration for user interactions.
4. **Scriptless components are dormant, not dead.** Their bindings render on the
   server and contribute no initial bootstrap state. Compiler-owned hosts can
   still activate for browser-applied state, parent property writes, or soft
   navigation. Events and lifecycle code need a same-named `.ts` or `.js`.
5. **Hydration state is client-facing.** It reduces CPU and bytes but is not a
   secrecy boundary. Never put credentials or private tokens in render state.

## Project structure

Use [`webui init`](/reference/cli/#webui-init) to create a small two-page app
with a Rust (default), C, C++, .NET, Go, Node, or Bun server and one interactive
island. All hosts use the native frontend compiler. `--ai-skill` installs the
project-local reference loader offline.

C/C++/Go starters use a version-matched [standalone SDK](/build/integrations/ffi#standalone-native-sdk)
from `.webui/sdk` or `WEBUI_SDK_DIR`, never from npm. Go imports the
[official module](/build/integrations/go); .NET restores
[Microsoft.WebUI NuGet runtime assets](/build/integrations/dotnet) independently.
The native browser toolchain is installed separately from the SDK. Neither
native frontend compilation nor Rust/Go/C/C++/.NET rendering requires Node.
Node/Bun hosts retain runtime packages and server code.

```
my-app/
|- webui.toml                 <- Native application configuration
|- web/
|  |- index.html              <- Entry template
|  |- index.ts                <- Hydration entry point
|  |- my-component/
|  |  |- my-component.html    <- Component template
|  |  |- my-component.css     <- CSS (global in Light DOM, isolated in Shadow)
|  |  \- my-component.ts      <- Optional: only if interactive
|  \- static-widget/
|     |- static-widget.html   <- Scriptless: no .ts needed
|     \- static-widget.css
|- src/main.rs                <- Rust host (Cargo.toml at root)
\- dist/
```

The Go host uses root `go.mod` and `cmd/server/` instead. Other hosts use their
own root manifest. Rust/Go/C/C++/.NET native projects contain no `package.json`
or JavaScript build scripts. Native Node/Bun projects retain runtime
`package.json` and `server/http.mjs`. The manual lessons and Node-frontend
projects use `src/` for frontend sources instead of `web/`.

**Component discovery:**

- HTML files with a hyphen in the name are components
  (`my-card.html` -> `<my-card>`).
- CSS files with the same name are auto-paired.
- A same-named `.ts` or `.js` file opts the component into authored behavior.
  Most components should not have one.
- Discovery is recursive through subdirectories.

## Template syntax

### HTML structure

Write browser-valid HTML nesting. Native void tags are matched
case-insensitively, and direct `<col>` / `<tr>` runs receive the browser-implied
`<colgroup>` / `<tbody>` in compiled client metadata. When an `<if>` or `<for>`
controls table columns or rows, author the corresponding `<colgroup>` or
`<tbody>` explicitly so both SSR hydration markers stay in the same browser
parsing context.

### Text binding

```html
<span>{{user.name}}</span>
<p>{{items.length}} items</p>
```

- `{{expr}}` - HTML-escaped output (safe for user input)
- `{{{expr}}}` - raw/unescaped output (only for trusted content)

Ordinary text bindings do path lookups only. They cannot do arithmetic or call functions.

### Localized messages

```html
<button aria-label="{{@close}}">{{@close}}</button>
<p>{{@title "foo"}}</p>
<p>{{@title foo}}</p>
<p>{{@files items.length}}</p>
<p>{{@results count=n query=term}}</p>
```

`@` names a literal catalog key. `"foo"` is constant text; `foo` reads state
or a loop variable. Only the paths update. `{{strings.foo}}` remains ordinary
state. Use a single value or all named arguments. Catalogs map keys to text
with `{name}` placeholders or cardinal forms such as
`{"one":"{count} file","other":"{count} files"}`. Require a nonnegative
safe integer for the count. Use only text, `title`, `label`, `placeholder`,
`alt`, `aria-label` or `aria-description`. No translation HTML.

Compile the selected catalog against the build's `i18nManifest` before
publication. For server messages, **prepare `server.json` once**, separately
from state. Use the matching handle for HTML, partials and streams in
[Rust](/build/integrations/rust), [Node or AOT JS](/build/integrations/node#localized-messages),
the [C ABI](/build/integrations/ffi#prepared-locale-packs) or
[WASM](/build/integrations/wasm#prepared-locale-packs). The Dart, Go and .NET
wrappers cannot supply a server locale pack. For localized client
modules, configure `@microsoft/webui-framework/i18n.js` once per document
with `{ locale, load }` and await `prepareI18n(i18nScopes)` before activating
the entry or registering a component asset that exports `i18nScopes`.
Generated route and lazy loaders handle their own packs. Change language
by reloading. See [localized messages](/learn/directives/signals#localized-messages).

### Conditionals

```html
<if condition="isLoggedIn">
  <p>Welcome back, {{username}}!</p>
</if>

<if condition="!hasItems">
  <p>No items found.</p>
</if>

<if condition="status == 'active'">
  <span class="badge">Active</span>
</if>
```

Operators: `==`, `!=`, `>`, `<`, `>=`, `<=`, `&&`, `||`, `!`

**Constraints:** max 5 logical operators per expression; cannot mix `&&` and
`||` in one expression; no parentheses for grouping; no ternary; **no
arithmetic**. Unparenthesized mixed `&&`/`||` and expressions with `> 5` logical
operators emit a build-time parser warning (`unsupported-condition-operators`)
and fail AOT codegen with component/template and directive (`<if>` or `?attr`)
provenance.

Each side of a comparison is either a literal (number, quoted string, `true`,
`false`) or a dotted state path. Anything else is read as a path, so
`{{currentIndex == items.length - 1}}` looks up a key literally named
`items.length - 1`, finds nothing, and the condition is silently false. Have the
server send a precomputed `lastIndex` (or `isLast`) instead. Bare `.length` on an
array or string does work: `<if condition="items.length > 3">`.

### Lazy conditional bodies

```html
<if condition="settingsOpen" lazy>
  <h2>Settings</h2>
  <p>{{displayName}}</p>
</if>
```

```typescript
// Setting the condition is the whole API: the framework loads and renders the body.
this.settingsOpen = true;

// Only when code needs the body's DOM right away, such as before showModal():
await this.$whenRendered();
this.settingsDialog.showModal();
```

- The body is an ordinary template fragment, not a component. It keeps owner
  state, event methods, refs, and loop scope. Shadow/Light behavior is unchanged.
- An initially false body is omitted until needed; an initially true body
  renders on the server and hydrates normally.
- Each `<if lazy>` region compiles automatically into a code-split ES module
  wired through `aot/entry.client.mjs` (passing `client: registerAotClient` to
  `startRuntime()`). Without lazy regions, lazy-loading hooks are automatically
  tree-shaken out when using `webui app build`, `webui-press`, or
  `createRuntimeDefines()`.
- When passing `styleInventory` (`"<buildId>:<hex>"` or `"<hex>"`) on
  `RenderOptions` / `StreamOptions`, pass it only when those `componentStyles`
  definitions are already registered in the current `Document` (never across a
  fresh full-page navigation), and serve the resulting per-client HTML with
  `Cache-Control: private` / `no-store` (or `Vary` on the header/cookie carrying
  it) so shared caches never serve warm HTML to cold clients.
- Bare `lazy` is demand-loaded. Use `$prefetch(path?)` for selective warming.
  `lazy="intent"` warms on interactions anywhere in the owner.
- Sibling lazy regions share common components and sub-blocks via standard ES
  module imports so the bundler splits and deduplicates them once.
- Inline bodies do not split their owner's JavaScript. Put expensive behavior
  in independently loadable child components and enable bundler code splitting.
- Avoid static value imports of `<if lazy>`-only components from eager modules
  (use `import type` when only TypeScript types are needed); builds emit a
  `lazy-static-import-defeat` warning naming the region, component, and
  importer. For Vite/Rollup/Rolldown multi-route apps, use
  `createManualChunks()` / `createAdvancedChunks()` from
  `@microsoft/webui/chunks.js` with `chunkGroups` to coalesce co-loaded route
  and lazy-region components without crossing `<if lazy>` boundaries.
- State remains application-owned; lazy regions never fetch it. Await
  `$whenRendered()` only before using body DOM; it is a pure completion observer
  and never retries failed regions. Handle activation failures through its
  rejection or the owner's `lazyerror` (`{ region, url, error, transient }`) and
  `lazyload` (`{ region, url, recovered }`) events; reset and re-enable the condition
  to retry transient failures.
- Closing a region does not unload JavaScript.
- `<if>` accepts `condition`, optional `lazy`, and optional `@window:*` /
  `@document:*` global event listeners. `id`, local `@event`, and other
  attributes fail the build. Rebuild the protocol and generated client modules
  together.
- Do not combine this protocol-backed feature with `--emit-component-assets`.

#### Lazy boundaries (Do's and Don'ts)

- **Do** place **one** `<if lazy>` around a coarse-grained secondary section,
  dialog host, drawer, or popover (consolidating sibling notice bars or modal
  hosts under one wrapper with non-lazy inner `<if>` branches). **Don't**
  micro-split tiny fragments (`< 1-2 KiB` gzipped), `<svg>` icons, short error
  `<p>` tags, empty states, loading skeletons, or individual sibling notice
  bars.
- **Don't** nest `<if lazy>` when the inner branch activates on the **same
  render or click** as the outer branch (creating a 2-3x serial round-trip
  waterfall for a single user action) or for tiny sub-UI (`< 1-2 KiB` gzipped,
  errors, spinners, small tabs) inside an already-lazy component. **Do** allow
  nested `<if lazy>` when a **distinct secondary user interaction** inside an
  already-lazy surface opens a genuinely heavy sub-surface (such as a code
  editor/workspace or rich picker inside a lazy drawer or modal), paired with
  hover/focus prefetching (`$prefetch(path)`).
- **Do** render SSR-initially-`true` regions, default-open tabs, sign-in/landing
  views, SSR-rendered notices, loading skeletons, and error/empty fallbacks
  inline. **Don't** mark them `lazy`.
- **Do** keep post-hydration boot in `hydratedCallback()` /
  `connectedCallback()` in a tiny, isolated module with zero dialog, menu, or
  picker imports; dynamically `import()` dialogs, menus, pickers, and rich-card
  renderers only on user intent or when matching data renders. **Don't**
  unconditionally `import()` a barrel module on mount.
- **Do** let WebUI's generated lazy loaders (wired through `aot/entry.client.mjs`)
  load `<if lazy>`-only component definitions on demand, and pair intent triggers
  with `@pointerenter` / `@focus` `$prefetch(path)` - removing stale prefetch
  calls whenever `lazy` is removed from a branch. **Don't** statically import
  `<if lazy>`-only components from eager modules or pre-register them in eager
  route preload lists.
- **Do** keep consolidated `<if condition="a || b || c" lazy>` wrappers within
  the 5-logical-operator limit (and never mix `&&` and `||`), or expose a
  single derived boolean when combining more than 6 branches.

Before adding lazy UI, follow the [lazy UI guide](/learn/lazy) for build/runtime
setup, module mapping, prefetch behavior, and error handling.

### Loops

```html
<for each="item in items">
  <div>{{item.name}} - {{item.price}}</div>
</for>

<for each="item in reorderableItems" key="{{item.id}}">
  <todo-row title="{{item.title}}"></todo-row>
</for>
```

- The collection must be a JSON array.
- Nested loops are supported; outer loop variables remain accessible.
- Recursive trees use a file-local `id` on a defining loop and self-closing
  references with the same item variable. Write `each="item in items"` without
  binding braces:

  ```html
  <for id="tree-item" each="item in items">
    <div>{{item.name}}</div>
    <for id="tree-item" each="item in item.children" />
  </for>
  ```

  Define each ID once per file. The definition renders normally, references
  can precede it, and other files may reuse the ID independently. Missing or
  empty child arrays end the recursion; pass finite trees, not cyclic data.
  The recursive `item in item.children` resolves the parent's children first,
  then shadows `item` for the shared body and restores it on return. A second
  body for the same ID is a `duplicate-for-id` build error.
  Use `id`, not `template`; the removed `template` attribute is a build error.
  Native WebUI supports recursive client updates; FAST components reject named
  references with an actionable build error.
  [Recursive loops](/learn/directives/for#recursive-loops) covers
  validation and keys.
- Repeats reconcile by array position by default; item attributes never act as
  keys, and `data-key` is an ordinary application attribute.
- Add compiler-only `key="{{item.id}}"` directly on `<for>` (recommended,
  especially for multi-element bodies and `<if>` branches) or on the first
  concrete child element to preserve identity across reorder. Leading `<if>`
  wrappers are transparent; putting `key` on `<if>`, `<outlet>`, a self-closing
  `<for id="..." />` reference, or both `<for>` and a child element fails with
  `invalid-for-key`.
- **Immutable row updates (default `Object.is` skipping):** `<for>` skips
  reconciling reused rows whose item reference satisfies
  `Object.is(prevItem, nextItem)` (for primitives and objects alike, including
  nested paths, `:prop` bindings, and nested `<for>` loops; rows binding native
  live form-control properties like `:value` or `:checked` to the item always
  reconcile). Always replace the changed item object when updating a row
  (`this.items = this.items.map(i => i.id === id ? { ...i, done: true } : i)`)
  and keep unchanged item references intact when appending or editing so
  untouched rows skip binding updates and key re-reads in O(1). Never mutate an
  item (or its `key` property) in place and shallow-copy the array
  (`item.done = true; this.items = [...this.items]`) — unchanged references
  will be skipped.
- `key="{{item}}"` supports arrays of unique string or finite-number primitives.
  Key paths must be rooted at the loop variable or the build fails with
  `invalid-for-key`. Duplicate or invalid runtime keys warn once and fall back
  to positions.
- **Components inside loops do NOT inherit loop variables.** Pass data via
  attributes:

  ```html
  <for each="contact in contacts">
    <contact-card name="{{contact.name}}" email="{{contact.email}}"></contact-card>
  </for>
  ```

### Virtualized lists and grids

Virtualization is **strictly opt-in** on `<for>`. Use it for large lists,
heavy component rows, live chat/log timelines, or dense 2D grids; for small or
medium static lists, prefer plain `<for>` (with CSS `content-visibility: auto`
when needed).

```html
<div class="inbox-viewport" role="listbox">
  <for each="msg in messages" virtual-row-size="52">
    <mail-row key="{{msg.id}}" role="option" subject="{{msg.subject}}"></mail-row>
  </for>
</div>
```

- Import `@microsoft/webui-framework/virtual.js` once before `startRuntime()`
  to enable fixed 1D lists, measured variable-height 1D lists, uniform 2D grids,
  and extreme scroll-rail extents.
- Always provide one sizing attribute (`virtual-row-size` for fixed heights or
  `virtual-estimate-size` for variable heights; accepts bare `px` numbers or
  CSS length units like `rem`, `em`, `lh`, `vh`) and a compiler-only
  `key="{{item.id}}"` on the row element.
- Omit `virtual-scroll-root` when the immediate parent of `<for>` scrolls; set
  `virtual-scroll-root="#ancestor-id"` for outer scroll containers (such as
  wrapping `<table><tbody>`) or `virtual-scroll-root="window"` for full-page
  scroll.
- Use `virtual-anchor="end"` for chat transcripts and live logs; use
  `virtual-ssr-count="<n>"` (`0..=1000`, server-only) to cap initial SSR rows
  and fold remaining rows into spacer height; use
  `virtual-count` + `virtual-start` + `@virtual-range` for application-owned
  sparse windowing; use `virtual-column-size` + `virtual-columns` for uniform
  2D grids; use `virtual-sticky` for sticky section headings; use
  `$scrollToKey()` / `$scrollToIndex()` for programmatic jumps and
  source-backed Find.
- See [Virtualized lists and grids](/learn/directives/virtual) for all
  attributes, scenarios, and accessibility fallback requirements.

### Attributes

```html
<!-- Dynamic attribute -->
<a href="{{url}}">{{linkText}}</a>

<!-- Boolean attribute (rendered when truthy, omitted when falsy) -->
<button ?disabled="{{isLoading}}">Submit</button>
<input type="checkbox" ?checked="{{isSelected}}" />

<!-- Boolean attributes accept the same expressions as <if condition="...">.
     Compare against existing state instead of creating mirror observables. -->
<button ?disabled="{{currentIndex == 0}}">Prev</button>
<button ?disabled="{{currentIndex == lastIndex}}">Next</button>
<option ?selected="{{item.id == selectedId}}">{{item.name}}</option>

<!-- Mixed static + dynamic -->
<img src="/img/{{user.avatar}}" alt="{{user.name}}" />

<!-- Complex/property binding -->
<my-widget :config="{{settings}}"></my-widget>
```

`?attr` is also the styling hook. Bind a `data-*` attribute and select on it in
CSS rather than touching `classList` from JavaScript.

Native form attributes update HTML defaults. The browser owns live
selection, edits, and form reset. Use `value="{{...}}"`, `?checked`,
`?selected`, and `<textarea>{{note}}</textarea>` for HTML defaults, or explicit
`:prop` bindings on supported native form controls (`:value` on `<input>` with
an omitted, non-file, or dynamic `type` and `<textarea>`, `:checked` on `<input>`,
`:indeterminate` on `<input>`, `:selected` on `<option>`, `:disabled`,
`:readOnly`, and `:multiple`) to assign live DOM properties directly. Boolean
native property bindings accept condition expressions such as
`:checked="{{selectedGroup == g}}"` and
`:selected="{{item.id == selectedId}}"`. SSR emits matching HTML defaults
(including escaped content inside an empty `<textarea :value="{{note}}"></textarea>`),
while client-only `:indeterminate` primes on hydration and requires a scripted
enclosing component (including when expanded from `<template w-inline>` /
`<template w-inline="host">`). For `<select>` selection, bind `:selected` on each
`<option>`.

Builds emit a non-fatal `native-control-attribute` warning when a native form
control binds an attribute that silently stops updating dirty live controls or
is invalid HTML: `<input value="{{...}}">` with `@input`/`@change` on editable
types (use `:value="{{...}}"` or keep an uncontrolled input with `FormData` +
`form.reset()`), `<input type="checkbox|radio" ?checked="{{...}}">` with
`@change`/`@input` (use `:checked="{{...}}"`), `<option ?selected="{{...}}">`
inside an interactive `<select>` (use `:selected="{{...}}"`),
`<textarea value="{{...}}">` (use `<textarea :value="{{...}}"></textarea>` or
`<textarea>{{...}}</textarea>`), and `<select value="{{...}}">` (bind
`:selected` on each `<option>`). Uncontrolled defaults without
`@input`/`@change`, constant `value` attributes on radio/checkbox/option,
`type="hidden"` / `file` / `button` / `submit` / `reset` / `image`, mixed
attributes, dynamic `type="{{...}}"`, and custom elements stay warning-free.

Unkeyed `<for>` loops keep edits at their DOM positions, so removing or
reordering items can leave an unsaved edit on another item. Use
[explicit keys](/learn/directives/for#explicit-keys) to keep edits with their
item.

Property bindings use `:` to write directly to DOM properties on custom
elements or supported native form controls. For client-created trees, initial
property bindings are applied before a child's `connectedCallback` runs, so
children can read parent-provided values during setup and still receive later
updates through the live binding.

### Events

```html
<button @click="{handleClick()}">Click me</button>
<input @keydown="{onKeydown(e)}" />
<button @click="{selectItem(item.id, 'details', $event)}">Select</button>
<div @focus.capture="{onFocusCapture(e)}" @wheel.passive="{onWheel()}">Track</div>
<div @focusin="{onFocusIn(e)}" @focusout="{onFocusOut(e)}">Bubbling focus</div>

<!-- Global window/document listeners (root <template> or conditional <if>) -->
<template @window:resize.passive="{onResize(e)}" @document:visibilitychange="{onVis()}">
  <if condition="menuOpen" @document:keydown.capture="{onEscape(e)}" @document:click="{onOutsideClick(e)}">
    <div class="menu">...</div>
  </if>
</template>
```

Handler arguments can be `e` (or `$event`), dotted component or repeat-scope
paths, or string/number/boolean/null literals. Nested JavaScript expressions
are not parsed in templates. An `@event` requires a `.ts` file on that
component.

Event names accept optional `.capture` and `.passive` listener modifiers (which
can be combined as `@scroll.capture.passive="{onScroll(e)}"`; unknown or
duplicate modifiers fail the build with `invalid-event-modifier`). Because `.`
is reserved for modifiers, name custom events with hyphens (`cart-updated`) or
colons (`cart:updated`) rather than dots. Only the exact `window:` and
`document:` prefixes target global objects (`host.ownerDocument.defaultView`
and `host.ownerDocument`), so custom colon-namespaced events like
`@cart:updated` remain ordinary local events.

Global `@window:<event>` and `@document:<event>` listeners work on root
`<template>` wrappers, `<if>` blocks (starting when the condition opens and
stopping when it closes), and elements inside scripted components. They stop
immediately when the component disconnects, re-attach without duplicates on
reconnect, migrate across `<iframe>` / `adoptNode()` document moves, and skip
window attachment safely when `ownerDocument.defaultView` is `null`.
Empty global event names (`@window:`, `@document:`), `<for @window:*>`,
entry-page `<if @window:*>`, and `@window:*` / `@document:*` inside or passed
to `<template w-inline>` fail the build with `invalid-global-event`. Note that
components deferred behind `w-hydrate="interaction"` or
`installIslandDelegation()` do not attach `@window:*` / `@document:*` listeners
until the island activates; use eager hydration,
`wakeInteractionHydration(root?)` (from
`@microsoft/webui-framework/interaction-hydration.js`), or `handle.wake(tag)`
(on the handle returned by `installIslandDelegation()`) when a component must
respond to global window or document events prior to local interaction. Prefer
`@focusin` / `@focusout` when bubbling focus events suffice, or
`@focus.capture` / `@blur.capture` when capturing non-bubbling events on an
ancestor or host.

Each `@event` attaches directly to the element it is written on rather than
delegating to a global or per-block root listener. Listeners use a shared
`EventListenerObject` dispatch function (no per-binding closure allocations),
exact-capacity per-block tracking arrays, and deterministic
`removeEventListener` cleanup (with matching capture flag) on block removal and
component disconnect. Direct dispatch invokes only the bound element's listener
with native `event.currentTarget`, preserves `stopPropagation()`, and supports
non-bubbling events (`@focus`, `@blur`, `@mouseenter`, `@load`, `@error`,
`@toggle`). For very long lists, use root host events on either a Light DOM
`<template @click="{...}">` or `<template shadowrootmode="open" @click="{...}">`
to trade per-row listeners for one handler on the host element, or defer
listener attachment until activation with `w-hydrate="lazy"`,
`w-render="lazy"`, or `w-hydrate="interaction"`.

### DOM references

```html
<input w-ref="{searchInput}" type="text" />
```

The braces are **required**. A non-braced `w-ref="searchInput"` fails the build
with `invalid-w-ref`. Declare the property in the class:
`searchInput!: HTMLInputElement;`

Read that property, not a `[w-ref]` DOM attribute. The authoring directive is
removed from delivered HTML.

Use `w-ref` only for imperative browser APIs - `focus()`, `scrollIntoView()`,
`showModal()`, `showPopover()`, measurement. Never use it to read or write
state that a template binding could express.

Refs inside conditional or repeated content are cleared to `undefined` when
their owning view is removed. Declare those refs as optional properties.

`w-ref` is scalar. Reusing one ref name inside `<for>` overwrites the same
property, so the last wired occurrence wins; repeat `key` and position do not
create an indexed ref collection. For item lookup, use a stable authored `id`
with `Document.getElementById()` / `ShadowRoot.getElementById()`, or put the ref
inside an item component.

### The `<template>` tag

Unwrapped components default to Shadow. In a `--dom light` build they use
authored/global Light DOM:

A sole bare top-level `<template>` is also an explicit Light wrapper and is
unwrapped, even when the build fallback is Shadow. A sole top-level `<template>`
carrying only root directives (`@event*`, `w-render`, `w-hydrate`,
`w-reserve-block-size`) unwraps cleanly in Light DOM and registers its `@event`
bindings as host-root listeners. Mixing root directives with arbitrary HTML
attributes on the root `<template>` fails the build with
`invalid-root-template-attribute`. Nested HTML `<template>` elements require a
paired `</template>` closing tag (`<template />` fails with `unclosed-html-tag`,
while foreign `<svg><template />` / `<math><template />` honors self-closing)
and remain inert static content (`HTMLTemplateElement.content`): bindings,
`w-ref`, and `@event` on the `<template>` element itself are live, while dynamic
bindings, directives (`<if>`, `<for>`), `w-ref`, or `@event` inside an inert
`<template>` fail the build with `inert-template-binding`.

```html
<!-- my-card.html -->
<h2>{{title}}</h2>
<p>{{description}}</p>
```

**Compile-time Light DOM fragments and static `<slot>` (`<template w-inline>`):**
Wrap a scriptless Light DOM primitive in `<template w-inline>` to expand it
directly into its caller at build time with zero custom-element wrapper tags,
zero `customElements.define` registrations, and zero client template bytes
(preserving native `<button>`/`<dialog>` form association, ARIA, and CSS `>`
child combinators), or use `<template w-inline="host">` to keep the outer host
tag while still projecting static `<slot>` / `<slot name="...">` content at
compile time:

```html
<!-- ui-button.html (no .ts file) -->
<template w-inline>
  <button type="button" class="ui-btn ui-btn--{{variant}}">
    <span class="ui-btn__icon"><slot name="icon"></slot></span>
    <span class="ui-btn__label"><slot>Submit</slot></span>
  </button>
</template>
```

- Caller slotted children evaluate in the **caller's** scope; `<slot>` fallback
  markup evaluates in the **fragment's** prop scope. Omitted fragment props
  never inherit same-named caller fields.
- Unmatched caller attributes (`class` and `style` merged, other attributes
  overriding defaults, plus `@event` and `w-ref`) pass through onto the sole
  root element, or onto the element marked `w-attrs` in a multi-root fragment.
- Paired `.css` stays in the owning CSS tree's cascade order.

In a Light build, use a sole top-level
`<template shadowrootmode="open">` when the component must remain Shadow for
runtime `<slot>` projection, native isolation, or CSS-heavy frequent restyling.
Use a top-level `<template @click="{...}">` in Light DOM (or
`<template shadowrootmode="open" @click="{...}">` in Shadow DOM) for root host
events:

```html
<!-- row-list.html (Light DOM host-root delegation) -->
<template @click="{onRowClick(e)}" @focus.capture="{onRowFocus(e)}">
  <for each="item in items">
    <li data-id="{{item.id}}">{{item.title}}</li>
  </for>
</template>
```

The Shadow wrapper must contain the complete component. `closed`, a dynamic or
invalid value, placement on another element, multiple declarations, or extra
top-level content fails the build. `<slot>` is a build error on standalone
Light DOM components that are neither Shadow nor `<template w-inline>`.

Root host events attach directly to the host element. In Shadow DOM, events
from inside the shadow tree must bubble and be `composed` (`this.$emit()` sets
both) and `e.target` is retargeted to the host, so inspect `e.composedPath()[0]`.
In Light DOM, there is no shadow boundary: bubbling events and `.capture`
listeners on `<template>` see real inner `e.target` elements directly. One root
listener serves an arbitrarily large `<for>` list instead of attaching one
listener per row.

### Outlet

```html
<!-- Parent component template -->
<nav>...</nav>
<main><outlet /></main>
```

`<outlet></outlet>` is also valid, but outlets are empty directives and the
self-closing form is preferred. Use one outlet at each route level, including
outlets inside nested layout components and directives; extra outlets produce a
`multiple-outlets` build warning. Child routes have their own outlet level.

### Entry template

```html
<!DOCTYPE html>
<html lang="en" dir="{{textdirection}}">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>{{title}}</title>
</head>
<body>
  <app-shell></app-shell>
  <script type="module" src="/index.js"></script>
</body>
</html>
```

## Styling

Keep ordinary paired component CSS. Light CSS is authored/global in its owning
Document or ShadowRoot; selectors, keyframes, and cascade layers are not
rewritten. Shadow components retain native Shadow CSS scoping. No CSS-in-JS or
styles written from script.

```css
/* my-component.css */
my-component {
  display: block;
  padding: 1rem;
}

my-component[disabled] {
  opacity: 0.5;
  pointer-events: none;
}

my-component[variant="primary"] {
  background: var(--colorBrandBackground);
}

.header { font-weight: bold; }
```

- `:host` styles the component root only in Shadow DOM. In Light DOM, target
  the component tag directly, for example `my-card` or `my-card[disabled]`.
- Light DOM preserves normal inheritance and global cascade. Parent rules can
  reach Light descendants and matching selectors can affect other Light
  components in the same CSS tree.
- **Recommended for Light DOM scoping: author native CSS `@scope` directly in
  your component `.css`.** `@scope` is a standard web platform feature — WebUI
  does not rewrite or generate scoping wrappers, and preserves `@scope` cleanly
  through `--minify` and `--css-bundle` with zero runtime JS or synthetic HTML
  attributes. Use `@scope (my-card) { ... }` to confine rules to a component, or
  add a lower boundary such as `@scope (my-card) to (my-child) { ... }` (donut
  scoping) when you want parent rules to stop before nested components.
  Keep `@keyframes`, `@property`, `@font-face`, and `@import` outside `@scope`.

  ```css
  /* my-card.css (Light DOM with native @scope) */
  @scope (my-card) to (my-badge) {
    :scope { display: block; padding: 1rem; }
    .title { font-weight: 600; }
  }
  ```
- Paired CSS exclusive to an inactive `<if lazy>` body stays deferred, even
  with CSS bundling. Active SSR bodies are styled without JavaScript; browser
  activation installs styles before showing the body. Shared eager styles stay
  eager. Light CSS remains global after the body closes. See [Lazy UI](/learn/lazy).
- **Per-component CSS delivery override:** `<component-name>.css` inherits the
  build-wide `--css` strategy. To override delivery for one component (local or
  packaged), name its stylesheet `<component-name>.link.css`,
  `<component-name>.style.css`, or `<component-name>.module.css` (at most one
  stylesheet per component). With `--css-bundle`, chunks only merge components
  that share the same effective strategy.
- `:host`, `:host-context`, and `::slotted` fail with
  `unsupported-light-css` in effective Light components; use ordinary
  selectors or author an open Shadow root.
- `data-wl` and `data-wl-*` are ordinary author attributes; WebUI no longer
  generates or reserves them for Light CSS.
- Use CSS custom properties for theming. Nested fallbacks like
  `var(--primary, var(--fallback))` are also discovered as tokens.
- Scoped token overrides do not replace theme defaults for other elements.
  An unconditional `my-card { --local: ... }` default covers a
  `my-card span { color: var(--local) }` rule in the same stylesheet, not an
  unrelated `span` or sibling rule.
  This proof covers simple tag/class/ID usage selectors and their compounds
  and combinators, not pseudos, attributes, universal selectors, or implicit
  nesting. CSS-wide values such as `inherit` do not supply these defaults.
  Use bare `:host` rules for shared Shadow component defaults or `:root` for
  document defaults. See [design tokens](/learn/css-tokens).
- Malformed CSS fails the build, including unterminated `var()` calls,
  comments, strings, and unmatched delimiters.

### Reactive styling

State drives styling through bound attributes, never through script.

```html
<button ?data-active="{{isActive}}" @click="{toggle()}">{{label}}</button>
<article ?data-compact="{{density == 'compact'}}">...</article>
```

```css
button[data-active] { background: var(--accent); color: white; }
button:not([data-active]) { background: transparent; }
article[data-compact] { --row-height: 1.5rem; }
```

This works during SSR, needs no synchronization code, and stays correct when the
server re-renders.

### Modern CSS to prefer

| Feature | Use for |
|---|---|
| `:has()` | Parent/sibling state without a JS class |
| `@container` / `cqi` units | Component-level responsiveness |
| `@starting-style` + `transition-behavior: allow-discrete` | Animating in/out of `display: none`, `popover`, `<dialog>` |
| `color-mix()` / `light-dark()` / `oklch()` | Derived colors, dual themes without JS |
| `@layer` | Predictable cascade ordering |
| `content-visibility: auto` | Long lists without virtualization code |
| `text-wrap: balance` | Headline typography |
| `:user-valid` / `:user-invalid` | Form feedback without validation JS |

### Modern HTML to prefer

| Element / attribute | Replaces |
|---|---|
| `<dialog>` + `showModal()` | Custom modal with overlay and focus trap |
| `popover` / `popovertarget` | JS dropdown, menu, tooltip, toast |
| `<details><summary>` | JS accordion or disclosure |
| `<datalist>` | JS autocomplete |
| `inert` | Manual `tabindex` juggling |
| `loading="lazy"` / `decoding="async"` | IntersectionObserver image loaders |
| `<progress>` / `<meter>` | Div-based bars |
| Native constraint validation | Hand-rolled validators |

### Progressive enhancement only

These are not Baseline across all engines. Use them as an enhancement layer that
degrades cleanly, never as load-bearing layout or behavior.

| Feature | Guard with |
|---|---|
| `anchor-name` / `position-area` | `@supports (anchor-name: --x)`, fall back to static placement |
| Scroll-driven animations | `@supports (animation-timeline: view())` |
| `field-sizing: content` | A sensible fixed `width` / `rows` default |
| `text-wrap: pretty` | Harmless when ignored |
| Customizable `<select>` / `<selectedcontent>` | The native `<select>` rendering |

Never polyfill these in JavaScript. If the fallback is unacceptable, use a
Baseline approach instead.

### Animation

Animation is CSS. There is no supported JavaScript animation path.

```css
/* Enter and exit for a popover or dialog */
.menu-panel {
  transition: transform 200ms ease, overlay 200ms allow-discrete,
              display 200ms allow-discrete;
  transform: translateX(-100%);
}

.menu-panel:popover-open {
  transform: translateX(0);
}

@starting-style {
  .menu-panel:popover-open {
    transform: translateX(-100%);
  }
}

@media (prefers-reduced-motion: reduce) {
  .menu-panel { transition: none; }
}
```

Always honor `prefers-reduced-motion`.

### View transitions

Select `transitions: viewTransitions` from the delivery `router.js` entry to wrap
route commits in `document.startViewTransition()`. **Do not** wrap `router.navigate()` in your own
`startViewTransition()` - that would double-transition.

Name the transitioning element in **component CSS**:

```css
/* mp-app.css */
.route-surface {
  view-transition-name: page-content;
}
```

Declare the animations in the **entry template's document-level `<style>`**.
`::view-transition-*` pseudo-elements live on the document root and cannot be
reached from inside a shadow root:

```html
<!-- index.html -->
<style>
  ::view-transition-old(page-content) {
    animation: 200ms ease-out both fade-out;
  }
  ::view-transition-new(page-content) {
    animation: 300ms ease-in both fade-in;
  }
  @keyframes fade-in  { from { opacity: 0; } }
  @keyframes fade-out { to   { opacity: 0; } }
</style>
```

While the router is active it installs a nonce-bearing
`@view-transition { navigation: none; }` override, because automatic
cross-document transitions conflict with intercepted routes that fall back to
SSR document requests. `router.destroy()` removes the override. The router
awaits `updateCallbackDone` (not `.finished`) so rapid navigations supersede
each other without queuing. Resizing or superseding the animation does not fail
a committed route; route commit errors still follow normal navigation error handling
without duplicate unhandled transition rejections.

## Interactivity

### Start scriptless

Most components should have only `.html` and `.css`. A scriptless component
renders bindings, `<if>`, and `<for>` on the server and contributes no bootstrap
state to the client.

```html
<!-- user-card.html - no .ts file, nothing to add -->
<h2>{{user.name}}</h2>
<p>{{user.title}}</p>
<if condition="user.isAdmin">
  <span class="badge">Admin</span>
</if>
```

### When to add a `.ts` file

Add one only when at least one of these is true:

1. The template has an `@event` handler.
2. The template has a `w-ref` you need for an imperative browser API.
3. You need `connectedCallback` / `disconnectedCallback` lifecycle work.
4. You need to fetch data or call a browser API.
5. The component exposes imperative methods or a public property API.

If none apply, do not create the file.

### When to add `@observable` or `@attr`

Same test, one level down. These decorators exist to connect a value to
JavaScript - not to make it render.

- **`@observable`** - only when TypeScript in this component reads or writes the
  value after hydration. A value that is rendered once and never changed on the
  client belongs in the server state JSON.
- **`@attr`** - only when the value is part of the component's public API:
  another component, a parent template, or the router sets it as an HTML
  attribute.

```typescript
// Justified: the click handler mutates it, the template renders it.
@observable count = 0;
increment(): void { this.count += 1; }

// Justified: a parent template sets label="..." on this element.
@attr label = '';

// NOT justified: nothing in TypeScript touches it - put it in state JSON.
@observable heading = 'Welcome';

// NOT justified: mirrors an expression the template can evaluate.
@observable hasItems = false;   // use <if condition="items.length">
@observable prevDisabled = true; // use ?disabled="{{currentIndex == 0}}"
```

### The component class

```typescript
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

export class MyComponent extends WebUIElement {
  @attr label = 'Default';
  @attr({ mode: 'boolean' }) disabled = false;

  @observable count = 0;
  @observable items: Item[] = [];

  // Populated by w-ref="{inputEl}" in the template
  inputEl!: HTMLInputElement;

  onSubmit(): void {
    const text = this.inputEl.value.trim();
    if (!text) return;
    this.items = [...this.items, { text, price: 0 }];
    this.inputEl.value = '';
  }

  onKeydown(e: KeyboardEvent): void {
    if (e.key === 'Enter') this.onSubmit();
  }

  onItemDelete(e: CustomEvent<{ id: string }>): void {
    this.items = this.items.filter(i => i.id !== e.detail.id);
  }
}

MyComponent.define('my-component');
```

### Choose the render and hydration policy

Rendering and hydration are separate decisions:

- **Rendering** is browser layout/paint work for the server-rendered DOM.
- **Hydration** is loading JavaScript and attaching bindings/listeners.

Agents must use this table instead of treating every form of "lazy" as the same
behavior:

| Root template policy | Rendering before activation | Hydration trigger | Use for |
|---|---|---|---|
| No directive | Normal | Eager, when the definition loads | Visible interactive roots and first-use-critical UI |
| `w-hydrate="lazy"` | Normal | Viewport relevance | Offscreen UI where `content-visibility` containment is unsafe |
| `w-render="lazy"` + required `w-reserve-block-size` | `content-visibility: auto` skips offscreen layout/paint | Viewport relevance | Repeated or numerous offscreen components; preferred lazy-row policy |
| `w-hydrate="interaction"` | Normal | Pointer, focus, keyboard, or click intent | One visible app shell/island when startup JS/heap matters more than first-use latency |
| `w-render="lazy"` + reservation + `w-hydrate="interaction"` | `content-visibility: auto` skips offscreen layout/paint | Interaction intent | One offscreen singleton that should defer both rendering work and JavaScript |

Default to eager hydration for visible interactive roots. Use interaction
hydration only for a singleton shell/island, never repeated items; it trades
first-use latency for lower startup JavaScript and heap. Never combine
`w-render="lazy"` with `w-hydrate="lazy"`, and always give `w-render="lazy"` a
realistic `w-reserve-block-size`.

These policies require optional coordinators; attributes alone do not install
them. Before using them, follow the [policy guide](/learn/directives/lazy) and
[hydration setup](/build/hydration), including interaction-loading limitations.
Deferred hydration does not defer image fetching; use native `loading="lazy"`.

### Component API quick reference

| Decorator | Purpose | SSR? | Triggers DOM update? |
|---|---|---|---|
| `@attr` | HTML attribute reflection | Yes; an existing SSR host attribute wins | Yes |
| `@attr({ mode: 'boolean' })` | Boolean attribute (present/absent) | Yes; host presence wins | Yes |
| `@observable` | Reactive state used by TypeScript | Yes (from JSON state) | Yes |

| Method / property | Description |
|---|---|
| `this.$emit(name, detail?)` | Dispatch a bubbling CustomEvent |
| `this.$flush()` / `flush()` | Synchronously commit pending batched template updates in enqueue order, including cascading updates to affected WebUI descendants; use when immediate post-update DOM measurement or imperative APIs cannot await a microtask (no `renderCompletion` required; does not wait for `<if lazy>`, stylesheets, or deferred hydration) |
| `await this.$whenRendered(callback?)` | Wait for pending rendering, activated lazy regions, and affected WebUI descendants before using the updated DOM (survives synchronous connected DOM moves); pass a callback to run DOM work only while the same connection stays active and settle `undefined` on teardown |
| `await this.$whenHydrated(callback?)` | Opt-in (`@microsoft/webui-framework/hydration.js`): passively await custom-element upgrade and initial hydration or mount without forcing deferred hydration (also exported as standalone `whenHydrated(element, callback?)`) |
| `<property>Changed(oldValue, newValue)` | For `@attr` and `@observable`, run once after the component mounts with `oldValue` undefined, then synchronously on each live assignment |
| `protected mountedCallback(): void \| (() => void)` | Post-hydration symmetric connect hook: runs once hydrated on initial mount/hydration and every reconnect; may return a per-connection `() => void` cleanup function |
| `protected unmountedCallback()` | Paired per-connection teardown hook (runs on disconnect or `$destroy()` only when `mountedCallback()` ran; never unpaired on pre-hydration detach) |
| `this.$signal` | Connection-scoped `AbortSignal` allocated lazily on first connected read, aborted on disconnect/`$destroy()` before returned cleanup and `unmountedCallback()`, and pre-aborted while detached |
| `protected hydratedCallback()` | Once-ever hook invoked synchronously once after the first successful hydration or client mount (before the first `mountedCallback()`) |
| `this.$hydratedFromSSR` | Read-only boolean: `true` if the instance's initial mount hydrated existing SSR DOM (eager, deferred, or streamed), `false` for client-created mounts; sticky across reconnect |
| `getSSRState(key?)` | Read initial server-projected state while the startup bootstrap window is open (`undefined` once released) |
| `retainSSRState(promise?, timeoutMs?)` | Hold initial SSR bootstrap state across an async component-module import; auto-releases on settlement, timeout, or route change |
| `static define(tagName)` | Register as a custom element |
| Generated component asset root | Dynamically `import()` the generated `aot/components/<tag>.client.mjs` module, call `register()`, and create `<tag>` |

**Change state, await rendering, then use the DOM.** Reactive assignments
request updates automatically:

```typescript
this.showAction = true;
await this.$whenRendered();
this.actionButton.focus(); // w-ref="{actionButton}" on the conditional button
```

Call it after mounting. It includes affected WebUI descendants, not unrelated
future work or paint. By default, genuine disconnect or destruction abandons
pending waits without rejection or post-await effects; reconnect after removal
does not revive them, and calls while disconnected are also abandoned.
Synchronous connected DOM moves (such as `<for>` reorders via `moveBefore()` or
fallback `insertBefore()`, or reparenting a connected element) keep the moved
element's own waits alive and prune only ancestor waits whose scope it left. No
caller-side teardown checks, revision counters, or scheduling workarounds are
needed. Cancelled captured descendant work or descendant moves outside the
waited ancestor's scope still abandon that ancestor wait.
When an async method must run cleanup or return a result to its caller on
teardown (for example `await dialog.openFor(anchor)`), pass a callback to
`this.$whenRendered(() => { ... })`: WebUI invokes it only while the same
connection remains active and otherwise skips it and resolves `undefined`,
avoiding manual `isConnected` checks. Genuine failures still reject at your
application's error boundary. A settled plain promise cannot be cancelled
retroactively, and focus intent remains application policy. See
[affected rendering](/learn/interactivity#wait-for-affected-rendering)
for the complete contract. Do not count microtasks or use timers to guess when
rendering has finished.

**Synchronous commit (`this.$flush()` / `flush()`):** Prefer default microtask
batching plus `await this.$whenRendered()` for general UI flows, especially
when `<if lazy>` bodies, stylesheet-gated mounts, or asynchronous descendants
are involved. When a caller needs immediate post-update DOM measurement,
focus, or imperative browser APIs in the same turn without awaiting a
microtask (for example inside a synchronous handler, `<property>Changed`
callback, or external store driver), call `this.$flush()` or the top-level
`flush()` export from `@microsoft/webui-framework`:

```typescript
this.showAction = true;
this.$flush();
this.actionButton.focus(); // committed synchronously; no renderCompletion needed
```

`$flush()` and `flush()` drain all pending synchronous template updates in
FIFO enqueue order, including cascading updates to affected WebUI descendants,
are safe to call re-entrantly, and propagate any target's render error while
keeping remaining queued components scheduled. They do not force deferred
hydration or wait for asynchronous `<if lazy>` packs or stylesheets - use
`await this.$whenRendered()` whenever asynchronous completion is required.

**Render API migration:** `$update(path?)`, `$flushUpdates()`, and lazy
`$rendered()` were intentionally removed. Use reactive assignments to request
rendering; replace observable objects or arrays instead of mutating them in
place. Use `await this.$whenRendered()` for asynchronous completion (including
lazy regions and stylesheets), or `this.$flush()` / `flush()` when you need an
immediate synchronous DOM commit of pending batched updates.
See [migration guidance](/learn/interactivity#migrating-render-calls).

### Custom events

```typescript
// Child
this.$emit('item-selected', { id: this.id, name: this.name });
```

```html
<!-- Parent template -->
<child-component @item-selected="{onItemSelected(e)}"></child-component>
```

```typescript
// Parent
onItemSelected(e: CustomEvent): void {
  this.selectedId = e.detail.id;
}
```

### Composing UI: ownership and boundaries

Compose UI as a tree of templates and components, not as JavaScript that
orchestrates DOM objects. State describes what should be present; templates
describe its structure; WebUI reconciles the DOM.

- **Give each piece of state one owner.** Keep state local when only one
  component needs it; lift shared state to the nearest common owning component.
  Do not keep competing parent and child copies of the same state or synchronize
  them through DOM reads.
- **Pass data down, emit intent up.** Parents supply child inputs through
  bindings. Children emit semantic events with `$emit()`; the owner handles
  application actions and updates its state. Do not mutate parent-owned inputs,
  reach into a parent's implementation, or query siblings to coordinate them.
- **Encapsulate presentation and local behavior.** A child owns its markup,
  CSS, and interactions internal to that responsibility. The owning
  page/controller coordinates application workflows. Choose component boundaries
  around cohesive responsibilities, not merely to move markup into more files;
  ordinary template fragments do not need their own component.
- **Let the template owner control presence.** Express conditional, repeated,
  and routed structure with `<if>`, `<for>`, and `<outlet>`. A child whose
  presence is parent-controlled requests dismissal through an event; it does not
  independently own that visibility or call `this.remove()`.
- **Keep UI instances within their owner's lifetime.** Do not use module-global
  DOM singletons or query, create, and append elements for ordinary UI.
  Use `w-ref` for imperative browser APIs, not to bypass bindings or component
  boundaries.

Loading and composition are separate decisions: an ordinary `<if>` does not
code-split JavaScript. For on-demand UI, load the required definition and assets
before updating visibility through the documented `router.ensureLoaded()` flow,
or use the [lazy conditional integration](#lazy-conditional-bodies), which loads
before rendering. Prefer template-driven mounting; the narrow
[component-asset mounting exception](#lazy-component-mounting) remains supported,
not a general alternative to declarative composition.

### Hydration entry point

Keep `<noscript>` bodies as ordinary no-JavaScript fallback HTML, without
client bindings or events. SSR preserves their markup for scripting-disabled
documents, while compiled client templates strip `<noscript>` bodies to empty
`<noscript></noscript>` placeholders (contributing zero fallback bytes,
elements, bindings, or event targets). See [Hydration](/build/hydration).

```typescript
// index.ts
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import './app-shell/app-shell.js';
import './user-card/user-card.js';

startRuntime({ styles: linkStyles });
```

Component modules declare classes with `.define()`. `startRuntime(options?)`
registers available declarations synchronously; missing metadata waits for
delivery. Later imports register immediately when their metadata is available.
Runtime setup belongs in the application entry, not in every component module.

With a nonce-based CSP, give authored module scripts and host-authored
module-preload links the same response nonce passed to the renderer.
See [CSP and delivery](/build/hydration#csp-and-delivery).

The package root and `runtime.js` are pure API entries with no CSS strategy,
static-host, or render-completion runtime overhead by default. Call
`startRuntime(options?)` after importing selected installers
and component modules, including in an interaction-loaded component-definitions
entry, opting into only the capabilities your app uses:

- **`styles`** - omit on styleless apps or Light DOM SSR-only Link/Style pages
  (where `<head>` already owns CSS), or pass the strategy matching your build:
  `linkStyles` (`@microsoft/webui-framework/styles/link.js` for Shadow + Light
  `--css link`), `lightLinkStyles`
  (`@microsoft/webui-framework/styles/light-link.js` for Light-only
  `--dom light --css link`), `inlineStyles`
  (`@microsoft/webui-framework/styles/style.js` for `--css style` or
  `.style.css` overrides), or `moduleStyles`
  (`@microsoft/webui-framework/styles/module.js` for `--css module` or
  `.module.css` overrides). Pass a single installer when all components share
  one strategy, or pass an array (for example `[linkStyles, inlineStyles]`) when
  per-component `.link.css` / `.style.css` / `.module.css` overrides mix
  strategies in the same build. Initial hydration, lazy region modules,
  component assets, and router responses all share the installed style engines
  and document-owned catalog.
- **`client`** (`registerAotClient` from generated `aot/entry.client.mjs`) -
  wires the compiled client templates, styles, and lazy region loaders before
  hydration begins.
- **`staticHosts`** (`@microsoft/webui-framework/static-hosts.js`) - opt in
  only when scriptless components mount dynamically in routes, `<if>`, or `<for>`
  (or imperatively on the client).
- **`renderCompletion`** (`@microsoft/webui-framework/render-completion.js`) -
  opt in only when app code calls `$whenRendered()` directly (auto-enabled by
  `@microsoft/webui-framework/virtual.js` or when the app registers `<if lazy>`
  regions). Pass `renderCompletion: hydrationCompletion`
  from `@microsoft/webui-framework/hydration.js` (or call standalone
  `whenHydrated(el)`) when code needs to passively await custom-element upgrade
  or deferred/pre-mount hydration via `$whenHydrated()` without forcing activation.

`startRuntime()` validates required runtime and style capabilities immediately
at startup and throws an actionable error naming the exact missing import if a
required style strategy is omitted.

Standard startup entry (pass `registerAotClient` from generated
`aot/entry.client.mjs`, pick only the CSS strategy matching your build's `--css`
flag or an array for mixed overrides, and drop `staticHosts` /
`renderCompletion` if unused):

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { registerAotClient } from './aot/entry.client.mjs';
// Pick the strategy matching your build's --css flag (or pass an array when
// mixing per-component .link.css / .style.css / .module.css overrides):
// linkStyles (styles/link.js), lightLinkStyles (styles/light-link.js),
// inlineStyles (styles/style.js), or moduleStyles (styles/module.js).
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

Streaming and visibility coordinators remain explicit opt-ins.

On top of pure-ESM capability selection, `webui app build` and `webui-press`
automatically inject build-derived bundler defines so unused runtime subsystems
(such as `<if>`, `<for>`, `<if lazy>`, forms, streaming, deferred hydration,
client mounting, or SSR hydration) are tree-shaken out with zero application
changes. Proven SSR-only components (never inside `<for>`, `<if>`, `<route>`,
lazy fragments, or `--emit-component-assets`, and owning no `<if>`/`<for>`
structural blocks) also omit client-creation markup from the compiled bundle
(opt out with `--keep-client-templates` on `webui build`/`webui serve`;
`webui app build` preserves them automatically when source calls
`createElement`).
WebUI builds (`webui build`, `webui serve`, `webui app build`, `webui::build()`,
and `prepare_build`/`prepareBuild` without `--keep-client-templates` or a
pending projection manifest barrier) also automatically inline eligible pure
Light-DOM scriptless leaf components into their enclosing templates with zero
configuration, keeping the outer `<leaf-tag>`, parent bindings, and CSS cascade
intact without `customElements.define()` upgrades (split builds pre-scan local
registrations and dematerialize any tag claimed by a late projection manifest).
For O(interacted) startup on multi-island pages, `installIslandDelegation()`
from `@microsoft/webui-framework/island-delegation.js` defers loading and
hydrating each island until first interaction (with ancestor-first nested
hydration, click and coalesced `input`/`change` replay, and optional
`visible`/`idle` triggers). Custom Vite, Rollup, Rolldown, and esbuild builds
get the same automatic runtime pruning via `createRuntimeDefines(prepared)` - or
auto-wired bundler helpers `createViteConfig(prepared)`,
`createRolldownOptions(prepared)`, and `createEsbuildOptions(prepared)` - from
`@microsoft/webui/build.js` (or `@microsoft/webui/chunks.js`). Attempting to
hydrate SSR markup when hydration was disabled (`{ hydrate: false }`) fails
loudly at startup/mount and in `assertClientCapabilities()`.

See [runtime entrypoints](/learn/interactivity#runtime-entrypoints).

### The hydration boundary & symmetric lifecycle

Never write `@observable` values before hydration. During SSR hydration the
server-rendered DOM is trusted and not re-rendered, so a value set in a field
initializer, the constructor, or before `super.connectedCallback()` cannot
reach the DOM. The write is dropped and the runtime logs a `[WebUI] Hydration
mismatch` warning (development-only; stripped from production via
`__WEBUI_DEV__`).

If the value must appear in the first render, put it in the SSR state JSON.
Otherwise assign it in `mountedCallback()` (or `hydratedCallback()` for
one-time-only initialization):

- **`mountedCallback()` and `unmountedCallback()` are post-hydration and symmetric.**
  `mountedCallback()` runs only after DOM, refs, and SSR state are wired—synchronously
  on buffered SSR and client mounts, and upon activation on lazy, ancestor-barrier,
  streamed, or stylesheet-gated mounts—and re-runs on every subsequent reconnect
  (same-turn reattach, post-`$destroy()` remount, or `insertBefore()` reparenting).
  `unmountedCallback()` is strictly 1:1 paired with `mountedCallback()` and never
  fires unpaired if a deferred element detaches before hydrating. Both work identically
  with `Class.define('tag')` and native `customElements.define('tag', Class)`.
- **Zero-boilerplate teardown with `this.$signal` and cleanup return.** Pass
  `{ signal: this.$signal }` to `addEventListener` (lazily allocated only when
  read; 0 bytes when unused) or return a `() => void` cleanup function from
  `mountedCallback()`. On disconnect or `$destroy()`, teardown runs in deterministic
  order: `$signal` aborts → returned cleanup runs → `unmountedCallback()` runs.
  Atomic `moveBefore()` moves fire native `connectedMoveCallback()` while keeping
  `$signal` live and skipping unmount/mount churn.
- **Native `connectedCallback()` / `disconnectedCallback()` remain untouched.**
  Pre-`super.connectedCallback()` setup still runs before framework mount/hydration
  exactly per the Custom Elements standard.
- **`hydratedCallback()` remains once-ever.** It runs synchronously once per
  instance immediately before the first `mountedCallback()`, and reconnects or
  callback exceptions do not retry it. Prefer `mountedCallback()` for
  connection-scoped setup (listeners, observers, timers) and `hydratedCallback()`
  only for strictly once-per-instance work.
- **Pre-hydration FACE participation.** For deferred (`w-hydrate="lazy"`)
  `WebUIFormElement` controls that must register initial form value or validity
  before scrolling into view, use the native `formAssociatedCallback()` hook.

For route-level data, prefer `static loader()` with router `ssrFresh` (enabled
by default). Component-level islands that fetch their own data on mount can
check the read-only `this.$hydratedFromSSR` flag (in `mountedCallback()`,
`hydratedCallback()`, or after `super.connectedCallback()`) to skip redundant
initial fetches when the server already rendered the component (`true` across
eager, lazy-deferred, and streamed SSR hydration; `false` on client-created and
soft-nav mounts; sticky across disconnect and reconnect).

`@attr` reflects immediately once connected and hydrated.
`nameChanged(oldValue, newValue)` runs after this element's refs are wired:
once with `oldValue` undefined for initial state, then synchronously for each
live assignment. Template bindings remain batched in a microtask.
Disconnected changes reconcile on reconnect. A throwing callback is not retried;
reconnecting resumes other pending initial callbacks.

Load buffered definitions through a parser-inserted, non-async ES module script
or a classic `defer` script. Descendants must not structurally mutate a
containing WebUI component's SSR subtree before it hydrates - insertion,
removal, or reordering shifts compiled element indices.

### Form-associated components and `ElementInternals`

For custom controls that participate in native `<form>` submission, reset,
`<fieldset disabled>`, or constraint validation, import the opt-in
`WebUIFormElement` base class from `@microsoft/webui-framework/form.js` (omitted
from bundles that do not import it):

```typescript
import { attr } from '@microsoft/webui-framework';
import { WebUIFormElement } from '@microsoft/webui-framework/form.js';

export class CustomInput extends WebUIFormElement {
  @attr name = '';
  @attr value = '';
  @attr({ mode: 'boolean' }) required = false;
  inputEl!: HTMLInputElement;
  private hydrated = false;

  protected override hydratedCallback(): void {
    this.hydrated = true;
    this.$delegateNativeValidation(this.inputEl);
    this.$setFormValue(this.value);
    this.syncValidity();
  }

  protected override $syncFormDisabled(disabled: boolean): void {
    this.inputEl.disabled = disabled;
    this.$setFormValue(this.value);
  }

  onInput(e: Event): void {
    this.value = (e.target as HTMLInputElement).value;
  }

  valueChanged(): void {
    if (!this.hydrated) return;
    if (this.inputEl.value !== this.value) {
      this.inputEl.value = this.value;
    }
    this.$setFormValue(this.value);
    this.syncValidity();
  }

  requiredChanged(): void {
    if (!this.hydrated) return;
    this.syncValidity();
  }

  private syncValidity(): void {
    if (this.required && !this.value) {
      this.$setValidity({ valueMissing: true }, 'Required', this.inputEl);
    } else {
      this.$setValidity({});
    }
  }
}

CustomInput.define('custom-input');
```

Follow these `ElementInternals` rules in WebUI components:

- **Attach `internals` and set static `internals.role` in `constructor()`.**
  Never mutate host DOM attributes in the constructor.
- **Prefer semantic shadow elements for zero-JS SSR landmarks and controls.**
  Use native `<button>`, `<input>`, `<nav>`, and `<label>` inside templates so
  accessibility works on the first SSR paint before JavaScript loads; reserve
  `internals.role` / `internals.aria*` for host-level custom widgets.
- **Preserve pre-hydration FACE callbacks until `hydratedCallback()`.**
  `formDisabledCallback`, `formResetCallback`, and `formStateRestoreCallback`
  can run during upgrade or while `w-hydrate="lazy"` is deferred, before
  `w-ref` targets exist or defaults are captured. Never mutate the authored
  `disabled` attribute, overwrite defaults, or access `w-ref`s before hydration
  (`WebUIFormElement` stores `<fieldset disabled>` in `isDisabled` and invokes
  `$syncFormDisabled(disabled)` only once hydrated and connected; queue resets
  until `hydratedCallback()`).
- **Use `internals.states` (`:state(...)`) only for runtime-only internal states.**
  Toggle client-only states like `:state(dirty)` with `this.$setState(name, active)`
  without mutating host attributes; use HTML attributes (`?data-*`) and native
  `:disabled` for states that must be styled during SSR.
- **Use `$setFormValue`, `$setValidity`, and `setCustomValidity` together.**
  `WebUIFormElement` submits `null` and clears validity automatically when
  `this.isDisabled`, preserves `setCustomValidity()` across constraint updates,
  validates anchor containment safely, and exposes `$delegateNativeValidation()`
  to work around Chromium's silent shadow validation-popup bug without timer leaks.

### Progressive streaming hydration

Streaming is an opt-in host integration, not required for ordinary SSR.
`<boundary>` declares a named checkpoint; boundaries cannot nest, occur inside
repeats, or sit inside `<svg>` / `<math>`. Add an optional direct `<fallback>`
child (or boolean `defer`) on Document TreeScope (Light DOM) HTML boundaries —
in the entry document or inside Light-DOM component templates and routed
`<outlet />` descendants, outside ShadowRoots — to defer slow regions via
`advance()` and resolve them in any completion order via `resume()` /
`resume_current()` (`resumeCurrent()`), while still allowing fast boundaries
(and ShadowRoot-enclosed boundaries) to stream inline in order in the same
response. Out-of-order
deferral uses native HTML `<template for>` when supported and an automatic
lazy fallback on other browsers. Start the browser streaming coordinator with
pure-ESM `startStreaming(options?)` from
`@microsoft/webui-framework/streaming-runtime.js`: call bare
`startStreaming()` when `<boundary>` is only in the entry document with external
`<link>` or no CSS and scripted/native elements; pass `spans: streamingSpans`
(`streaming/spans.js`) when `<boundary>` lives inside reusable component
templates (enabling early Light-DOM shell hydration while inner deferred
boundaries resolve before `</body>`); pass `styles: streamingStyles`
(`streaming/styles.js`) when streaming `--css style` inline stylesheets or
components with `.style.css` overrides; and pass `staticHosts: streamingStaticHosts(...)`
(`streaming/static-hosts.js`) when boundaries stream scriptless
custom-element hosts (or use a conditional
`@microsoft/webui-framework/dpu-fallback.js` import for zero-JS scriptless HTML
out-of-order streaming on browsers with native `<template for>` support).
`startStreaming()` fails immediately and loudly with exact import instructions
if any required streaming capability is missing.

Full-featured `startStreaming()` setup:

```typescript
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

Before adding streaming, read the
[`<boundary>` reference](/learn/directives/boundary) for placement, `<fallback>`,
and keys, and [progressive streaming hydration](/build/hydration#progressive-streaming-hydration)
for the browser coordinator and host lifecycle. The host must honor ordering,
backpressure, and cancellation; bytes already streamed cannot be rewound.

### Lazy component mounting

This is the **only** sanctioned exception for inserting UI from JavaScript:
mounting a lazily loaded component through the component-asset API into an
explicit `w-ref` slot. It does not authorize manually building
ordinary UI or removing a child owned by a parent template.

Prefer the template-driven `<if lazy>` form, which needs no DOM insertion at all:

```typescript
// Optional speculative warming on hover/focus (unawaited; waits until window load):
onSettingsIntent(): void {
  void this.$prefetch('showSettings');
}

// Opening sets state directly and loads at high priority without waiting for load:
openSettings(): void {
  this.showSettings = true;
}
```

```html
<if condition="showSettings" lazy>
  <settings-dialog @close="{onCloseSettings()}"></settings-dialog>
</if>
```

Without `<if lazy>`, follow [static component assets](/learn/interactivity#loading-static-component-assets)
to dynamically import the generated `aot/components/<tag>.client.mjs` module
alongside the component script, call `register()`, and mount the custom element
into an explicit `w-ref` slot. Load the normal entry first. Component assets
cannot be combined with `<route>`; use the router for routed components.

The bundler owns code splitting and asset URLs. Do not invent hashed stylesheet
paths or edit generated modules. Real open failures need visible errors; resetting
a promise does not guarantee retrying a failed native ESM import.

## Routing

```html
<route path="/" component="app-shell">
  <route path="" component="home-page" exact />
  <route path="users" component="user-list" exact />
  <route path="users/:id" component="user-detail" exact />
</route>
```

- Child paths are relative to the parent (no leading `/`).
- Use `exact` on leaf routes; omit it on parents that have `<outlet />`.
- Path params: `:id` (required), `:query?` (optional), `*path` (catch-all).
- Initial SSR delivers CSS only for the matched route chain; inactive route
  styles remain deferred until navigation. Matched route CSS targeting the
  Document is applied before `</head>`. ShadowRoot-targeted Link CSS is preloaded
  from the head and applied inside its owning root. Static request-reachable
  Shadow roots are preloaded the same way.

| Attribute | Example | Description |
|---|---|---|
| `path` | `"users/:id"` | URL path template (relative to parent) |
| `component` | `"user-detail"` | Component tag to mount |
| `exact` | (boolean) | Require exact path match |
| `query` | `"action,to,subject"` | Allowlist of query params set as attributes (deny-by-default) |
| `keep-alive` | (boolean) | Preserve DOM and local state across navigations |
| `cache-tags` | `"thread:{threadId},inbox"` | Cache tag templates resolved at render time |
| `invalidates` | `"inbox,sent,counts"` | Tags auto-invalidated after mutation actions |
| `pending` | `"loading-skeleton"` | Loading UI for slow navigations (>150ms) |
| `error` | `"error-display"` | Error boundary on fetch failure |

All attributes are validated at build time. Referencing a non-existent `pending`
or `error` component is a compile error.

```typescript
import { WebUIRouter } from '@microsoft/webui-delivery/router.js';

const router = new WebUIRouter();
router.start({
  loaders: {
    'home-page': () => import('./pages/home-page.js'),
    'user-detail': () => import('./pages/user-detail.js'),
  },
});
```

The default is JSON-only. Configure selected policies once in `start()`:
`transport: ndjson()` from `resources.js`; `cache: navigationCache(options)`,
`actions: routeActions()`, `preload: routePreload()`,
`boundaries: routeBoundaries`, and `transitions: viewTransitions` from
`router.js`. Preload requires a configured cache. There is no singleton or
second constructor configuration. Do not mutate configuration while running;
destroy before restarting.
For interaction-deferred routing, statically import `routePreload` from
`@microsoft/webui-delivery/router/preload.js`, call `prepare()` on the policy,
and pass that same policy to `start()` after dynamically importing `router.js`.
When a Service Worker is active, `routePreload()` tags speculative partial
fetches with `X-WebUI-Prefetch: 1` on hover/focus, and `preload.warm(path)`
posts `{ type: 'webui:warm-route', path, buildId }` to the worker so route
shards (via the standalone `@microsoft/webui-delivery/sw-shards.js` entry) can
warm before click.
See [selecting router capabilities](/build/routing#selecting-router-capabilities)
for the import/configuration pairs.
Navigation caching defaults to a 4 MiB estimated decoded-data budget.
Configure `maxBytes` through [cache options](/build/routing#tagged-cache);
`maxBytes: 0` disables retention, including preloads.

Route loaders (`static loader({ params, query, signal })`) and actions
(`static action({ formData, params, signal })`, enabled by
`router.start({ actions: routeActions() })`) live on the component class.
Unselected policies are excluded by tree-shaking. Selected event listeners
are ready at startup; route/component behavior modules remain lazy imports.

Every route intended for partial navigation must register a custom element.
Scriptless templates are registered by the compiler-owned host runtime. If a
route remains unregistered after template publication and loader resolution, the
router navigates the document so the server can render it.

Full detail: [Routing](/build/routing).

## State JSON

```json
{
  "title": "My App",
  "user": { "name": "Alice", "role": "admin" },
  "items": [
    { "id": "1", "label": "First", "done": false },
    { "id": "2", "label": "Second", "done": true }
  ],
  "isAdmin": true,
  "showBanner": false
}
```

**Path resolution:** `title`, `user.name`, `items.0.label`, `items.length`

**Missing paths:** text bindings render empty. In conditions, a missing
identifier is falsy, so `path` is false and `!path` is true. No error.

**Route-scoped state.** Each route handler should return only the keys that
route's template binds to. Sending full app state on every route wastes
bandwidth and render time. With exact projection, event-only arguments such as
`choose(shell.id)` need not send the whole `shell`. Authored navigation keys
and roots used to render the route still carry their whole values.

### Reserved `$webui` state

The top-level `"$webui"` object is reserved for trusted host metadata.
Do not put translations in it. Its document settings are:

```json
{
  "$webui": {
    "headEnd": "<link rel=\"preload\" as=\"image\" href=\"/hero.avif\">",
    "bodyStart": "<!-- immediately after <body> -->",
    "bodyEnd": "<script src=\"/livereload.js\"></script>",
    "assetBase": "https://cdn.example.com/b123/"
  }
}
```

These four settings are optional strings. `headEnd`, `bodyStart`, and `bodyEnd`
are emitted raw immediately before `</head>`, after `<body>`, and before
`</body>`, respectively. Missing, empty, `null`, or non-string HTML members are
ignored. `assetBase` overrides the build's `--asset-base` for this response
(see [CLI reference](/reference/cli/)); `null` keeps the build value, and an
invalid value fails the render. WebUI strips the reserved object from hydration
and partial-navigation state, so client-side templates and code cannot read it.
Asset-base checks cover basic form and character safety, not complete HTTP
hostname or port validation. Supply a valid deployment URL.
The response's asset base is the exception: the rendered head carries it as
`<meta name="webui-asset-base" content="...">`, so an entry module can set its
bundler's public path from it.
Compiler-emitted FAST 2/3 Link stylesheets follow that asset base for SSR and
client-created components, including templates loaded through WebUI delivery.
Authored links keep their authored URLs.

**Never put request-derived or otherwise untrusted content in `$webui`.** The
HTML injection values are not escaped and can create an XSS vulnerability. See
[Integrations](/build/integrations/) for host-specific rendering details.

### Truthiness

| Value | Truthy? |
|---|---|
| `true` | Yes |
| `false` | No |
| `0` | No |
| Non-zero number | Yes |
| `""` (empty string) | No |
| `"false"` (string!) | **Yes** (non-empty string) |
| `[]` (empty array) | No |
| `{}` (empty object) | No |
| Nonempty array or object | Yes |
| `null` / missing key | No |

**Never use the string `"false"` for boolean state. Use real booleans.**

These rules apply on both server and client. `<if condition="items">` and
`<if condition="items.length">` both test whether an array is nonempty.
Nested paths such as `<if condition="actions.trailing">` also work.
Use `.length` for count comparisons such as `<if condition="items.length > 1">`.

## Anti-patterns

### Building UI from JavaScript

```typescript
// WRONG
const row = document.createElement('div');
row.textContent = item.name;
this.list.appendChild(row);

// WRONG
this.list.innerHTML = items.map(i => `<div>${i.name}</div>`).join('');
```

```html
<!-- RIGHT -->
<for each="item in items">
  <div>{{item.name}}</div>
</for>
```

### Styling from JavaScript

```typescript
// WRONG
this.panel.style.background = this.isActive ? 'blue' : 'transparent';
this.panel.classList.toggle('active', this.isActive);
this.shadowRoot.adoptedStyleSheets = [sheet];
```

```html
<!-- RIGHT -->
<div class="panel" ?data-active="{{isActive}}">...</div>
```

```css
.panel[data-active] { background: var(--accent); }
```

### Animating from JavaScript

```typescript
// WRONG
el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 200 });
// WRONG
let o = 0; setInterval(() => { el.style.opacity = String(o += 0.05); }, 16);
```

```css
/* RIGHT */
.toast { transition: opacity 200ms ease; opacity: 1; }
@starting-style { .toast { opacity: 0; } }
```

### Unnecessary framework surface

```typescript
// WRONG - nothing in TypeScript touches these
@observable heading = 'Welcome';
@observable subtitle = 'Get started below';
```

```json
// RIGHT - server state JSON
{ "heading": "Welcome", "subtitle": "Get started below" }
```

### Shadow observables that mirror an expression

```typescript
// WRONG
@observable items: Item[] = [];
@observable hasItems = false;
onItemsChanged(): void { this.hasItems = this.items.length > 0; }
```

```html
<!-- RIGHT -->
<if condition="items.length">...</if>
<button ?disabled="{{currentIndex == 0}}">Prev</button>
<option ?selected="{{app.slug == currentApp.slug}}">{{app.name}}</option>
```

Loop variables compose with outer component state in the same expression, so
per-item flags like `isCurrent` in the SSR JSON are almost never needed.

Text bindings do path lookups only. If you need `{{currentIndex + 1}}` for a
1-based display, that is a legitimate `@observable` or a precomputed state key.

### Reading DOM instead of state

```typescript
// WRONG
const value = this.shadowRoot.querySelector('.count').textContent;
```

Use `@observable` for state TypeScript changes, template bindings for output,
and `w-ref` only for imperative APIs.

### Mutating `<for>` items in place (Dos and Don'ts)

Both `@observable` and `<for>` compare references with `Object.is`. When an
array updates, `<for>` skips any reused row whose item reference is unchanged.

```typescript
// DON'T: mutates an item in place — Object.is(oldItem, newItem) is true, so the row skips!
const item = this.items.find(i => i.id === id);
if (item) {
  item.done = !item.done;
  this.items = [...this.items];
}

// DON'T: mutates a nested object in place — same outer item reference, so the row skips!
item.author.name = 'New Name';
this.items = [...this.items];

// DON'T: clones every item unconditionally — defeats O(1) row skipping on unchanged rows!
this.items = this.items.map(i => ({ ...i }));

// DO: replace only the changed item (and any edited nested object along its path)
this.items = this.items.map(i =>
  i.id === id ? { ...i, done: !i.done } : i,
);

// DO: replace the item when updating a nested field
this.items = this.items.map(i =>
  i.id === id ? { ...i, author: { ...i.author, name: 'New Name' } } : i,
);

// DO: append/prepend while keeping existing item references unchanged (O(1) skip for existing rows)
this.items = [...this.items, newItem];
```

Outer `@observable` changes (for example `this.activeId = id` or
`this.theme = 'dark'`) still update every row that reads them automatically —
you do **not** need to clone list items when only outer state changes.

### Hand-built platform primitives

```html
<!-- WRONG -->
<div class="modal-backdrop" @click="{close()}">
  <div class="modal" role="dialog">...</div>
</div>

<!-- RIGHT -->
<dialog w-ref="{dialogEl}" @close="{onClose()}">...</dialog>
```

`showModal()` gives focus trapping, `inert` backdrop, Escape handling, and
top-layer stacking for free.

### Also not supported

1. **No ternary in templates.** `{{x ? 'yes' : 'no'}}` does not work.
2. **No function calls in bindings.** `{{formatDate(item.date)}}` does not work.
   Compute on the server or in an event handler.
3. **No mixed `&&` and `||`** in one condition. Split into nested `<if>` blocks.
4. **No parentheses in conditions.**
5. **No JavaScript in HTML templates.** Templates compile to binary.
6. **No JavaScript in CSS.** Use custom properties for dynamic values.
7. **No computed getters for SSR state.**
8. **Components inside `<for>` do NOT inherit loop variables.**
9. **No `import` or `require` in templates.** Components are discovered by file
   naming convention.
10. **Non-braced `w-ref`** fails the build. Use `w-ref="{name}"`.

## Pre-flight checklist

Before emitting WebUI code, confirm:

- [ ] No `createElement`, `innerHTML`, `appendChild`, or `insertAdjacentHTML`,
      except the documented component-asset mount into an explicit `w-ref` slot.
- [ ] No `.style.x =`, `classList`, `setAttribute('style')`, or
      `adoptedStyleSheets`.
- [ ] No `element.animate()`, `requestAnimationFrame` tweening, or animation
      library. Animation is in `.css`.
- [ ] Every `.ts` file exists because of an event, `w-ref`, lifecycle hook,
      fetch, or public API - not by default.
- [ ] Every `@observable` / `@attr` is read or written by TypeScript, or is
      public API. Otherwise it moved to the state JSON.
- [ ] List updates replace changed item objects (`items.map(i => i.id === id ? { ...i, done: true } : i)`)
      instead of mutating items in place before `[...items]`, and reuse
      unchanged item references when appending or editing.
- [ ] No observable mirrors an expression the template can evaluate.
- [ ] Every `{{binding}}`, `<if>`, and `<for>` path exists in the state JSON.
- [ ] Every `w-ref` uses braces.
- [ ] A built-in element was considered before a hand-built one
      (`<dialog>`, `popover`, `<details>`).
- [ ] `::view-transition-*` rules are in the entry template, not component CSS.
- [ ] `prefers-reduced-motion` is honored wherever motion is used.
- [ ] No conditions mix `&&` with `||`, use parentheses, exceed 5 logical
      operators, or use a ternary.
- [ ] Every `<if lazy>` wraps a coarse-grained, initially-false boundary (never
      tiny `< 1-2 KiB` fragments, icons, skeletons, error states, or SSR-visible
      regions), nested `<if lazy>` is reserved for genuinely heavy sub-surfaces
      opened by a distinct secondary user interaction (never same-render/click
      waterfalls or tiny sub-UI) and paired with prefetching, mount-time
      `hydratedCallback()` boot imports no dialog/menu/picker barrels,
      `<if lazy>`-only components are not pre-registered in eager route preload
      lists, and stale `$prefetch()` calls are removed when `lazy` is removed.
- [ ] Every runtime native `<slot>` resolves to Shadow DOM (`<template shadowrootmode="open">`
      in a `--dom light` build); Light DOM static `<slot>` projection uses
      `<template w-inline>` or `<template w-inline="host">`.
- [ ] A sole bare top-level `<template>` is an explicit Light wrapper and is
      unwrapped even when the build fallback is Shadow; a directive-bearing
      `<template @event>` without `shadowrootmode` follows the build fallback
      (unwrapped in Light builds, Shadow in Shadow builds).

## Build and run

Building WebUI or a Rust host from source requires Rust 1.100.0 or newer.
Prebuilt binaries do not require Rust unless Rust is the selected host.

### Native applications

Install the complete, matching
[native toolchain](/start/installation#native-toolchain) and selected host
prerequisites, then:

```bash
webui init my-app --server rust --no-interactive
cd my-app
webui app check
webui app dev
webui app build
webui app start
```

`check` runs native TypeScript and host checks. C/C++/.NET host checks perform
builds and cannot run while an app writer owns the project. Build/dev/start
are mutually exclusive. `start` verifies the last complete host/protocol build
and compiles or restores nothing. Dev stops the host before rebuilding and
waits for another edit after failure. Use `build --frontend-only` before direct
host builds; those commands do not rebuild the frontend.
`--project <DIR>` selects an app for every `webui app` subcommand.
Machine supervisors can opt into `--control-stdin` and send one ASCII `S`
or close stdin for graceful shutdown; stdin control is disabled by default.

Generation is offline and never overwrites application files. Optional
`--install` restores selected host dependencies, not system tools or SDKs.
Package-manager selection applies only to Node/Bun runtime dependencies;
Bun defaults to Bun and Node to npm.
Go/C/C++ use `webui sdk check` and `webui sdk exec -- <command>` with
`.webui/sdk` or the authoritative `WEBUI_SDK_DIR`.
Use `webui reference --path [--project <DIR>]` for the offline authoring
reference. See [CLI reference](/reference/cli/) for configuration and flags.

### Package-managed CLI setup

Keep platform optional dependencies enabled. Package managers can block
WebUI's CLI setup script: follow the
[npm, pnpm, Yarn, or Bun approval steps](/start/installation#installation-policies)
before running it. Approve only reviewed packages, including separately
installed build tools when needed. Script approval and registry download
permissions are different; do not add blanket `--allow-remote=all` or
all-scripts overrides to generated install commands.

<span id="web-apps"></span>

### Template previews and custom web builds

For a custom package-managed build, install the CLI and browser framework, then bundle the
browser entry into `dist` before serving. A scriptless app can omit the framework
dependency and `--servedir` when it has no static assets.

```bash
# Install the CLI and optional browser framework
npm install @microsoft/webui @microsoft/webui-framework

# Dev server with live reload
webui serve ./src --state ./data/state.json --servedir ./dist --plugin=webui --watch

# Production build (emits protocol.bin, CSS assets, and generated client ES modules for --plugin=webui)
webui build ./src --out ./dist --plugin=webui --minify

# For localized builds, compile one release pack per language
webui i18n --manifest ./dist/i18n-manifest.json --locale en --catalog ./locales/en.json --out ./packs/en
webui serve ./src --plugin=webui --minify --state ./data/state.json --locale-pack ./packs/en/server.json

# Optional: also emit a zero-addon AOT ESM SSR module (protocol.ssr.mjs + .d.mts)
# Note: rejects protocols with <if lazy> or virtualized <for> repeats; omit and use native SSR for those (see CLI reference).
webui build ./src --out ./dist --plugin=webui --emit-js-ssr

# Optional: also emit route-split protocol shards for Service Workers / edge WASM hosts alongside protocol.bin
webui build ./src --out ./dist --plugin=webui --protocol-shards

# Inspect the compiled protocol
webui inspect ./dist/protocol.bin
```

`webui serve` listens on IPv4 loopback on a nonzero `--port` (port 0 is
rejected). It accepts `127.0.0.1`, `localhost`, and subdomains such as
`play.xbox.localhost` on its port. For a reverse proxy that forwards a custom
Host, add an exact `--allowed-host dev.example[:port]` (repeatable); only add
names you control.
Other Hosts are rejected before the app or API proxy handles them. See the
[serve CLI reference](./reference/cli/#webui-serve) for details.

Use the [CLI reference](/reference/cli/) for CSS/DOM modes, component discovery,
asset bases, generated assets, and shutdown options rather than guessing flags.
`--plugin=webui` automatically projects state from the same-named component
script and its `@observable` / `@attr` declarations. Keep your own bundler;
no manifest or bundler plugin is required. Unproven component source,
including custom decorators with unknown effects, keeps full state with a
build warning. Use inline static `@attr` options instead of calling helpers
when the class is defined. Build the protocol and browser outputs (including package
`dist`) from matching source revisions. See
[state projection](/build/hydration#build-time-state-projection).
If the browser entry imports generated modules, use the
[single-compilation build pipeline](/build/integrations/node#single-compilation-builds).

For custom Node hosts, import `Protocol`, streaming APIs, and runtime types
from `@microsoft/webui`. Build scripts import `build`, `prepareBuild`,
`emitJsSsr`, `compileProjection`, `verifyRuntimeCapabilities`,
`assertClientCapabilities`, and compiler types from `@microsoft/webui/build.js`,
not the root:

- **Programmatic AOT JS SSR:** pass `emitJsSsr: true` to `build({ appDir, emitJsSsr: true })`
  or `prepared.finish({ emitJsSsr: true })` to receive `result.jsSsr`
  (`.ssr.mjs`) and matching `result.jsSsrDeclaration` (`.ssr.d.mts`),
  or call `emitJsSsr(protocolBytes, { plugin, defaultEntry })`
  to emit `{ code, declaration }` from existing `protocol.bin` bytes.
- **Opt-in route-split protocol shards (Service Workers & edge WASM):** long-lived
  servers should keep loading monolithic `protocol.bin`. For memory-constrained
  Service Workers or hybrid Server-SSR + offline-SW apps, pass
  `protocolShards: true` (or `{ routeGroups, offlineRoutes, sharedStrategy, splitLazyOverlays }`)
  to `build()` / `prepared.finish()` (or `--protocol-shards` on `webui build`)
  to emit `protocol-shards/` (`shards.json`, `shell.<hash>.bin`,
  `shard.<group>.<hash>.bin`) alongside `protocol.bin` with matching `buildId`
  and `X-WebUI-Style-Inventory` bit positions, and consume them in the worker
  with `createShardedProtocol` from `@microsoft/webui-delivery/sw-shards.js`.
  See [Route-split protocol sharding](/build/performance#opt-in-route-split-protocol-sharding-service-workers-edge-hosts)
  and [WebAssembly sharding](/build/integrations/wasm#route-split-protocol-sharding).
- **Generated client ES modules:** `build({ appDir, plugin: 'webui' })` and
  `prepareBuild({ appDir, plugin: 'webui' })` emit code-splittable client ES
  modules by default (`result.jsClientEntry`, optional
  `result.jsClientRoutesEntry` for routed apps, and `result.jsClientFiles`). Pass
  `registerAotClient` from `aot/entry.client.mjs` to
  `startRuntime({ client: registerAotClient, ... })` (and for routed apps, pass
  `loadRouteAotClient` from `aot/routes.client.mjs` to
  `router.start({ aotRoutes: loadRouteAotClient })`) alongside root
  `@microsoft/webui-framework` exports (`WebUIElement`, `observable`, `attr`,
  `flush`, `getSSRState`, `retainSSRState`), `./runtime.js`, `./static-hosts.js`,
  `./form.js` (`WebUIFormElement`), and `./virtual.js`.
- **Build-time capability verification:** `built.requiredCapabilities` exposes
  `{ styles: 'link' | 'light-link' | 'style' | 'module' | null, styleStrategies: ('link' | 'light-link' | 'style' | 'module')[], staticHosts: boolean, streaming: boolean, streamingSpans: boolean, streamingStyles: boolean, streamingStaticHosts: boolean }`.
  Verify client bundles with `verifyRuntimeCapabilities(built, { metafile })` or
  `assertClientCapabilities(built, { metafile })` (accepting `{ metafile }`,
  `{ modules }`, or `{ sources }`, plus optional
  `{ checkRuntime?: boolean, checkHydrate?: boolean, checkStreaming?: boolean }`). `webui app build`
  runs this check automatically. See
  [Build-time capability verification](/build/integrations/node#build-time-capability-verification).

One npm package ships both native addons; using one API does not load the
other addon. CLI installation stays the same. See
[Node entry points](/build/integrations/node#choose-an-entry-point) for artifact overrides.

Authoring mistakes fail the build with a structured diagnostic carrying a stable
code, source location, snippet, and a `help:` fix. Branch on the `code`, never
the message. `--format json` emits one JSON object per error, starter browser
build warning, state-projection fallback warning, `lazy-static-import-defeat`
warning, `native-control-attribute` warning, or
`unsupported-condition-operators` warning on stdout.

### External component discovery

Native `--components` discovery derives names from `<component-name>.html`,
scanning the package's `components/` directory by default, with no package-root
fallback. A package can select alternate ordinary HTML roots with
`"webui": { "components": ["./src/components"] }` in its `package.json`.
Only the listed directories are scanned; `[]` disables ordinary fallback.
Roots must be readable package-relative directories, including their symlink
targets. Invalid metadata and paths are errors. FAST CEM assets remain separately
resolved. Explicit local paths and the app directory are scanned as given; do
not repeat the app directory in `--components`.
Template/style exports and CEM names are not interpreted by default discovery;
FAST's special metadata-based layouts remain separate.
Npm collection spellings `@scope/*` and `@scope/package/*` are accepted.
Package subpaths and traversal are not package identifiers; use `./components`
or another explicit local path for filesystem discovery.
Import browser registrations through the package's module exports separately.
Catalog script ownership follows matching `.ts`/`.js` siblings per component;
package exports and `.spec.ts` files do not make unrelated scriptless tags
require registration imports or projection entries.

### WebUI Press

Press is the optional Markdown-site tool, not part of ordinary component
authoring. Use `@microsoft/webui-press` at the same version as `@microsoft/webui`.
Before configuring a site, read the [Press reference](/reference/webui-press)
for commands, layouts, page state, named regions, and appearance.

Prefer its built-in configuration and extension points over copying the shell,
patching generated HTML, or duplicating appearance storage and listeners.
Page state is client-facing: namespace application data to avoid reserved keys
and never include secrets.

Keep source-file links such as `[Install](guide/install.md#setup)` in Markdown.
Press maps discovered Markdown destinations to their actual public page routes
during build/serve, including index pages and `nav.source` overrides, without
changing the source files. Relative links start from the Markdown source
directory; root-relative links start at `contentDir`. Query strings, fragments,
and `basePath` are preserved. See
[Markdown page links](/reference/webui-press#markdown-page-links).

## Server integration

Choose a supported [host binding](/build/integrations/), load `protocol.bin`
once, and reuse it with JSON state per request. In Rust, load it with
[`Protocol::from_bytes`](/build/integrations/rust). Native bindings need a
compatible platform library; WASM is a separate browser-hosted option. Rust
hosts that prefer peak throughput over runtime `protocol.bin` hot-loading can
also opt into build-time AOT codegen via `microsoft-webui-codegen-rust` in
`build.rs` (see [Build-time AOT Rust codegen](/build/integrations/rust#aot-rust-codegen)).

Keep request state, route information, and CSP nonces request-scoped. Follow the
binding's guide for rendering and partial responses rather than translating API
names between languages. With nonce-based CSP, use the same response nonce for
renderer output, authored module scripts, and modulepreload links.

For client-side routing, pair partial-navigation responses with AOT route
loaders; see [routing](/build/routing).
Streaming additionally requires host lifecycle and transport handling; follow
the [streaming guide](/build/hydration#progressive-streaming-hydration), not a
hand-built browser record format.

## Where to read more

| Topic | Page |
|---|---|
| Directives (`if`, `for`, attributes, `route`) | [/learn/directives/](/learn/directives/) |
| Component authoring and interactivity | [/learn/interactivity](/learn/interactivity) |
| Lazy/interaction policy syntax and combinations | [/learn/directives/lazy](/learn/directives/lazy) |
| Virtualized lists, grids, and opt-in subpaths | [/learn/directives/virtual](/learn/directives/virtual) |
| Hydration lifecycle, projection, and streaming | [/build/hydration](/build/hydration) |
| Best practices and React-habit pitfalls | [/reference/best-practices](/reference/best-practices) |
| Performance strategy, bundle budgets, and measurement | [/build/performance](/build/performance) |
| Official cross-framework benchmarks | [/reference/benchmarks/](/reference/benchmarks/) |
| Routing, loaders, actions, caching | [/build/routing](/build/routing) |
| Design tokens and theming | [/learn/css-tokens](/learn/css-tokens) |
| CLI flags, diagnostics, exit codes | [/reference/cli/](/reference/cli/) |
| WebUI Press named regions | [/reference/webui-press](/reference/webui-press) |
| Rust, Node, Go, .NET, Dart, WASM, FFI, Electron, Tauri | [/build/integrations/](/build/integrations/) |
| Render a first page | [/start/first-page/](/start/first-page/) |
| Add a scriptless component | [/start/first-component/](/start/first-component/) |
| Add browser behavior | [/start/add-interactivity/](/start/add-interactivity/) |
