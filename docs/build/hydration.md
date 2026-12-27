---
title: "Hydration"
description: "Connect browser behavior to server HTML, choose deferred or streaming activation, and configure state projection and Trusted Types."
---

# Hydration

Hydration attaches browser bindings and listeners to existing server-rendered
HTML. Import your authored component modules from a browser entry to register
them; static SSR does not require the framework.

| Component files | Browser behavior |
|-----------------|------------------|
| `user-card.html` + `user-card.ts` or `user-card.js` | The authored class owns events, lifecycle, reactive state, and imperative APIs |
| `user-card.html` only | The server-rendered HTML stays inactive unless later navigation or state changes require browser rendering |

Use [Interactivity](/learn/interactivity) to write a component class.
This page covers when its behavior becomes ready and which state reaches it.

Build and deploy `protocol.bin` and the browser bundle with matching WebUI
versions. Rebuild both after upgrading.

Text bindings retain their surrounding authored whitespace on the server and
during browser updates. Values are not trimmed; ordinary HTML whitespace
collapsing and CSS such as `white-space: pre-wrap` determine their appearance.
Native HTML rules still apply, including ignoring the first newline immediately
after an opening `<pre>` or `<textarea>` tag.

Formatting-only ASCII whitespace containing a line break between elements or
directives is omitted from both server HTML and browser-rendered blocks, while
inline spaces, tabs, and non-ASCII spaces (such as `&nbsp;` or literal U+00A0)
are preserved. Inside `<pre>`, `<textarea>`, `<listing>`, `<script>`,
`<style>`, inert `<template>` (without `shadowrootmode`), `<xmp>`, and
`<plaintext>` — and their descendants, including `<if>` and `<for>` blocks —
all authored formatting whitespace is preserved identically on the server and
in the browser.

Use `<noscript>` for ordinary no-JavaScript fallback HTML, including form
controls. Server HTML preserves the fallback markup for documents with
scripting disabled, while compiled client templates strip `<noscript>` bodies
to empty `<noscript></noscript>` placeholders so client-created components do
not ship dead fallback bytes or parse fallback controls, bindings, or event
handlers.

## HTML-Only Components

HTML-only components can use bindings, attributes, `<if>`, and `<for>`. Their
initial server-rendered DOM needs no hydration work or browser state.

When the framework is loaded, it can later activate the compiled template for
soft navigation or a browser-applied state update. Client-created instances
mount immediately. Existing repeated content remains in place until its
collection is explicitly supplied; supplying an empty array removes it.

An app that remains static after SSR does not need the framework. An app that
wants HTML-only soft navigation or browser-applied template updates calls
`startRuntime({ staticHosts })` (plus any matching `styles` installer) in its
browser entry; see [Starting the Runtime](#starting-the-runtime).

## Authored Components

Add a sibling module only when the component owns browser behavior:

```typescript
import { WebUIElement } from '@microsoft/webui-framework';

export class UserCard extends WebUIElement {
  // Events, lifecycle, decorators, or imperative APIs belong here.
}

UserCard.define('user-card');
```

Exact initial state projection includes `@observable` and `@attr` fields,
and the template state needed by event arguments. For example, an argument
`project.id` inside a repeat carries the ID and fields the client needs to keep
that repeat working, not every field in each project. Passing `project`
instead passes the whole item. Authored `@observable` and `@attr` values stay
whole. Ordinary display-only roots already exist in the rendered HTML and do
not enter initial state just because a component has interactivity.
Moving the same hydrated component within one JavaScript turn preserves those
rendered values and applies any pending reactive changes.

An authored component with no decorators or state-valued event arguments can
therefore wire its behavior without adding any startup state.

For a normal buffered page, load authored component definitions with a
parser-inserted, non-async ES module script or a classic `defer` script. If a
classic script blocks parsing, place it after every SSR instance it may upgrade.
This guarantees that each component subtree exists before upgrade. WebUI then
hydrates synchronously inside `super.connectedCallback()`; when it returns,
bindings, events, and `w-ref` references are ready. Progressive streaming pages
use the early async module contract described below instead.

Until a containing WebUI component hydrates, descendants must not insert,
remove, or reorder its server-rendered nodes.

Components using `@event` must be authored because the compiler needs a real
handler implementation. Do not add an empty class merely to make template
bindings or routing work.

## Starting the Runtime

`@microsoft/webui-framework` is side-effect-free at the package root. Import
your authored component modules, then call `startRuntime(options?)` from
`@microsoft/webui-framework/runtime.js` with only the capabilities your
application needs so standard ES module bundlers tree-shake unused subsystems:

```ts
// Minimal tree-shaken entry for Shadow + Light `--css link`
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import './user-card.js';

startRuntime({ styles: linkStyles });
```

Choose or omit each option to tree-shake unused bytes:

- `styles: linkStyles` (`@microsoft/webui-framework/styles/link.js`) for Shadow + Light `--css link` builds.
- `styles: lightLinkStyles` (`@microsoft/webui-framework/styles/light-link.js`) for Light-only `--dom light --css link` builds.
- `styles: inlineStyles` (`@microsoft/webui-framework/styles/style.js`) for `--css style` builds.
- `styles: moduleStyles` (`@microsoft/webui-framework/styles/module.js`) for `--css module` builds.
- Bare `startRuntime()` (omit `styles`) for styleless apps or Light DOM SSR-only Link/Style pages where `<head>` owns CSS.
- `staticHosts` (`@microsoft/webui-framework/static-hosts.js`) only when scriptless components mount dynamically in routes, `<if>`, or `<for>` (or via imperative client creation or browser-applied state updates).
- `renderCompletion` (`@microsoft/webui-framework/render-completion.js`) only when application code calls `$whenRendered()` directly (auto-enabled when `@microsoft/webui-framework/lazy.js` or `@microsoft/webui-framework/virtual/*` is imported). Pass `renderCompletion: hydrationCompletion` from `@microsoft/webui-framework/hydration.js` instead when you also need `$whenHydrated()` / `whenHydrated()`.

If you are migrating from the removed side-effect `import '@microsoft/webui-framework'`
and want all runtime features enabled before trimming unused imports, pass the
CSS strategy matching your build's `--css` flag (or an array of the matching
installers when per-component `.link.css`, `.style.css`, or `.module.css`
overrides mix strategies in one build - pass only the strategies listed in
`requiredCapabilities.styleStrategies` so unused engines tree-shake):

```ts
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
// Match your build's --css flag: linkStyles (styles/link.js),
// lightLinkStyles (styles/light-link.js), inlineStyles (styles/style.js),
// or moduleStyles (styles/module.js).
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

startRuntime({
  styles: linkStyles,
  staticHosts,
  renderCompletion,
});
```

`startRuntime()` validates `#webui-data` capabilities immediately at startup and
throws an actionable error naming the exact missing import if a required style
strategy (or routed scriptless `staticHosts` in development, or an active
SSR-only elided template in development when `FEATURE_HYDRATE` was compiled out
via `__WEBUI_FEATURES__`) is omitted. In both development and production, any
element that attempts to hydrate server-rendered DOM (or mount an elided
SSR-only template) when `FEATURE_HYDRATE` is disabled also fails loudly at mount
time.
Native `webui app build` and `webui-press` automatically inject compiler-derived
`__WEBUI_FEATURES__` defines (keeping `FEATURE_HYDRATE` enabled whenever SSR
hydration is possible, while allowing pure client-mounted apps to drop SSR
hydration with `{ hydrate: false }` and SSR-only islands to drop client-mount
cloning with `{ clientMount: false }`). Note that disabling `FEATURE_HYDRATE`
remounts disconnected client views fresh via `$wire` on reconnect after teardown
rather than re-adopting DOM nodes in place; keep `FEATURE_HYDRATE` enabled if an
app relies on in-place node preservation across teardown/reconnect. Custom Node
pipelines can auto-wire defines and chunk grouping with `createRuntimeDefines()`,
`createViteConfig()`, `createRolldownOptions()`, or `createEsbuildOptions()` and
verify bundles ahead of deployment with `built.requiredCapabilities`,
`verifyRuntimeCapabilities()`, and `assertClientCapabilities()` from
`@microsoft/webui/build.js`; see
[Build-time capability verification](/build/integrations/node#build-time-capability-verification).

<a id="lazy-hydration"></a>

## Deferred Hydration Lifecycle

Deferred policies keep the trusted SSR subtree in the DOM. They change when
browser rendering work and component bindings/listeners activate; they do not
defer HTML parsing, DOM construction, custom-element definition, or resource
discovery.

- Visibility policies activate shortly before the component enters the
  viewport or immediately before interaction.
- Interaction policy waits for pointer, focus, keyboard, input, change, or click
  intent and can keep the component module graph out of startup JavaScript and
  heap.
- Client-created components, successfully hydrated reconnects, and eager
  instance overrides mount eagerly.
- `hydratedCallback()` is the cross-policy signal for work that requires
  bindings or `w-ref` values. External callers can passively await upgrade and
  initial hydration with `whenHydrated(el)` or `el.$whenHydrated()` from
  `@microsoft/webui-framework/hydration.js` without forcing deferred hydration.
- `this.$hydratedFromSSR` is a read-only boolean reporting whether the instance's
  initial mount hydrated existing SSR DOM (`true` across eager, lazy-deferred,
  and streamed SSR, including while still deferred, and sticky across
  disconnect/reconnect; `false` on client-created and soft-nav mounts). Prefer
  `static loader()` + `ssrFresh` for route-level data, and check
  `this.$hydratedFromSSR` in component-level islands that fetch data on mount.
- Missing optional coordinator/browser support falls back to eager hydration.
- SSR bootstrap state (`#webui-data.state`) remains available while active
  SSR-open `<if lazy>` scripts and interaction boundaries settle (up to a
  15-second safety timeout), and is released automatically afterwards or on
  soft navigation so startup payloads are never retained indefinitely.
  Applications can read initial server-projected state before release via
  `getSSRState(key?)` (from `@microsoft/webui-framework`, `runtime.js`, or
  `templates.js`) and hold the bootstrap window across custom asynchronous
  component-module imports via `retainSSRState(promise?, timeoutMs?)`.

See the [Lazy Component Policy](/learn/directives/lazy) reference for
the complete policy matrix, required reservation syntax, combinations, and
per-instance overrides.

## Interaction-Triggered Application Hydration

Mark the application component:

```html
<template w-hydrate="interaction">
  <nav>...</nav>
  <outlet />
</template>
```

Then use the small router interaction entry instead of eagerly importing the
component graph:

```typescript
import {
  installInteractionHydration,
  wakeInteractionHydration,
} from '@microsoft/webui-framework/interaction-hydration.js';
import { routePreload } from '@microsoft/webui-delivery/router/preload.js';

const preload = routePreload({ onIntent: () => wakeInteractionHydration() });
const disposeHydration = installInteractionHydration({
  onError: () => preload.destroy(),
  load: async () => {
    const [, { WebUIRouter, navigationCache }] = await Promise.all([
      import('./component-definitions.js'),
      import('@microsoft/webui-delivery/router.js'),
    ]);
    new WebUIRouter().start({ preload, cache: navigationCache(), loaders });
  },
});
try {
  preload.prepare();
} catch (error) {
  disposeHydration();
  throw error;
}
```

Use `router/preload.js` for the static import and keep `router.js` behind
`import()` so the bundler can defer navigation code until activation.
Mouse hover can prefetch a route. Pointer-down, focus, keyboard, `input`, and
`change` interactions start loading the application; an eligible click waits
until it is ready, while early `input` and `change` edits apply natively without
cancellation and replay once in last-edit order (preserving `InputEvent` payload
such as `data`, `inputType`, and `isComposing`, including non-composed `change`
events inside open Shadow DOM) after the target listeners are ready.
The component-definitions entry imports `startRuntime` from `runtime.js`, any
required style/capability installers (for example `linkStyles` from
`styles/link.js`), and its component modules, then calls
`startRuntime({ styles: linkStyles })`.

This policy trades first-interaction latency for lower startup JS and heap, so
measure both. Prefer an eager root with `w-render="lazy"` descendants when
request-to-hydrated time matters. Synthetic replay cannot preserve transient
user activation or target closed-shadow controls; hydrate those paths eagerly.

For one offscreen singleton, interaction hydration can be combined with lazy
rendering. The boundary hydrates immediately after its module loads rather than
entering the visibility queue. See
[Lazy Rendering Until Interaction](/learn/directives/lazy#lazy-rendering-until-interaction)
for syntax and usage constraints.

Non-router apps can instead use the lower-level
`installInteractionHydration({ load })` entry (or `installIslandDelegation()`
from `@microsoft/webui-framework/island-delegation.js` for per-island startup).
Its `load()` promise must mean all target listeners are ready. Use
`isInteractionReplay(event)` (or `isIslandReplay(event)`) when ancestor capture
work must distinguish the synthetic replay.

### Pre-hydration form edits and caret selection

When a user interacts with native form controls (`<input>`, `<textarea>`,
`<select>`, `<option>`) or `WebUIFormElement` controls before initial SSR
hydration completes (such as under `w-hydrate="lazy"`, `w-hydrate="interaction"`,
or `installIslandDelegation()`):

- **Focused caret and selection:** If a text-selectable `<input>` or
  `<textarea>` inside the hydrating component has focus, its active selection
  range and direction are preserved across initial hydration in both Light DOM
  and open Shadow DOM.
- **User-edited controls:** Initial SSR hydration and queued pre-hydration state
  replays do not overwrite controls the user already modified from their SSR
  defaults (typed `<input>`/`<textarea>` values, toggled checkboxes, changed
  radio groups including `form="..."` associations, and changed `<select>`
  options). Untouched controls still receive queued initial updates, and normal
  reactive updates after hydration continue to patch controls as usual.
- **Early edit replay:** With `installInteractionHydration()` and
  `installIslandDelegation()`, native `input` and `change` events wake hydration
  without cancelling user input and dispatch one coalesced replay per control
  and event type in last-edit order once the owning module finishes loading.
- Components without form controls skip these checks completely during
  hydration.

### Images in deferred components

Visibility-deferred hydration delays JavaScript bindings, not image fetching. Use
`loading="lazy"`, `srcset`, `sizes`, and explicit image dimensions.

An `@load` or `@error` event may fire before a deferred component hydrates. If
component state depends on it, bind the image with `w-ref` and reconcile its
current status in `hydratedCallback()`:

```typescript
@observable imageState = 'pending';
image!: HTMLImageElement;

protected override hydratedCallback(): void {
  if (this.image.complete) this.updateImageState();
}

updateImageState(): void {
  this.imageState = this.image.naturalWidth > 0 ? 'loaded' : 'error';
}
```

Call the same idempotent method from `@load` and `@error`.

## Progressive Streaming Hydration

WebUI can hydrate a complete child region while its reusable parent component
is still rendering. Author a
[`<boundary>`](/learn/directives/boundary) where readiness changes:

```html
<!-- index.html -->
<head>
  <script type="module" async src="/index.js"></script>
</head>
<body>
  <ntp-page></ntp-page>
</body>
```

```html
<!-- ntp-page.html -->
<main>
  <h1>{{title}}</h1>
  <boundary name="search-ready">
    <search-box query="{{query}}"></search-box>
  </boundary>
  <section>{{slowFeed}}</section>
</main>
```

For a manually authored early entry, start the coordinator before component
hydration (when `<boundary>` is declared inside a component like `<ntp-page>`,
opt into `streamingSpans`):

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';
import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js';
import './ntp-page.js';
import './search-box.js';

startStreaming({ spans: streamingSpans });
startRuntime();
```

The host receives a descriptor when rendering reaches `search-ready`.
`resume` / `resume_current` (`resumeCurrent`) writes only that boundary,
allowing `<search-box>` to hydrate once its code and metadata are ready.
`advance` continues through the parent section and the next boundary or
response end - or, when called on a pending `deferrable` Document-HTML
boundary, emits its placeholder ([`<fallback>`](/learn/directives/boundary#fallback-markup)
if authored, or an empty marker placeholder by default) and parks it so the
rest of the shell flushes immediately and deferred boundaries resolve out of
order at the tail of `<body>`.

### Out-of-order streaming and browser support

Deferred boundaries stream as HTML Declarative Partial Updates
(`<template for="wb{id}">` targeting `<?marker>` / `<?start>...<?end>`):

- **Chrome and Edge 150+**: patched natively in the HTML parser with zero
  fallback JS downloaded, zero allocations, and zero `MutationObserver`s.
- **Firefox, Safari, and older browsers**: the coordinator detects the absence
  of `HTMLTemplateElement.prototype.htmlFor`, lazily loads a ~1.5 KB brotli
  fallback chunk only when a `<template for="wb...">` patch arrives, swaps
  patches into their placeholder ranges (including attaching Declarative Shadow
  DOM), and hydrates through the exact same coordinator.
- **Preload scanner hoisting**: WebUI automatically hoists `<link rel="preload">`,
  `<link rel="modulepreload">`, and CSS `<link>` hints immediately ahead of
  each `<template for="wb{id}">` (preserving CSP nonces) so browsers begin
  fetching boundary assets immediately instead of waiting for patch adoption.
- **Scriptless deferred boundaries (0 B JS on Chrome/Edge 150+)**: `Final`
  deferred boundaries containing pure HTML (no WebUI component hosts) omit
  `<script>` and `<webui-hydrate>` scaffolding completely. A page with only
  scriptless out-of-order boundaries needs no streaming coordinator at all -
  feature-detect native support and lazily import the standalone fallback only
  for browsers that lack `htmlFor`:

```html
<script type="module">
  if (!('htmlFor' in HTMLTemplateElement.prototype)) {
    import('@microsoft/webui-framework/dpu-fallback.js')
      .then((m) => m.installDpuFallback());
  }
</script>
```

On Chrome/Edge 150+, that downloads **0 B** of external JavaScript. On Firefox
and Safari, it loads only the standalone `@microsoft/webui-framework/dpu-fallback.js`
module (~1.5 KB brotli).

Boundaries can also occur in true conditions and selected route content. A
boundary-bearing subtree reached from a `<for>` body fails the build with
`boundary-in-repeat`. A complete `<for>` may instead sit inside one boundary,
and boundaries before or after a `<for>` are valid.

### Separate coordinator and application assets

The application must explicitly start the coordinator. To keep unrelated
application code out of `<head>`, author a small pure-ESM entry using
`startStreaming(options?)` from `@microsoft/webui-framework/streaming-runtime.js`:

```typescript
// src/streaming.ts - lean pure-ESM entry (~8 KB gzip, zero defines)
// Ideal for entry-document streaming and out-of-order Declarative Partial Updates
import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';

startStreaming();
```

`startStreaming(options?)` mirrors `startRuntime(options?)`: omitted streaming
capabilities are tree-shaken automatically by standard ES module bundlers:

- Bare `startStreaming()` when `<boundary>` is only in the entry document with external `<link>` or no CSS and scripted or native elements.
- `spans: streamingSpans` (`@microsoft/webui-framework/streaming/spans.js`) when `<boundary>` lives inside reusable component templates.
- `styles: streamingStyles` (`@microsoft/webui-framework/streaming/styles.js`) when streaming `--css style` inline stylesheets (or Shadow DOM checkpoints with inline `<style data-ws-style>`).
- `staticHosts: streamingStaticHosts(...)` (`@microsoft/webui-framework/streaming/static-hosts.js`) when boundaries stream scriptless `th: 1` custom-element hosts.

For applications that use all three capabilities - or as a drop-in **full 1:1
equivalent** when migrating from the removed side-effect
`import '@microsoft/webui-framework/streaming.js'`:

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

`startStreaming()` validates pre-existing DOM markers at startup and streamed
records on arrival, failing immediately and loudly with exact import
instructions if span markers/records, inline style markers/records, or
scriptless `th: 1` custom-element hosts are encountered without the matching
capability. You can also verify streaming coordinator bundles at build time via
`webui app build` or `assertClientCapabilities()` in
[`@microsoft/webui/build.js`](/build/integrations/node#build-time-capability-verification).

Register this file as a normal entry in your bundler, alongside the application
entry. WebUI does not create entries, inject this import, or provide a streaming
build plugin. Streaming does not require a particular bundler:

- Emit the streaming entry separately from application startup, preserving its
  initialization side effect.
- Share framework modules between the entries rather than bundling duplicate
  registries or lifecycle state.
- Identify the coordinator output and its static dependencies through the
  bundler's entry metadata, not generated filenames. Keep application code and
  dynamic hydration imports out of its early preload list.

Use your bundler's existing output metadata and asset handoff to map those
outputs to deployed URLs. No separate WebUI streaming manifest is required.

Render the resolved URLs in your page:

```html
<head>
  <for each="href in streamingImports">
    <link rel="modulepreload" href="{{href}}">
  </for>
  <script type="module" async src="{{streamingUrl}}"></script>
</head>
<body>
  <ntp-page></ntp-page>
  <script type="module" src="{{applicationUrl}}" fetchpriority="low"></script>
</body>
```

The coordinator must execute while the document is still parsing, so use
`type="module" async` for its head script. A module without `async` waits for
parsing to finish. The mode marker keeps streamed roots deferred and prevents
premature completion if the application arrives first.

Do not globally inject the coordinator into every module. Load its entry
explicitly instead. Do not preload deferred application chunks; authored
`fetchpriority="low"` modules are excluded from WebUI's automatic modulepreload
hints. Footer placement alone does not disable those hints.

When you deliver an application entry, deliver any required static shared-chunk
`modulepreload` links alongside it. Otherwise the browser must fetch the entry
before discovering those chunks, adding a network round trip. For a deferred
entry, keep these links beside that entry in the body rather than moving them
to the head. Use your bundler's existing dependency metadata for their URLs.

Delaying every component definition also delays interactivity and keeps pending
state alive longer. Load registrations needed for early-interactive boundaries
when needed, and defer unrelated application startup. Compiler-owned scriptless
hosts can load framework support on demand without importing your application.

### Timing and lifecycle

An explicitly bounded child can hydrate before its unfinished parent.
Other descendants wait for the parent. Registration alone does not prove
readiness: streamed metadata and HTML must also have arrived.

Use `hydratedCallback()` for setup that needs bindings, events, or `w-ref`
references. It runs synchronously exactly once after the first successful
ordinary hydration, client mount, streamed activation, or dormant static-host
wake, including a lazy activation. `connectedCallback()` can run earlier on a
lazy or deferred streamed host and can run again after reconnect, so it is not a
universal post-hydration signal. Actual timing still depends on module download,
visibility, server progress, and transport delivery.

WebUI dispatches these events on `window`:

- `webui:boundary-hydrated` after each commit, only when
  `window.__WEBUI_STREAMING_DEBUG__ === true`. Its `CustomEvent.detail` contains
  `{ sequence, terminal, kind }`. Sequence numbers are response order, not
  authored names. Keep this diagnostics flag off in production.
- `webui:hydration-complete` once the empty terminal record has arrived and no
  eager component, checkpoint, generated span, definition waiter, or ancestor
  barrier remains pending. It means the complete response lifecycle is done,
  not merely that the first interactive child is ready.

### Measuring commits in production

An analytics script may load after early hydration events. Read the
performance timeline instead: WebUI emits a `performance.mark()` for each
commit without a flag or listener.

| Mark | Emitted when |
| --- | --- |
| `webui:boundary:<id>` | A checkpoint commits |
| `webui:boundary:<id>:update` | A projected state update is applied |
| `webui:span:<id>` | A generated parent span completes |
| `webui:streaming:terminal` | The terminal record settles |

Because marks sit in the performance timeline, they can be read at any later
point:

```js
const commits = performance
  .getEntriesByType("mark")
  .filter((entry) => entry.name.startsWith("webui:"));
```

Boundary `<id>` values are response-local occurrence IDs, not declaration IDs
or authored names. Span IDs use a separate response-local namespace.

### Hydrating across several tasks

By default the coordinator drains its queue in one pass, which reaches
interactivity soonest. That assumes boundaries arrive spread across the
response. If an intermediary buffers and coalesces the response, records can all
arrive at once and hydrate in a single long task - exactly what streaming is
meant to avoid.

Set a millisecond budget to make the coordinator yield to the browser between
boundaries instead:

```js
window.__WEBUI_STREAMING_SLICE_MS__ = 5;
```

Set it before the application entry runs. It trades total hydration time and
the last boundary's interactivity for responsiveness during hydration, so leave
it unset unless you have measured a long task. Record order and every
correctness guarantee are unchanged.

Use the host streaming API rather than constructing or modifying generated
records. Malformed, truncated, out-of-order, or over-budget streams fail closed,
log an error, and do not emit `webui:hydration-complete`. Rebuild and deploy
the compiled artifacts, handler, and browser assets together. Mixed-version
streaming deployments are not supported.

### CSP and delivery

Pass the request nonce with `RenderOptions::with_nonce`. The handler applies it
to generated inline boundary scripts and module-preload hints. Give authored
application module scripts and any host-authored `rel="modulepreload"` links
the same response nonce. Preloading without it can give an imported module graph
different CSP authorization than its entry script, including later CSS-module
imports. Keep the application's script and style policies in force; do not
allow `data:` scripts to compensate. Use a fresh nonce per response.

For an authored entry, supply `cspNonce` as trusted server state using the same
value passed to `with_nonce`:

```html
<script type="module" src="/index.js" nonce="{{cspNonce}}"></script>
```

`FlushWriter::flush` means that WebUI handed all currently buffered bytes to the
HTTP transport. A server adapter, compression layer, CDN, or reverse proxy can
still buffer those bytes. Disable response buffering where appropriate and
verify early delivery through the production path.

### Updates

Commit an occurrence as updatable only when complete SSR markup should become
interactive before its slow state resolves. `update(instanceId, patch)` applies
projected state through normal reactivity. It never inserts or replaces markup
and never reruns hydration. If the class or parent barrier is still pending,
WebUI queues one shallow patch and applies it after successful activation.

## Trusted Types

WebUI automatically uses Trusted Types for native compiled templates and generated
CSS import maps when the browser supports them. By default, there is no setup call
or special import order: WebUI creates its private policy, named **`webui`**, lazily
on first use and caches created policies per `(window, name)`.

The application decides whether to enforce Trusted Types through its response CSP:

```text
require-trusted-types-for 'script'; trusted-types webui
```

To use a host-allowlisted policy name or a pre-created policy object instead of the
default `webui` name, pass `trustedTypes: trustedTypesPolicy(...)` to
`startRuntime()` or `startStreaming()` (exported from `@microsoft/webui-framework`,
`@microsoft/webui-framework/runtime.js`, `@microsoft/webui-framework/aot.js`, and
`@microsoft/webui-framework/streaming-runtime.js`):

```ts
import { startRuntime, trustedTypesPolicy } from '@microsoft/webui-framework/runtime.js';

// Custom allowlisted policy name (created lazily and cached per window/name)
startRuntime({
  trustedTypes: trustedTypesPolicy('app-trusted-types'),
});

// Or inject a pre-created policy object ({ createHTML, createScript? })
startRuntime({
  trustedTypes: trustedTypesPolicy(hostPolicy),
});

// Restore the default 'webui' policy (reuses any previously created 'webui' policy)
startRuntime({
  trustedTypes: trustedTypesPolicy(undefined),
});
```

Omitting `trustedTypes` keeps `trustedTypesPolicy` completely tree-shaken out of
default bundles (zero extra bytes). When a pre-created policy object is supplied,
WebUI still validates immutable compiler-template registration and
`script.type === 'importmap'` before invoking `createHTML()` or `createScript()`.

These directives supplement, not replace, your nonce-based `script-src` and
`style-src` policy. Pass the fresh response nonce to WebUI's renderer. Dynamic
`<link>` and `<style>` elements created by the framework and router (Light-DOM and
Shadow-DOM stylesheet links, stylesheet preloads, virtualizer base styles, and view
transitions) resolve the active CSP nonce via `resolveCspNonce(doc?)` in order:
`window.__webui.nonce`, falling back to `<meta name="webui-nonce" content="...">`.
Nonces and Trusted Types solve different problems. WebUI does not create a
`default` policy or require `'unsafe-eval'`.

If CSP restricts policy names, it must allow `webui` (or the policy name passed to
`trustedTypesPolicy()`), even when sink enforcement is not enabled. Let WebUI
create its named policy (or pass a pre-created policy object) and share one framework
module across bundles to avoid duplicate-policy rejection. Policy creation errors are
reported, not bypassed with strings. Browsers without Trusted Types keep normal rendering.
With `startRuntime()`, native WebUI routes support JSON and NDJSON partial
navigation under enforcement, including compiled conditions on routes that
were not part of the initial render. Conditions arrive as data, not scripts
to execute. Rebuild the protocol, lazy packs, and generated component assets
with the matching compiler when upgrading the framework and delivery packages.

**This policy is not an HTML sanitizer.** Treat compiled template resources and
component asset modules as executable application code. Serve them from trusted
endpoints and never populate them from user HTML or request state.
`registerTemplateData` is a trusted compiler-output
registration API, and registered HTML must remain immutable. Keep untrusted data
in normal escaped bindings.

Raw triple-brace state HTML is **not** promoted through the compiler policy.
Client raw-HTML updates with strings remain blocked under enforcement; a rejected
update leaves its previous DOM intact. FAST/string templates, arbitrary scripts,
event-handler attributes, and script URLs are not authorized by the compiler policy.
Trusted Types also does not sanitize HTML already delivered by the server.

## Build-Time State Projection

State projection is automatic with the WebUI plugin. Keep using your own
bundler, such as esbuild, Rspack, or Webpack, for browser code:

```bash
webui build ./src --out ./dist --plugin=webui
```

No bundler plugin or projection file is needed. The build does not bundle or
rewrite your JavaScript. Rebuild both the protocol and your browser bundle
when you change component source, and deploy them together. If a package
ships separately compiled browser code, build that output from the same
source revision WebUI analyzes. A stale package `dist` can need different
state than the source declares.

For automatic projection, put the class in the template's same-named `.ts` or
`.js` file, not both. Register it once with a top-level `Class.define('tag')`
or `customElements.define('tag', Class)` call. Import `WebUIElement`,
`observable`, and `attr` from `@microsoft/webui-framework` (or `WebUIFormElement`
from `@microsoft/webui-framework/form.js`); named aliases and
namespace imports work. Inherited fields can be inferred through explicit
relative `.ts` or `.js` imports in the app source tree (or the script's
directory for external components). A `.js` specifier can refer to its `.ts`
source when there is no competing JavaScript file.

Use the same component source and preserve its registrations, inheritance,
and decorators in the browser bundle. Declare reactive state on the class
rather than applying decorators at runtime, and pass inline static options to
`@attr(...)`. Do not replace component registration methods or patch the
built-in APIs used by decorators. WebUI can project through a custom
field or method decorator when it can prove that decorator leaves reactive
state unchanged. For example, a decorator can record a member name in a
private `WeakMap`, or return an unchanged method descriptor. A plain WebUI
build doesn't execute decorators or infer the effects of arbitrary calls,
aliases, custom loaders, or registration code. If it cannot prove a
component's state needs, it warns (`PROJ-B003`) and retains full state for
responses that need that component rather than dropping fields. A component
with no state fields can still project to an empty object.

If you need to verify which source modules and bytes your external bundler
actually emitted, supply [exact bundle proof](/build/integrations/node#exact-proof-from-an-external-bundler).
Use [single-compilation builds](/build/integrations/node#single-compilation-builds)
if your entry imports generated lazy or component modules.

## State Sent to the Browser

For components with proven state surfaces, the initial page includes whole
`@observable` and `@attr` values needed on the active route, plus the narrow
leaf fields needed by template event arguments, client-primed native properties,
and template-only bindings driven by reactive state (such as inactive `<if>`
branches, `<for>` bodies, mixed bindings, and child components mounted inside
them). Template values used only for server rendering - including static sibling
fields in the same object - stay out of browser state. Closed lazy regions do not
add initial state. Projected `@attr` and template fields use JavaScript property
names; an existing SSR host attribute still wins during hydration.

For example, `open(note.body.length)` can receive the UTF-8 byte count
without sending the text of a long note. Pass `note.body` instead if the
handler needs the text itself. Authored observable and attribute values
are not replaced with lengths.

Later soft navigations also include the template state needed to render the
destination components. Inactive sibling routes do not enlarge either payload. If the
initial page needs no client state, WebUI writes:

```json
{"state":{}}
```

Projection is a payload optimization, not a secrecy boundary. Never place
credentials, private tokens, or other secrets in render state.

## Routing

The router and framework can mount HTML-only routes from compiled templates
without empty component classes. If the framework is not loaded and no authored
custom element owns the destination tag, navigation falls back to a full page
request.
