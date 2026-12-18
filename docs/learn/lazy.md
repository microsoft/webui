---
title: "Lazy template bodies"
description: "Keep dialogs, popovers, and other conditional UI out of the first page, then load their compiled templates when they are needed."
---

# Lazy template bodies

Try the [popover and dialog example](https://github.com/microsoft/webui/tree/main/examples/app/lazy-ui):
`cargo xtask dev lazy-ui`. Its `lazy-popover` and `lazy-dialog` components own
native overlays, with all interior content in an inline lazy body.

Add `lazy` to an ordinary `<if>` when its UI should stay compiled but not be
delivered until it is needed. The body can contain native HTML, multiple roots,
conditions, repeats, refs, events, and component calls. It does not become a
component: state, handlers, refs, and loop variables keep their existing owner.

```html
<!-- app-shell.html -->
<button @click="{toggleSettings()}">Settings</button>

<if condition="settingsOpen" lazy>
  <section>
    <h2>Settings</h2>
    <p>{{displayName}}</p>
  </section>
</if>
```

```typescript
toggleSettings(): void {
  this.settingsOpen = !this.settingsOpen;
}
```

That is the whole API. The build compiles each lazy body into a static,
content-addressed **template pack**, and the page only references it. When the
condition becomes true, the framework fetches the pack and the scripts of the
components the body introduces, if they are not loaded yet, registers its
templates, and renders the body. You write no server endpoint, region id, or
loader code.

This is different from `w-hydrate="lazy"` and `w-render="lazy"`, which postpone
work on already server-rendered components. `<if lazy>` omits an inactive body's
markup and templates from the initial document.

Paired component CSS used only inside an inactive lazy body is deferred too,
including global Light DOM CSS and bundled styles. An initially active body
still receives its styles from SSR without JavaScript. Browser activation
installs the body's styles before showing its content. Styles shared with eager
consumers remain eager and are reused rather than installed again.

Light DOM CSS remains global within its containing Document or ShadowRoot.
New lazy styles join that tree after its already-installed styles, preserving
source order within the lazy body; closing the body does not remove its CSS.
Do not rely on an inactive body's styles to style unrelated eager content.

## Choose when the template loads

The optional value of `lazy` sets when the pack is fetched ahead of use.
Prefetching only fetches and registers templates and loads the region's
component scripts; it never renders or requests application state.

| Declaration | Fetches the pack | Use for |
| --- | --- | --- |
| `lazy`, `lazy=""`, or `lazy="demand"` | Only when the full condition becomes true, or when code calls `$prefetch()` | Pay-for-play previews, dialogs, and nested regions |
| `lazy="intent"` | When a pointer moves over, focus enters, or a touch starts anywhere inside the owning component | Deliberate owner-wide warming |
| `lazy="idle"` | When the browser is idle after the page loads | UI that is likely to be used soon |
| `lazy="eager"` | Right after startup hydration | UI that is needed almost immediately |

Prefetching limits competition with the page's startup work:

- Eager and idle prefetches use low fetch priority. Intent and `$prefetch()` use
  low priority until the window `load` event and high priority after it. Opening
  a region always uses high priority.
- Component scripts load through your bundler's `import()`, which takes no
  priority hint, and browsers raise stylesheet preloads to high priority. So a
  prefetch before the window `load` event fetches only the pack and starts the
  region's stylesheets and scripts once the page has loaded. Opening a region
  loads everything immediately.
- While the browser prerenders the page (`document.prerendering`), nothing is
  prefetched; prefetching starts when the page is shown. Opening a region never
  waits.
- Idle and eager prefetch are skipped when the user has enabled data saving.

For explicit `lazy="intent"`, focus that is already inside the owner when the page starts, such as an
`autofocus` search box whose owner holds its suggestions, also prefetches the
owner's regions, but only once the page has loaded and is idle. Initial focus
is not treated as an immediate gesture. A pointer, focus, or touch event inside
the owner before then prefetches at once, and opening a region bypasses these
speculative delays.

Bare `lazy` is activation-only: hovering unrelated controls does not warm it.
The body waits for its pack when the condition becomes true unless the pack is
already available. A cold fetch adds a network round trip; loading from the
HTTP cache can still add asynchronous work. Prefetch ahead of use when that
first-open delay is unacceptable.

## Prefetch from code

`$prefetch()` starts loading a component's lazy regions before they open. It
returns immediately and never renders anything. Without an argument it covers
every lazy region in the component's template, including `demand` regions. With
a state path it covers only the regions whose condition reads that path or a
path below it, so `$prefetch('settings')` also covers `settings.open`.

Intent covers the whole owning component. When one large owner, such as a grid
of tiles, holds several regions, hovering anywhere in it would fetch all of them.
Scope the prefetch to the control that opens each region instead:

```html
<button @click="{openSettings()}"
  @pointerenter="{$prefetch('settingsOpen')}"
  @focus="{$prefetch('settingsOpen')}">Settings</button>

<if condition="settingsOpen" lazy>
  <settings-panel></settings-panel>
</if>
```

Call it from code to load UI after your own milestone, such as when the page's
primary content is ready:

```typescript
onPrimaryContentReady(): void {
  this.$prefetch('settingsOpen');
}
```

Prefetch failures are silent. Opening the region surfaces the failure (retrying
transient failures, while terminal failures such as HTTP `404`/`410`, pack
mismatches, or rejected native `import()` calls are reported without
refetching).

### Steerable low-memory prefetch (`prefetchLazy`)

Warming many large lazy views ahead of time with `$prefetch()` or `lazy="idle"`
evaluates their JavaScript modules and registers `TemplateMeta` objects on the
V8 heap immediately. To warm network and disk caches without growing idle V8
heap, import `prefetchLazy` from `@microsoft/webui-framework/lazy-prefetch.js`:

```typescript
import { prefetchLazy } from '@microsoft/webui-framework/lazy-prefetch.js';

const abort = new AbortController();
await prefetchLazy(this, {
  path: 'activeTab',
  mode: 'assets-only',
  concurrency: 2,
  signal: abort.signal,
});
```

- `target`: a host `Element`, an owner tag name (`'app-shell'`), a region ID
  (`'app-shell::lazy:@0'`), or an array of targets.
- `mode`:
  - `'assets-only'` (default): low-priority `fetch()` warms HTTP/disk cache for
    the `.json` pack (and any shared pack chunks), Link CSS stylesheets, and
    manifest-resolved JS module chunks without parsing `TemplateMeta` or
    executing custom-element modules.
  - `'compile'`: `'assets-only'` plus `<link rel="modulepreload">` for JS chunks.
  - `'ready'`: full template registration and dynamic `import()` evaluation.
- `concurrency`: positive integer limit on concurrent region prefetch tasks
  (default `2`); each started task warms that region's pack, stylesheets, and
  module chunks, and new task starts yield while an in-flight lazy activation
  render task is pending.
- `signal` / `ignoreSaveData`: cancel queued or in-flight work via `AbortSignal`
  (in `'ready'` mode, aborting rejects the returned promise while shared runtime
  installs finish cleanly) and optionally bypass `navigator.connection.saveData`
  on explicit user intent.

## Set up the runtime

`webui build` writes `lazy.webui.js` next to its other generated modules (the
`--modules-out` directory, which defaults to `--out`). Import it once before
starting the renderer:

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import '../dist/lazy.webui.js';
import './app-shell.js';

startRuntime();
```

The generated module imports the optional lazy runtime and registers one
dynamic `import()` per component tag, shared across regions. Registration does
not invoke those imports or fetch packs. Explicit preload declarations can
start loading after registration; bare `lazy` waits for activation.

Your bundler compiles those imports like any other, so it controls chunk groups,
public paths, fingerprints, and manifests. Enable its code splitting when you
want separate chunks. A dynamic import alone does not force your bundler to
split. Avoid static imports of lazy-only behavior unless you deliberately want
it in startup JavaScript.

At build time, WebUI checks eager modules (entry scripts, eager components, and
their transitive static value imports) for leftover static imports of
components that only `<if lazy>` regions use, and emits a
`lazy-static-import-defeat` warning naming the lazy region, component, and
offending importer location. TypeScript `import type` / `export type`, dynamic
`import()`, same-region lazy children, and shared components that also appear
eagerly in entry or `<route>` templates do not trigger this warning. The
warning is also emitted in `webui build --format json` and returned in Node
`build()` / `prepareBuild().finish()` warnings.

For multi-route apps using Vite, Rollup, or Rolldown, pass WebUI's derived
`chunkGroups` (from `prepareBuild().chunkGroups`, `build().chunkGroups`, or
`webui build --metafile`) to `createManualChunks()` or `createAdvancedChunks()`
from `@microsoft/webui/chunks.js` (or `@microsoft/webui/build.js`) to coalesce
co-loaded route and lazy-pack components without crossing `<if lazy>`
boundaries. See
[Route and lazy-pack chunk grouping](../build/integrations/node#route-and-lazy-pack-chunk-grouping).

A region loads its pack and its components' scripts in parallel, and renders its body
only after both have arrived, so the custom elements are defined before they
are inserted. In development builds the runtime also warns when a component that
only lazy regions use is already defined at startup, which means a static import
pulled it into your startup bundle, and when a region's components have no loader.

A component's script is the `.ts` or `.js` file next to its `.html`. For a
component whose module lives elsewhere, such as in a package without sibling
scripts, map the tag to a specifier with `--component-module tag=specifier` (or
`componentModules` in `build()`). The build warns about a scripted component
that a region introduces without a known module.

[State projection](../build/hydration#build-time-state-projection) is automatic
with the WebUI plugin. If browser code imports generated modules, use
[Node `prepareBuild()`](../build/integrations/node#single-compilation-builds)
or [Rust `prepare_build()`](../build/integrations/rust#build) to compile once.
Publish the modules, bundle the client, and finalize the retained compilation.
Pass a manifest only if you are supplying optional bundle proof.

### Pages and isolated hover previews

The condition keeps the ordinary expression language:

```html
<a href="/help" @pointerenter="{showHelp()}" @pointerleave="{hideHelp()}">Help</a>
<if condition="help == 'hello'" lazy>
  <help-panel></help-panel>
</if>
```

Set `help` to `'hello'` in `showHelp()` and clear it in `hideHelp()`. Only that
active body's missing templates, component modules, and styles load. Closed
sibling and nested lazy bodies stay closed and unfetched. Put `lazy="idle"` on
a particular declaration to warm that body independently, without rendering it.
Alternatively, `@pointerenter="{$prefetch('help')}"` warms without changing state.
The argument is a dependency **path**, not a full expression: it can warm
several regions whose conditions read `help`, even when only one comparison
would currently be true.

An inline lazy body does not split its owner's JavaScript. Put heavy behavior
in an independently imported component such as `help-panel`; methods on the
page owner arrive with that owner. Your route can dynamically import its own
page module without importing other page modules.

A true multi-page app can use a separate entry/build for each document. In a
single build with dynamically imported routes, the generated installer registers
small region/tag maps and import callbacks for the whole compiled graph at
startup. Those records are not downloaded/evaluated behavior modules, but they
are not zero startup bytes or memory. Importing the installer does not itself
activate any route or lazy body. There is no additional loader-manifest fetch.

`--component-module tag=specifier` can point the generated import at an
application facade that declares one or several tags. Explicit relative
specifiers resolve from `--modules-out`, not from the source template. Bare
package specifiers and bundler aliases remain your bundler's responsibility.
This changes behavior-code wiring only: the compiler still owns template-pack
contents, nested boundaries, and CSS ownership. There is no second dependency
list for the application to maintain. There is no supported custom-loader
registration API. Keep generated files in your bundler pipeline, not on a CDN
as already-built entries, and inspect **all** emitted chunks. Bundlers can merge
shared/eager dependencies, and Light-DOM global styles keep their normal global
ownership; lazy cannot make an already-eager dependency private to a preview.

Pages without lazy regions do not need any of this and pay nothing for the
feature: the rendering core contains no lazy code. The import also adds
`$prefetch()` to your components; the build writes
`lazy.webui.d.ts` beside the module, so
TypeScript sees the element methods without `allowJs`.
Activating a lazy region without the import throws an error that names it.

## Data

Lazy regions never fetch application state. Load data the way you normally do
and assign it to the component. If you set the condition before awaiting your
request, the body's pack downloads at the same time.

## Dialogs, popovers, and focus

Setting the condition is enough to show the body. Await `this.$whenRendered()` only
when code needs the body's DOM right away. The common case is a native dialog:
`showModal()` moves focus into the dialog immediately, so the body must exist
before you call it.

```html
<dialog w-ref="{settingsDialog}" @close="{closeSettings()}">
  <if condition="settingsOpen" lazy>
    <h2>Settings</h2>
    <input autofocus value="{{displayName}}">
  </if>
</dialog>
```

```typescript
async openSettings(): Promise<void> {
  this.settingsOpen = true;
  await this.$whenRendered();
  this.settingsDialog.showModal();
}

closeSettings(): void {
  this.settingsOpen = false;
}
```

`$whenRendered()` is strictly a render-completion observer: it waits for
in-flight rendering, activated lazy regions, and affected WebUI descendants,
and rejects if an in-flight pack or script load fails. Calling `$whenRendered()`
again never retries failed regions or starts network or script work. If the
condition turns false before the pack arrives, the body is not rendered.
Closing a region also cancels its pending activation: a later failure does not
raise `lazyerror` for that activation. Opening it again can retry a transient
failure.

Where `AbortSignal.timeout` is supported, a lazy pack fetch times out after
10 seconds. This deadline does not bound component script imports or
stylesheet readiness; stylesheet waits have no deadline.

Refs inside a lazy body are valid while that view exists. Removing it clears
refs that still point to its nodes, so the owner does not keep a detached UI tree
alive. Deferring an inline body does not split its owner's JavaScript.

## Handle failures

When a region cannot open because its pack or a component script failed to
load, the owning component dispatches a cancelable `lazyerror` event, and when
a closed region mounts (including when already prefetched) it dispatches
`lazyload`. Both bubble and cross
shadow roots with typed `CustomEvent` details:

- `lazyerror`: `{ region, url, error, transient }` (`transient` is `true` for
  retryable HTTP `5xx` / timeout / network errors and `false` for terminal
  failures). Cancel it (`event.preventDefault()`) to handle the failure yourself
  and show retry UI; otherwise `detail.error` is passed to `reportError()`.
- `lazyload`: `{ region, url, recovered }` (`recovered` is `true` when the
  region succeeded after a prior transient `lazyerror` on the same slot).

```typescript
constructor() {
  super();
  this.addEventListener('lazyerror', event => {
    event.preventDefault();
    telemetry.log('settings-unavailable', event.detail.region, event.detail.transient);
    if (!event.detail.transient) this.settingsOpen = false;
  });
}
```

Retries are explicit: reset the condition to `false` and set it to `true` again
to retry a transient failure (such as HTTP `503`, a timeout, or an offline
network error). Awaiting `$whenRendered()` never retries failed regions.

Terminal failures - HTTP `404` or `410` pack responses, pack mismatches, missing
script declarations, and native ES module `import()` fetch/parse failures - are
not retried and are reported at most once per owner through `lazyerror` (and at
most once globally through `reportError()` when uncanceled). If a lazy component
module throws an ordinary evaluation error, the first failure stays retryable so
an explicit reactivation invokes the loader once more (the browser does not
refetch or re-evaluate a failed native module); receiving the identical cached
error promotes the failure to terminal without re-reporting and stops further
loader calls.
Recovery from a terminal failure (such as stale assets after a deploy or a
cached module failure) requires a page reload or an application-owned recovery
policy.

## Initial server rendering

The condition still controls SSR:

| Initial condition | Result |
| --- | --- |
| False | No body markup or body template is sent. The owner's template references the pack by its path. |
| True | The body renders with the initial state, its templates are inline, and the browser hydrates that DOM without fetching the pack. The scripts of the components it introduces load during hydration. |

Components used elsewhere on the page are not removed from it merely because one
use is lazy; when a pack also contains them, the runtime skips templates the page
already holds. State projection is not a secrecy boundary.

A native dialog's content can be server-rendered, but modal top-layer placement
and focus still use the browser's `showModal()` API.

## Styles

A region's styles follow the same `--dom` and `--css` rules as the rest of the
application, and its pack carries them like a route partial does:

- `--dom` decides which CSS tree owns a component's styles. A Light DOM
  component's styles join the tree that contains it once, however many instances
  render. Every Shadow DOM instance is its own tree, so the styles are installed
  into each shadow root. Styles used only inside a closed lazy region are
  deferred with that region, including Light DOM styles when CSS is bundled.
  Styles also needed by eager content stay eager and are reused. An initially
  open region includes its styles in SSR, without requiring JavaScript.
  Newly needed styles append after styles already installed in the containing
  tree, in the region's source order, and remain installed after it closes.
- `--css` decides the form. In `style` and `module` builds the pack carries the
  CSS text. In `link` builds the pack names the stylesheet files, and the
  template that holds the region's condition lists the same paths, so the
  browser requests them in parallel with the pack, at the same priority.
  Application-code request ordering still depends on your bundler and loaders;
  WebUI does not flatten their JavaScript or CSS import graph.
  Prefetching warms the resources without rendering the region. Activation
  installs its styles and waits for external stylesheets or CSS modules to be
  ready before inserting its content; already-installed styles are reused.

## Memory

Once a region whose pack was loaded has been shown and no instance of it is
rendered anymore, the framework releases its body template at the next idle
period and clears its inventory bit. Regions that were only prefetched stay
loaded until they are first shown, and idle or eager prefetch does not load a
released region again. If a released region opens again before the browser
reclaims its template, it is reused without a request; otherwise its pack is
fetched again, normally from the HTTP cache. Component templates delivered by a
pack stay registered like other templates; use `collectTemplates()` from
`@microsoft/webui-framework/template-cache.js` to release those.
Template collection does not unload JavaScript modules or undefine custom
elements. Their code remains in the browser's module registry for the page's
lifetime.

## Build and host packs

`webui build` writes packs to `<out>/_webui/packs/<owner>.<hash>.json` (plus
content-addressed `<out>/_webui/packs/shared.<hash>.json` chunks when sibling
lazy regions share component payloads, and co-imported `lazy.<owner>.webui.js`
sidecars when a lazy-only component owns nested lazy regions), and
`webui serve` serves them during development. Serve them as static files
beside the page:

- File names change whenever their content changes, so serve them with long-lived
  immutable caching, such as `Cache-Control: public, max-age=31536000, immutable`.
- Keep the previous build's packs available during a deployment window, as you
  would JavaScript chunks; a page always requests the packs of its own build.
- Pack paths are relative to the asset base, which maps to the build output and
  defaults to the document's base URL. Pass `--asset-base https://cdn.example.com/app/`
  (or `assetBase` in `build()`) to publish the output elsewhere, or set
  `$webui.assetBase` in the render state when the base is only known per
  request. Cross-origin packs need CORS. Document responses also carry the base
  in `<meta name="webui-asset-base">`, so the first lines of your entry can point
  your bundler's runtime public path at the same host before `startRuntime()`.
  That steers chunks your bundler's runtime loads; with native ES module output,
  chunks load relative to the entry script, so serve the entry from the same
  base.

Packs contain only compiled templates, styles, and
inventory data. Hosts render pages with the usual APIs; there is no lazy-specific
host API. When you build programmatically, publish the returned pack files and
write the returned loader module where your bundler imports it:
`lazyPackFiles` and `lazyScriptsModule` from [Node](../build/integrations/node)
`build()`, `lazy_pack_files` and `lazy_scripts_module` from the
[Rust](../build/integrations/rust) `build()` (or call `webui::write_lazy_packs`),
and the same fields from `buildApp()` in the [WASM](../build/integrations/wasm)
build. Write its `declaration` beside it as well. Each pack entry also names its region, owner, trigger, size, the
component scripts it loads, and, in link builds, its stylesheets. `--metafile`
writes that report as `lazyPacks`, with brotli-compressed sizes, so your
deployment can upload and precache everything a region loads, for example in a
service worker, and CI can budget each region.

Packs carry conditions as data, not scripts. Compiled template HTML still uses
the private `webui` policy; allow that policy name when you enforce Trusted Types.

Build with the WebUI plugin and matching compiler and runtime versions.

## Lazy regions and component assets

Use a lazy region for on-demand UI that a template owns: its body keeps the
owner's state, bindings, events, and refs, and its templates are freed after it
closes. Use [component assets](./interactivity#loading-static-component-assets)
for UI that application code creates outside templates with `create()`.
Component assets cannot contain lazy regions.

## Designing lazy boundaries

### 1. Use coarse-grained boundaries and consolidate siblings

Place **one** `<if lazy>` around an entire secondary section, dialog host,
drawer, or popover rather than micro-splitting small elements. Tiny fragments
(`< 1-2 KiB` gzipped), individual `<svg>` icons, short error `<p>` tags, empty
states, loading skeletons, or individual sibling notice bars cost more in pack
metadata, manifest overhead, and async fetch round-trips than inlining them in
the owning template.

When a shell owns several sibling notice bars or modal hosts, consolidate them
behind a single coarse `<if lazy>` wrapper with ordinary non-lazy inner `<if>`
branches:

```html
<!-- DO: one lazy pack for the whole notice/modal host, ordinary <if> inside -->
<if condition="showOfflineBanner || showUpdateBanner || showQuotaBanner" lazy>
  <if condition="showOfflineBanner"><offline-notice></offline-notice></if>
  <if condition="showUpdateBanner"><update-notice></update-notice></if>
  <if condition="showQuotaBanner"><quota-notice></quota-notice></if>
</if>
```

Keep consolidated compound conditions within WebUI's `<if>` limit of **at most
5 logical operators** (at most 6 operands, using one logical operator (`&&` or
`||`) - never mixing `&&` and `||` or using parentheses). Exceeding 5 logical
operators emits the `unsupported-condition-operators` warning and fails
codegen/render. When consolidating more than 6 sibling branches, expose a single
derived boolean (such as `hasNotice` or `hasActiveDialog`) on the
state/component:

```html
<!-- DO: use a single derived boolean when consolidating more than 6 branches -->
<if condition="hasActiveDialog" lazy>
  <if condition="activeDialog == 'share'"><share-dialog></share-dialog></if>
  <if condition="activeDialog == 'export'"><export-dialog></export-dialog></if>
  <if condition="activeDialog == 'settings'"><settings-dialog></settings-dialog></if>
  <!-- ...additional dialog branches stay non-lazy -->
</if>
```

### 2. Avoid same-action `<if lazy>` waterfalls; nest only for heavy secondary interactions

Be deliberate about nesting `<if lazy>` inside another `<if lazy>` (either
intra-template or across components whose parent only renders inside an outer
`<if lazy>`):

- **Don't** nest `<if lazy>` when the inner branch activates on the **same
  render or click** as the outer branch - the outer pack and its component
  scripts must arrive and render before the inner condition can start fetching
  its own pack, turning a single user action into a 2-3x serial round-trip
  waterfall. Likewise, do not nest `<if lazy>` for tiny sub-UI (`< 1-2 KiB`
  gzipped, errors, spinners, or small tabs) inside an already-lazy drawer,
  dock, action card, or utility dialog; keep those branches as ordinary
  non-lazy `<if>` blocks.
- **Do** allow nested `<if lazy>` when a **distinct secondary user
  interaction** inside an already-lazy surface opens a genuinely heavy
  sub-surface - for example, opening a heavy code editor/workspace or rich
  picker from a button inside a lazy drawer or modal. Pair the secondary trigger
  with hover/focus prefetching (`@pointerenter` / `@focus`): when a separate
  child component owns the inner region, it can call its own `$prefetch(path)`
  (WebUI automatically splits nested lazy owners into co-imported
  `lazy.<owner>.webui.js` sidecars); for nested `<if lazy>` bodies in the **same
  template**, `$prefetch(path)` only scans the owner's root template and misses
  the inner condition, so call `prefetchLazy(this, { path, mode: 'ready' })`
  (or `'assets-only'` / `'compile'`) after the outer body has loaded.

### 3. Keep SSR-initial regions, skeletons, and error states inline

Never mark SSR-initially-`true` regions, default-open tabs, sign-in or landing
views, SSR-rendered notices, loading skeletons, or error/empty fallbacks `lazy`.
An initially `true` body still renders on the server, but its lazy region
metadata and deferred script wiring add startup overhead without saving initial
HTML; marking loading skeletons or error/empty states `lazy` delays immediate
feedback right when the user needs it most. Render them inline with ordinary
`<if>`.

### 4. Isolate mount-time hydration boot from intent-loaded modules

Do not unconditionally `import()` a barrel module inside `hydratedCallback()`
or `connectedCallback()` that re-exports dialogs, menus, search pickers, or
rich-card renderers. That pattern creates a large cold-mount JavaScript
waterfall on every route, even when the user never opens those features.

Keep post-hydration boot in a tiny, isolated module with zero dialog, menu, or
picker imports. Load dialogs, menus, pickers, and rich-card renderers strictly
on user intent or when matching data actually renders:

```typescript
// DO: keep mount-time boot tiny and isolated; load heavy modules on intent
protected override hydratedCallback(): void {
  // Only minimal post-hydration wiring (e.g. listeners or lightweight state)
  void import('./boot/shell-boot.js').then(({ initShellBoot }) => initShellBoot(this));
}

async openCommandPicker(): Promise<void> {
  const { openPicker } = await import('./features/command-picker.js');
  await openPicker(this);
}
```

### 5. Do not pre-register `<if lazy>`-only components in eager route preload lists

Let the generated `lazy.webui.js` loader (and co-imported
`lazy.<owner>.webui.js` sidecars) load `<if lazy>`-only component definitions
strictly on demand when their templates activate. Do not statically import
`<if lazy>`-only components from eager modules (builds report this with the
`lazy-static-import-defeat` warning) and do not list `<if lazy>`-only custom
elements in eager startup registrations or eager route preload lists - both
defeat JavaScript deferral on route navigation.

Pair user-intent triggers (such as toolbar buttons or menu triggers) with
`@pointerenter` / `@focus` `$prefetch(path)` or `prefetchLazy()` so packs and
chunks warm right before click. Whenever you remove `lazy` from a branch during
refactoring, remove its now-stale `$prefetch()` / `prefetchLazy()` calls as
well so triggers do not warm unrelated regions or leave dead code behind.

## When not to use it

The lazy runtime adds about 2.3 KB (brotli) to an application that imports it,
and each pack costs a request plus pack metadata and manifest bookkeeping.
Small fragments (`< 1-2 KiB` gzipped), SSR-visible initial content, default-open
tabs, loading skeletons, empty/error states, and UI that is used immediately
are cheaper and faster as ordinary `<if>` blocks. Lazy regions pay off at
coarse-grained boundaries when an application has large or numerous secondary
sections, dialogs, drawers, or popovers that stay closed on initial load. Their
trade-offs are measured in the
[lazy UI benchmark](https://github.com/microsoft/webui/tree/main/examples/integration/lazy-ui-bench).
