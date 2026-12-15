# WebUI Architecture

WebUI compiles HTML, CSS, and component declarations into a compact render
program. A Rust handler combines that program with request state to produce
server-rendered HTML without running application JavaScript. Browser code is
optional and hydrates only the components that need interactivity.

This is the **living architectural map** for rebuilding WebUI in another
technology. It describes responsibilities, data flow, ownership, and decisions
whose loss would change the system. Change it when those decisions change, not
for every new field, method, diagnostic, optimization, or bug fix. The exact
wire schemas, supported APIs, authoring syntax, and executable edge cases live
in the sources and references listed at the end.

## Design constraints

- **Compile once, render many times.** Discover dependencies, parse templates,
  choose component policies, and plan CSS and client state at build time. A
  request must not parse templates, analyze JavaScript, or rebuild dependency
  graphs.
- **Render without a JavaScript runtime.** The server consumes a binary
  protocol and JSON state; browser compilation and core SSR do not require a
  JavaScript runtime.
- **Preserve ordinary HTML.** SSR is useful before hydration. Components can
  be HTML-only; authored browser behavior is an opt-in island rather than an
  application-wide prerequisite.
- **Bound work and memory.** Core scanners and render traversals avoid regex
  and recursion. Consolidate static fragments and writes, borrow state where
  possible, precompute reusable indexes, and impose limits on untrusted input,
  queued work, and retained streaming state.
- **Fail explicitly.** Invalid authoring input and incompatible artifacts are
  actionable errors, not panics, empty output, or silent compatibility guesses.
  Once streamed bytes are committed, an error cannot become a different HTTP
  response.

## System shape

```text
HTML/CSS + components       optional application JS/TS
          |                            |
  discovery + parser           semantic state analysis
          |                            |
          +------ build-time proof -----+
                         |
               protocol.bin + assets
                   |             \
     JSON state -> Protocol       optional AOT JS SSR emitter (webui-codegen-js)
                       |                            |
                 Rust handler             self-contained *.ssr.mjs
                       |                            |
                       +--- HTML / route partials --+
                                       |
                      optional browser framework + router
```

The **compiler** (`webui`, `webui-discovery`, `webui-parser`,
`webui-protocol`, `webui-tokens`) owns source interpretation and the serialized
artifact. The **handler** (`webui-handler`, `webui-state`,
`webui-expressions`) owns request-scoped evaluation and output; it does not
know how to find source files. The optional **AOT JS SSR emitter**
(`webui-codegen-js`) compiles the finalized `protocol.bin` IR at build time
into a self-contained, zero-`eval` ESM renderer (`*.ssr.mjs` + `*.ssr.d.mts`)
for JavaScript and edge hosts without requiring a native runtime addon; it
preserves the protocol's build identity, CSS/style closures, state projection,
and hydration/streaming wire contract while remaining an explicit build-time
target outside runtime handler binaries. The **browser**
(`@microsoft/webui-framework` and, independently, `@microsoft/webui-delivery`)
consumes compiler output and server HTML rather than compiling templates again.
CLI, desktop, and language bindings are hosts around the same protocol and
handler.

These are separable boundaries: an application can render without a router or
browser runtime, and a host can load `protocol.bin` without shipping the
compiler. Only the selected optional browser entry points should reach an
application's JavaScript bundle.

The native compiler uses `webui-projection` to analyze original JavaScript or
TypeScript with Oxc. Browser bundling is separate and optional. A build host
can supply the resolved graph, source hashes and final output membership from
its chosen bundler to obtain an exact proof. The compiler does not resolve or
bundle that JavaScript. Handler crates and standalone native renderer hosts
do not depend on semantic analysis or bundling.

Browser resource data, rendering, and delivery are separate layers. Template
registration and style catalogs do not require a renderer or navigation
orchestrator. Buffered rendering selects its style adapter explicitly; routing
selects transport and optional navigation policies. Public API imports do not
install runtimes or construct application singletons. Applications select
renderer/style installers explicitly, start rendering after their selected
modules have loaded, and configure routing once at startup;
selected request-critical policies are ready before interaction begins.
Unselected implementations must not reach production output through either
static or dynamic imports. Application feature code can load on demand without
changing global routing policy.

Shared browser delivery remains hydration-agnostic. Navigation consumes one
request-lifetime, resource availability, build identity, and transport
contract; route reconciliation owns early commits and per-level state.
Resource-only preloading does not cache application state. A renderer adapter
registers opaque compiled payloads, reports readiness and release, and owns its
live views. Delivery does not import the WebUI element renderer or turn a
template section into a component. Lazy regions do not use delivery at all:
their templates are static build artifacts that the renderer's optional lazy
runtime fetches itself.

## Compilation and artifact ownership

### Source discovery and parsing

`webui-discovery` turns application directories, local paths, and npm packages
into component sources. Discovery plugins may interpret different layouts
(notably native WebUI and FAST), but registration, name validation, duplicate
detection, and parsing remain shared. Native filename-based discovery uses a
matching `.ts` or `.js` sibling to distinguish authored client behavior from
scriptless HTML; other plugins may supply their own ownership evidence.
Filesystem and package resolution are build-time concerns; paths from packages
must be validated before they are opened.
The shared package resolver supplies package metadata to all discovery plugins;
framework-specific indices remain plugin-owned.
Ordinary HTML discovery defaults to the package's component catalog;
explicit package metadata selects alternate roots.
Framework-declared assets remain independent of those ordinary catalog roots.
Application directories and explicit local sources retain their caller-chosen
boundaries.
Package discovery resolves an immutable inventory and source choices before
cache lookup. Published cache entries describe those choices and the bytes
actually loaded, rather than a later filesystem sample. Computed plugin results
without that input evidence are not cached.

`webui-parser` scans HTML and CSS deterministically and compiles entry pages
and reusable components into fragment records. Static HTML is coalesced; dynamic
text, attributes, conditions, loops, routes, outlets, and streaming boundaries
become typed instructions or references. `<if>`, `<for>`, `<route>`,
`<outlet>`, and `<boundary>` are compile-time directives, not browser elements.
`{{value}}` is escaped on output; `{{{value}}}` is trusted raw output. The
parser rejects invalid structure and unsupported syntax with source-located
diagnostics, rather than trying to repair arbitrary browser HTML.

A lazy `<if>` is an ordinary conditional with a delivery annotation and an
optional prefetch trigger (intent, idle, eager, or demand). Its body retains the
enclosing template's state, lexical scope, refs, and event ownership; identities
are compiler-owned. Compilation separates that body's client payload from eager
owner metadata without introducing a custom-element host. The protocol retains
both server instructions and independently deliverable client sections; private
sub-blocks travel together, while genuinely shared blocks remain reusable.

At build time each lazy region becomes an immutable, content-addressed template
pack: its client closure minus what the owner already guarantees, plus the
inventory bits that closure sets. Nested regions are separate packs. The
template containing a region's condition records the pack's path, and in link
builds the stylesheets the pack registers, so the browser can fetch them in
parallel instead of discovering them inside the pack. Packs that reference
other packs are therefore rendered in dependency order and build identity is
assigned afterwards over final metadata. Packs are static files with no
per-request rendering, state, or host API.

Packs carry template data only. The code of the components a region introduces
belongs to the application's bundler: the build emits one installer containing
compiler-owned region-to-tag dependencies and dynamic imports of component
modules the startup page does not already load. Registration starts no imports;
bare lazy activates only when its condition holds, with explicit per-declaration
idle warming and dependency-path prefetch available separately. A single build
registers its complete graph even if page behavior is dynamically imported;
independently built documents have independent graphs. Region scripts
therefore follow the bundler's splitting, public path,
fingerprinting, and manifests, while template data stays a JSON artifact the
browser can free when the region closes. WebUI never fetches or evaluates
application JavaScript itself.

Component templates may share named loop bodies without expanding them at each
callsite. Structural recursion through component templates is invalid; finite
data-driven loop reuse is supported. Lexical scopes are compiled so the
handler can evaluate a loop item's fields alongside global state without
copying the state tree. When compiling a one-shot build for the WebUI plugin
with complete up-front client class ownership, pure Light-DOM scriptless leaf
components (no authored client module, Shadow root, or work policy) may be
inlined into enclosing component templates all-or-nothing at build time within
explicit depth and growth budgets, preserving their outer host tag, non-complex
attributes, and ordered CSS style closures without shipping a standalone
custom-element host or per-instance upgrade. Split builds that defer class
ownership until after template compilation skip this inlining pass so
standalone metadata remains intact.

Framework-specific source conversion and hydration metadata belong to paired
**discovery, parser, and handler plugins**. The protocol carries opaque plugin
bytes; core rendering does not inspect a framework's element metadata.
Selecting no handler plugin yields plain SSR HTML. WebUI and FAST use the same
fragment graph but different client payloads and marker conventions.

### The binary protocol

`WebUIProtocol` is the generated protobuf build/wire model. It contains:

- A map of entry/component fragment records, with typed operations for raw
  content, bindings, attributes, conditions, loops, components, routes,
  outlets, plugin data, and boundaries.
- Per-component client-template data, effective DOM/work policy, and
  hydration/navigation state surfaces.
- Build-wide token inventory, CSS delivery policy, ordered style resources,
  optional preload hints, and other precomputed render metadata.

References connect records without copying component bodies into every use.
Routes are nested in the fragment graph, not maintained in a parallel global
route registry. Streaming boundary declarations sit inside their owner's
record; response-local occurrences are discovered only when rendering that
path. The on-disk format is protobuf, not JSON. `webui inspect` may expose JSON
for debugging, but hosts render the binary artifact. Schema evolution must
preserve or explicitly change producer/consumer compatibility; removed field
numbers are reserved. `crates/webui-protocol/proto/webui.proto` is the exact
schema, including field numbers and enum values.

At startup, the handler wraps the decoded build model in an immutable,
shareable `Protocol`. This runtime object builds indexes and caches that do
not belong on the serialized message. A host loads it once, shares it across
requests, and creates separate render contexts for state, route, nonce,
inventory, writer, and plugin instance. No render should decode or re-index
the protocol per request.

The compiler assigns an artifact identity over the complete protocol content.
Availability bits are meaningful only for that identity. A response from another
build is rejected rather than applied to a document with different resource
positions or template definitions.

### CSS and themes

The build determines each component's **effective DOM mode**. Unwrapped
components default to an open declarative Shadow root; a sole bare
`<template>` opts into Light DOM, a sole authored open
`<template shadowrootmode="open">` stays Shadow, and the build's Light
fallback applies only where no root mode was authored. Light CSS is genuine
global CSS in its containing tree, not automatically selector-scoped. A
ShadowRoot is a CSS ownership boundary.

For each Document or ShadowRoot entry, compilation records a style closure in
cascade order. Light descendants contribute to their parent's CSS tree;
Shadow descendants start a new tree. Route-specific closures follow the
selected route. Lazy bodies have separate closures; their exclusive Light CSS
does not enter the enclosing eager closure, including when bundling. Active
server bodies emit their styles before their content, and browser activation
installs their ordered closure in the containing CSS tree before mounting.
Styles shared with eager consumers remain eager and are reused. The handler
and browser install each resource once per CSS tree
from this build-time plan, not from request-time graph traversal. The CSS
delivery choice is independent of ownership: external links, inline styles,
or CSS modules with an SSR style fallback. Optional bundling may group styles
only when all consuming trees require the same adjacent rules in the same
order; it cannot change cascade semantics.

Normal browser bootstrap installs a shared style adapter alongside rendering.
Initial hydration, route responses, lazy packs, and generated component assets
publish definitions to the same Document-owned catalog and reuse the same
resource readiness and installation machinery. Delivery adapters validate and
publish resources; they do not own separate style engines. The installer remains
isolated from the renderer's binding and block algorithms.

The CSS scanner also records custom-property uses and unresolved fallback
chains. `webui-tokens` validates optional themes and resolves needed token
values at build/serve time. The protocol retains an ordered, deduplicated
token inventory for hosts, rather than making each request scan stylesheets.
Compiler-produced modulepreload hints similarly describe critical static
imports ahead of time; deferred imports must not be promoted accidentally.

### Build-time state projection

The WebUI compiler derives state directly from discovered component source and
its compiled templates. It traces the component definition and framework
decorators, including inherited properties, through a restricted set of
statically identifiable imports. This path is independent of the browser
bundler: it does not compile application JavaScript or guess final chunk
relationships. If source evidence is incomplete, the component conservatively
selects all state. Scriptless components require no JavaScript analysis.

Managed browser builds use the same semantic analyzer with stronger evidence:
the bundler's actual resolved edges and final output membership. The build
validates that proof against source and output identities before using it for
state projection and preload hints. It does not infer membership from emitted
text or run a second general-purpose resolver. The runtime only reads the
finalized protocol; it never opens proof files, source, or browser assets.

When generated client modules are bundler inputs, the build retains its
compiled templates and styles across bundling. These inputs are independent of
state projection. Finalization applies source projection or validates managed
bundle proof, then assigns the final content identity and serializes the
protocol. It does not rediscover or recompile templates.
This retained compilation is build-time ownership only, never request-time state.

Initial hydration and partial navigation have separate state surfaces.
`None` means proven empty, `Keys` means an exact set, and `All` means full
state is required. Initial state includes whole values for proven authored observable/attribute
properties. Template event arguments and template-only reads driven by reactive
state (such as dynamic `<if>`/`<for>` branches and mixed bindings) can
additionally select paths. The compiler
plans lexical reads across shared blocks without expanding each callsite, and
the handler writes the selected shape from borrowed state. Values passed to
handlers as whole objects remain whole. Partial navigation keeps its own
whole-key surface for authored state and client rendering. An event that
needs an additional root uses the same lexical read plan rather than adding
that entire value to the navigation response.
Reachability follows the active route but conservatively includes conditional
and loop branches it might render. Explicitly deferred edges are separate
delivery roots: initial delivery follows the ones active in the request's actual
scope. They do not create independent component state. Projection is a payload/performance
optimization, **not a secrecy boundary**: any browser render state may be
sent to the client. Never put secrets in it.

## Request-time rendering

`webui-handler` walks the selected fragment graph into a writer, resolving
bindings from JSON request state. Global state is available throughout; loops
introduce lexical item scopes, and component bodies receive the closest loop
item plus global state. Dotted paths and `.length` are supported; missing
simple identifiers are falsy and ordinary missing text bindings render empty.
Conditions are parsed at build time and evaluated without a JavaScript runtime.
Server and browser conditions share the same truthiness model: empty arrays
and objects are falsy, and nonempty collections are truthy. Explicit length
and field checks remain supported.
Text and attributes are escaped by default. Raw bindings and per-render
injections are **trusted HTML**; their host owns input validation/escaping.

Authoring and protocol failures carry structured, stable diagnostic codes,
source locations, and actionable help. These are plain data across Rust and
language boundaries; the CLI owns terminal coloring and JSON presentation.
Runtime input, writer, and transport failures stay distinguishable so hosts
can choose the appropriate response and log failures after output commits.

The handler writes response metadata at structural document boundaries
identified by the compiler, never by scanning rendered HTML for closing tags.
For non-streaming WebUI pages, inert `#webui-data` contains the startup route
chain, inventory, styles, templates, and appropriately projected state.
The compiler lowers client condition expressions into data-only plans carried
with template metadata. Browsers run the plans without parsing expressions or
executing response text as JavaScript. Server output is useful without these extras when no
client plugin is selected.

Build output does not depend on where it is deployed. Compiled asset
references, such as stylesheet files and lazy packs, are paths relative to one
asset base that maps to the output directory. The protocol stores an optional
default base, and a request can override it through reserved host state, so a
host that learns its CDN or build path at request time needs no rebuild. The
handler prefixes the stylesheet links it writes with the effective base and
hands the base to the browser, in the document head, where application code
can read it before any runtime starts, and in the bootstrap data. The browser
resolves runtime asset fetches against it; serialized metadata, packs, and
partial responses never embed it. The base covers WebUI's own outputs only:
application scripts and their module preload hints stay where the application
put them, and the bundler's public path, which the application may set from the
same base, decides where its code loads from.

Rendering targets a `ResponseWriter`, allowing buffered HTML or bounded,
backpressured transport writers. Writer failures and disconnects propagate;
the handler does not finish rendering into an abandoned channel. Host entry
points may render a whole document, a component fragment, a route partial,
or a host-paced streaming session from the same loaded protocol. Rust hosts
that do not require runtime protocol hot-loading may optionally compile
`protocol.bin` ahead of time via `webui-codegen-rust` in `build.rs` into
monomorphic Rust render functions that preserve identical output and
`StateSource` semantics.

Lazy regions add no server request path. Closed regions render no body and only
reference their pack; initially active regions use ordinary SSR, inline their
templates, and hydrate that DOM. In the browser, a region loads its pack, its
linked stylesheets, and its components' scripts in parallel when its condition
becomes true, its trigger fires, or its owner prefetches it, then mounts through
normal conditional rendering in the existing owner once the pack and scripts
have arrived. Speculative loading limits competition with startup by using low
fetch priority until the page has loaded and waiting while the document is
prerendering; activation bypasses those speculative delays.
Failures surface as a cancelable event on the owner. That loading lives in an
opt-in runtime that extends the renderer; the rendering core holds no lazy
logic, so pages without lazy regions ship none. State remains
application-owned. Inactive regions release their templates and inventory bits
at idle; a reopened region reuses live metadata or reloads its pack.

### Server-authoritative routing

Nested `<route>` declarations and a component's `<outlet>` define the route
tree. The server selects the active chain against the request path, preferring
more specific matches and declaration order for ties. Path parameters and an
explicit query-parameter allowlist supply route data; arbitrary query
parameters never become component attributes. Hidden sibling route
placeholders keep the original declaration order without rendering their
inactive content. An outlet inserts the matched child at the parent's chosen
location.

For soft navigation, the server returns the authoritative route chain and
projected state, filters templates against the client's component inventory,
and supplies separately tracked style resources required by the destination.
The resource delivery layer registers those resources and acknowledges inventory
only after registration/readiness succeeds. Concurrent responses merge availability;
local cache collection invalidates older inventory acknowledgements without
turning template retention into a cache of application state.
The router waits for resource readiness and reconciles
changed route levels while preserving
unchanged parents, with optional `keep-alive` route preservation retaining
mounted route DOM and local state across navigations. It may fall back to document navigation when client-side
mounting cannot complete. Partial responses can be complete JSON or an NDJSON
pair that sends chain/templates first and state later; neither is the
progressive HTML streaming protocol. Delivery registers the same compiled
template plans as SSR without interpreting them. A bounded record reader owns framing and
body cancellation; the route adapter owns positional state and commit ordering.
JSON-only navigation does not import that record reader. Cache tags, mutation invalidation,
client `static loader()` and `static action()` hooks,
pending/error components, and speculative preloading are optional router
features, not dependencies of the SSR handler.

### Optional component assets

Builds without route directives may request stand-alone component asset roots.
The compiler emits content-addressed ESM inputs for asset-owned components plus
thin stable root entries that statically import their conservative
template/style closures. Publication writes dependencies before overwriting
stable roots and preserves unchanged files. The output directory remains owned
by the application build: WebUI does not delete older generated inputs or other
files, and a developer may clear the disposable build directory when a clean
output is needed. Hosts serialize publishers targeting the same directory. CLI
and library hosts share this publication contract. Development HTTP delivery
reads dependencies from the generated input directory instead of retaining
their bytes in memory.
These files describe semantic ownership
and dependency edges, but do not choose production chunks, public paths,
caching, or delivery. The application bundler owns those decisions and may
inline, split, or share any part of the graph. The compiler's content addresses
only make generated-input publication consistent; they are not deployed asset
names. The entry bundle retains ownership of entry-reachable components. Each
CSS tree still gets the required ordered style closure, including when a Shadow
root is created later. Neither a generated module nor the handler assumes the
browser's current template inventory at build time.

Roots carry format compatibility and external prerequisites; statically imported
component payloads carry only template and style data. Registration is atomic
and splits validation by what is provable at build time.
Rules about a graph's own contents - whether two assets of one build agree on a
shared style resource or closure - are already guaranteed by the compiler, so
the generated path omits them and bundlers drop that code from the startup
bundle. Rules about the running page - a required template the entry bundle
never loaded, or a stale asset that disagrees with the live style catalog -
cannot be proven at build time and always ship. The generated path checks
external templates and live style conflicts, not compiler-proven coverage.
Applications that load assets
from an untrusted manifest opt back into the full check set.

## Browser hydration

The WebUI parser also compiles component templates into static, marker-free
client HTML plus compact binding, block, event, and state-path metadata.
The compiler precomputes per-section dependency maps (`dp`) and an interned
path-segment table (`p`) across all reactive roots, including nested
conditionals, repeats, and recursive named loops. Each hydrated or mounted
view stores a flat slot table of bound DOM targets rather than per-binding
wrapper objects or per-instance path-index maps, so structural changes do not
rebuild dependency indexes and reactive writes descend only into active child
blocks whose static map references the dirty root.
Server HTML and client metadata come from the same source. The compiler also
records static topology and text boundaries so hydration can adopt the live
DOM without materializing a second template tree. Client-template HTML remains
available and is parsed lazily when new content must be created. SSR adoption
requires matching compiler metadata; it never reconstructs missing topology
from template HTML. SSR adds
compiler-owned markers where needed to align bindings and delimit dynamic
ranges. Hydration wires those bindings to the existing DOM; it does not
reinterpret authoring syntax,
re-render the first paint, or do a document-wide search per binding.
Client-created components clone compiled static HTML and fill the recorded
slots. Raw HTML ranges retain explicit ownership for later replacement.

Native custom-element definitions retain only the identity and observer surface
needed for future instances, not complete template bodies. Optional template
collection uses compiler-derived direct dependencies: a live component's
metadata retains the ordinary descendants that its conditions and repeats can
instantiate synchronously. Cache ownership may be released without breaking
those consumers. Constructor registration, behavior modules, and CSS still
required by a live tree have distinct lifetimes and are not promised to unload
when a template cache is cleared.

`WebUIElement` is the authored behavior layer. Compiler-owned scriptless hosts
need no application module and can stay dormant until state or client creation
requires activation. Component work policies may defer SSR hydration to
visibility or interaction and may independently let the browser defer
offscreen rendering. The HTML remains present. A parent must hydrate before
ordinary descendants can mutate its SSR markers; successful first activation
calls the authored hydration lifecycle once. Optional coordinators are loaded
only when the application imports their entry points.

Authored property state is separate from its effects. Construction may store
values, but property callbacks wait for connection and this component's own
DOM and refs. Live callbacks remain synchronous, while template updates
coalesce independently. Disconnect pauses authored effects without losing the
state needed to reconcile on reconnect.

Event bindings attach directly to their bound elements rather than delegating
through a global or per-block root listener, preserving native `currentTarget`,
`stopPropagation()`, and non-bubbling events. Each binding uses a shared
`EventListenerObject` dispatch function without per-binding closures, tracks
listeners in an exact-capacity array per template block, and removes every
owned listener deterministically on block teardown or component disconnect.
Root host listeners on an open Shadow root provide an opt-in single-listener
path for bubbling, composed events across large repeated lists.

One browser render scheduler owns the queue of ready component updates and
drains their synchronous consequences in the same microtask. Resource-gated
mounts retain explicit pending work without blocking unrelated ready updates.
Completion observes this scheduler's work rather than maintaining a second
index of queued updates; ordinary scheduling creates no per-component
microtask closures or completion promises. Requested observation owns its
transient indexes and callbacks; idle observation machinery is weakly cached,
separately from pending ready and resource-gated work.

Applications can observe completion of a finite, scoped batch of browser
render work and its affected descendants through one author-facing completion
operation, without choosing synchronous child flush order. This boundary
follows rendered ownership and includes started
DOM-gated mount continuations, but does not force deferred hydration, wait for
unrelated future work, or imply paint. Failed or readiness-blocked affected
work cannot be reported as successful completion. Interaction policy, including
focus recovery, remains owned by the application. Component teardown abandons
its pending completion observations without success or failure by default, so
obsolete async effects do not resume on a later connection; callers that must
always run cleanup or return a result can pass a guarded post-render callback
that executes only while the same connection remains active and otherwise
settles without running. Genuine rendering failures remain distinguishable
from this lifecycle cancellation.

The framework treats compiled HTML and metadata as trusted output of its own
compiler, not as arbitrary user HTML. Trusted Types support protects compiler
sinks when available; it is not a sanitizer for triple-brace values or a
substitute for a host's CSP and escaping policy. SSR markup, markers, and
metadata must be produced by compatible compiler/handler versions.

## Progressive Streaming Hydration

Progressive HTML streaming is an explicit response mode, separate from ordinary
rendering and JSON/NDJSON navigation. Authors place `<boundary>` around
independently paced content in an entry or reusable component, with an optional
direct `<fallback>` child for deferred placeholder markup. A declaration can be
reached through the selected route or condition, but boundaries cannot nest or
execute inside a repeat. A repeat *inside* one boundary is allowed. Multiple
simultaneous occurrences of one declaration require stable keys. The compiler
rejects placements the HTML parser would move, foreign namespaces (`<svg>`,
`<math>`), boundaries crossing an incomplete hydration scope, and out-of-order
deferral declarations (`<fallback>` or `defer`) placed inside a ShadowRoot or
enclosing component template.

The host drives one response session with hybrid in-order and out-of-order
control using the same verbs: `start` writes up to the next occurrence;
`resume` / `resume_current` writes and flushes only that occurrence; `advance`
writes following parent/tail bytes after a committed occurrence, **or defers a
pending Document-HTML occurrence** by emitting a Declarative Partial Updates
placeholder (`<?marker name="wb{id}">` or `<?start name="wb{id}">...<?end>`)
and parking only its compact continuation frame and lexical scope while
flushing the rest of the shell to `body_end`. Once the shell reaches
`body_end`, deferred occurrences can be resolved in any completion order via
`resume` / `resume_current`, emitting `<template for="wb{id}">...</template>`
patches at the tail of `<body>` with preload links hoisted ahead of each
`<template for>` (and scriptless pure-HTML boundaries omitting JSON and
sentinel scaffolding). An updatable occurrence (in-order or out-of-order) can
receive state-only `update` records while the response remains open. A session
retains a bounded projection of parent state rather than cloning the entire
state tree on every resume. Calls out of order fail before writing. After a
transport failure the committed prefix cannot be rewound.

Records are ordered by wire arrival and response-local. Each checkpoint brings
the additive template, style, inventory, route, and state information needed to
activate its range after earlier records; the response ends with exactly one
terminal. Generated component spans let a completed child hydrate before an
unfinished parent without opening an arbitrary descendant through the normal
parent barrier. The browser coordinator tracks committed boundary IDs in a
fixed-size bitset so out-of-order boundaries commit safely with O(1) duplicate
rejection, hydrates parent-first within each eligible range, and retains roots
only when updates are allowed. Browsers with native `<template for>`
(`HTMLTemplateElement.prototype.htmlFor`, Chrome/Edge 150+) patch natively in
the HTML parser with zero JS DOM swapping; browsers without it lazily load a
compact automatic fallback that swaps `<template for="wb...">` patches into
their bogus-comment markers and attaches Declarative Shadow DOM before
hydration. Updates use the same reactive state path; they never replace markup
or run hydration again. Malformed, stale, truncated, or over-budget streams
fail closed and release their scaffolding.

The coordinator is an explicit application import
(`@microsoft/webui-framework/streaming-runtime.js`), not globally injected into
framework modules. A stream-aware host owns pacing, flushing, backpressure,
and cancellation. Rust can write directly through a flush-capable writer;
language bindings return independently writable byte segments. Normal
non-streaming output does not acquire streaming markers or state.

## Host surfaces and deployment

| Surface | Responsibility |
| --- | --- |
| `webui` Rust library and CLI | Build/inspect protocols, render requests, serve template previews, and supervise native application builds and hosts. |
| `@microsoft/webui` | Runtime-only Node API for protocol loading, rendering, streaming, and inspection. The explicit `@microsoft/webui/build.js` entry owns template compilation and external projection proof. Browser framework and router are separate packages. |
| C FFI, .NET, Go, Dart, Python, WASM | Load a protocol once and expose rendering through host-native ownership and errors. Binding-specific APIs expose partial, token, and streaming operations where supported. WASM can also build protocols when its parser feature is selected. |
| `webui-press` | Convert Markdown/site templates to WebUI page inputs, resolve nested site regions and theme-family styles at build time, and share a validated client projection across page builds. |
| `webui-desktop` | Run a compiled artifact through a native webview and Rust host, or opt into a native window for an existing loopback HTTP host without rendering its artifact again. |

FFI uses opaque handles and explicit ownership; .NET wraps those lifetimes in
safe handles, Python uses a direct PyO3 binding, and Node uses separate runtime
and compiler native addons distributed in one npm package. Each Node API loads
only its own addon; root imports never reach compiler code. The runtime binding
depends on the handler, not the compiler. The compiler may reuse handler
functionality internally, but only serialized protocol bytes cross from build
to runtime; native handles stay within their owning addon.
The Go module wraps the C ABI with shared, explicitly closed ownership:
concurrent renders borrow an immutable loaded protocol, closure waits for
active calls, thread-local errors are copied on their calling OS thread, and
returned HTML belongs to Go. The module does not compile templates, acquire
native libraries, or own an HTTP server.
The Dart package wraps the C ABI through `@Native` external bindings with
single-isolate handle ownership, deterministic `close()`, and finalizer backup:
an offline Native Assets build hook verifies the standalone SDK metadata and
hashes at build time and bundles the prebuilt shared library without a host C
compiler. Like Go, the package does not compile templates, download native
libraries, or own an HTTP server.
Owned streaming sessions are single-driver even when loaded protocols are
shared across concurrent requests. Host bindings must preserve the same
render and state semantics without silently falling back to a different
engine.

Press and desktop are opt-in native command sidecars. The Rust CLI discovers
their installed binaries, verifies compatible versions, and launches them
directly rather than loading their dependencies into the core CLI. Package
installation can use Node, but command dispatch has no JavaScript wrapper.
Application initialization is also owned by the Rust CLI. It emits ordinary
editable source files from embedded templates without requiring a network or
host toolchain. Native frontend tooling is the default for Rust, C, C++,
.NET, Go, Node, and Bun server adapters; an explicit Node frontend preserves
package-managed build orchestration. Native Rust/Go/C/C++/.NET roots have
only their host manifests, application sources, and frontend configuration.
Node/Bun still need runtime packages and server code. Dependency restoration
and agent-skill installation are separate, explicit onboarding steps.

One application supervisor owns the project writer lock, matching frontend
and protocol generation, host build, promotion, and host lifetime. It stages
assets and protocol together, builds the host before promotion, and records
the executable and protocol identities. Start validates those identities
without compiling or restoring dependencies. Development consumes bounded
native filesystem events, coalesces edits, drains the previous host before
rebuilding, and waits for another edit after failure rather than serving an
old generation as a successful rebuild. Direct host builds consume prepared
frontend artifacts rather than importing a compiler into the running host.

The supervisor gates child execution inside an owned process group or Windows
Job before work begins. Graceful control travels over a private stdin channel;
hosts stop admission and drain requests before releasing renderer resources.
Bounded confirmation and containment handle children that fail to stop.
This lifecycle belongs to application tooling and host adapters, not the
render engine.

The CLI embeds canonical first-party framework TypeScript and offline reference
data at build/release time. It materializes release-owned resources in the
project cache and maps framework exports to those sources for both bundling
and native type checking. Cargo consumers receive staged resources, not an
npm-fetching build script. Native TypeScript checking uses a separately
validated, release-matched toolchain archive with an independently pinned
checker version; there is no ambient compiler discovery or implicit download.
Generated production hosts load compiled artifacts rather than retaining
the scaffolder or compiling templates at request time.
Native C ABI SDKs are language-neutral standalone release archives, separate
from both browser toolchains and npm packages. Release staging owns their
version, target identity, and integrity inventory. Platform libraries must remain relocatable rather than
retaining build-machine paths. Go source modules and the Dart subdirectory package are distributed
independently of those libraries with a matching release identity: Go uses
subdirectory module tags, while Dart consumers pin the `dart` subdirectory via
Pub `git:` dependencies and bundle the verified dynamic library through Native
Assets build hooks. Neither Go, Dart, nor deployed native renderers require npm.
Press's optional browser appearance layer owns document preferences and native
theme transitions, independently of control presentation. Pre-paint restoration
uses a build-generated, shared same-origin script loaded before stylesheet
links, not a per-response inline script. It and interactive controls consume the same
build-validated family metadata; token maps remain compiled CSS, not browser
application state. Header integrations participate in normal component discovery
and hydration rather than modifying the generated shell after rendering.
Desktop browser IPC assets are compiled from their TypeScript source into
build output, not retained as generated source files. Release staging includes
those compiled bytes in the Rust crate archive, so downstream Cargo builds
remain self-contained and do not require a JavaScript toolchain.

### Desktop boundary

The desktop shell uses WebView2 on Windows, WKWebView on macOS, and
WebKitGTK on Linux. Native frame presentation is independent of browser
readiness. Windows can expose a prepared overlay frame before native caption
and browser initialization, but its client geometry must remain stable while
caption ownership transfers to the selected native frame backend. Standard
overlay captions may use DWM directly; extended native caption styles retain
the Windows App SDK. The browser's drawing and input surface must not cover
the native caption controls, while the document retains its full client
viewport and matching safe-area information. Startup close keeps the
native handle alive for outstanding callbacks without showing the frame again.
Application navigation starts only after its native guards, resource handlers,
and pre-document bridges are installed. For source and immutable bundle inputs, a frame owns
the compiled protocol, window, state providers, assets, and capabilities;
both inputs feed the same custom-protocol request dispatcher. Rust providers
can supply route state and application API responses, so browser routing uses
the same authoritative protocol as server deployments. An opt-in local-server
frame instead owns native window/event state and navigates directly to the
trusted host's already-bound exact loopback HTTP origin. It does not compile,
load a second protocol, render, or proxy that server's responses. The host
retains listener ownership and authenticates any attached process; loopback
syntax alone is not authentication. A separate, weak frame lifetime is revoked
by the verified host owner before releasing its listener/connection; native
navigation and pre-script document checks reject that lifetime while the UI
closes asynchronously. Failure to schedule native close is surfaced for
deliberate retry; revocation alone cannot guarantee window destruction.
An owned host keeps its bound listener through window
closure, since admission revocation alone cannot retract already-issued
HTTP requests. Attached-owner loss does not terminate that daemon, but cannot
prevent a daemon from releasing its port before observation. Exact origin and
host revocation cannot authenticate a replacement at that address; privileged
document admission requires a separately verified process/generation identity
or live authenticated channel.
This first native mode admits only same-origin top-level document navigation;
popups and subframe document commits are denied by default. A Mac or Windows
host may grant an exact local preview origin for unprivileged subframe loads
without promoting it to main-document or native authority. Browser-created
`about:blank` children may also exist. WebKitGTK cannot identify a navigation's
target frame before requesting it, so a denied subframe request may still reach
the HTTP server. On macOS and Windows, a custom titlebar may expose bounded
window controls only to the current main document of the verified, live
local-server origin; native titlebars and separately sandboxed preview
subframes receive none. An inherited-origin child able to script its parent
shares the parent's browser authority and is not a boundary for untrusted
content.
This is independent of native application IPC, which requires a separately
proven owned listener and current main document. On Linux, a top-frame-only
isolated content world mediates the
native data lane because WebKitGTK callbacks do not identify the sending
frame; this grants no authority to preview subframes.
OS adapters own native lifecycle and FFI. npm distributes desktop
binaries only through an explicit desktop support install, keeping webview
dependencies out of the default CLI.
Native browser data belongs to the application, not a viewer or preview
window. Mac local-server frames default to an ephemeral WebKit store even
with an app ID; an explicit persistent request must prove that the running
packaged `.app` owns the exact bundle identity before using WebKit's
app-wide default store. A missing or mismatched identity fails before any
webview opens. Windows retains its existing app-ID-owned WebView2 profile
selection; unsupported platforms do not silently claim persistence.
An opt-in macOS or Windows local-server host may retain one bounded, native
PNG of its visible webview viewport per window/document epoch. Windows uses
the owning WebView2 STA and a bounded writable COM stream; Mac uses WKWebView.
The intended content
boundary is the current web view, not OS windows or a scroll document; hosts
must establish allowed preview-frame readiness independently. The tested
platform evidence and limits live in `specs/desktop-capture.md`. Navigation
and native teardown invalidate the resource. Neither capture nor chunk reads
create ambient renderer authority; generated application IPC access remains
an explicit, separately budgeted host choice.
Only a trusted macOS host may separately ask AppKit to write that still-live
PNG to the clipboard. Its native acknowledgement is an awaitable operation,
not authority to open an external URL or a renderer grant; the host owns any
later, independently validated browser-opening decision.
An explicitly opted-in macOS local-server frame may accept bounded incoming
custom-scheme URLs from AppKit into a single-window Rust host callback. This
OS-to-host path is distinct from browser navigation, application IPC, and
outgoing trusted-host OS openers; it grants no renderer authority. The app
owns OS scheme association and any launch/second-instance delivery policy.

Optional application IPC is distinct from resource requests and window-control
messages. Proto3 application contracts generate typed Rust and TypeScript
payload codecs; an application must explicitly grant methods to the renderer.
The **framework envelope** uses a bounded fixed-layout binary codec shared by
the Rust host and its packaged renderer, not the application protobuf schema.
Admission is tied to the current native-verified main document; navigation
revokes the previous session. Calls, notifications, cancellation, deadlines,
worker capacity, and transport memory are bounded. Native UI callbacks do not
execute application handlers. Disabled IPC adds no active connection or
workers to a plain rendering app.

## Evolution and sources of truth

An architectural change updates this document when it changes a subsystem's
responsibility, a build/runtime boundary, a cross-layer invariant, or a
technology choice required to reproduce the design. Keep the description
conceptual and revise existing paragraphs instead of appending incident
histories. Exact layouts, thresholds, enum numbers, error lists, method signatures,
implementation sequences, and benchmark results belong with their code, tests,
or focused internal contract references. The references below preserve
cross-language rules needed to replace one implementation without reverse
engineering another; they are not public application-authoring guides.

| Question | Current authoritative source |
| --- | --- |
| Protobuf fields and fragment shapes | `crates/webui-protocol/proto/webui.proto` |
| Projection boundary, manifest identity, and hash contract | [`specs/projection.md`](specs/projection.md); `crates/webui-{projection,client-build}/src/`, `crates/webui-protocol/src/projection_manifest.rs` |
| Component asset ownership, registration, and publication | [`specs/component-assets.md`](specs/component-assets.md); `crates/webui/src/component_assets/`, `crates/webui/src/component_asset_output.rs`, `packages/webui-framework/src/component-asset/` |
| Parser directives and build diagnostics | `crates/webui-parser/src/`, `docs/learn/directives/` |
| State paths and expression semantics | `crates/webui-state/src/`, `crates/webui-expressions/src/`, `docs/learn/state-management/index.md`, `docs/learn/directives/if.md` |
| Rust render and streaming APIs | `crates/webui-handler/src/`, `crates/webui/src/streaming.rs` |
| Progressive response wire and host-step invariants | [`specs/streaming.md`](specs/streaming.md); `crates/webui-handler/src/streaming/`, `packages/webui-framework/src/streaming-protocol.ts` |
| Client template metadata, SSR markers, and hydration | [`specs/hydration.md`](specs/hydration.md); `crates/webui-handler/src/plugin/webui.rs`, `packages/webui-framework/src/element/markers.ts`, `docs/build/hydration.md` |
| Virtualized lists and uniform 2D grids | [`specs/virtualization.md`](specs/virtualization.md); `crates/webui-parser/src/virtual_repeat.rs`, `crates/webui-handler/src/virtual_ssr.rs`, `packages/webui-framework/src/virtual/`, `docs/learn/directives/virtual.md` |
| Browser routing | `packages/webui-delivery/`, `docs/build/routing.md` |
| Optional client delivery and inventory ownership | [`specs/client-delivery.md`](specs/client-delivery.md); `packages/webui-delivery/src/`, `packages/webui-framework/src/template-cache.ts` |
| Desktop IPC trust, admission, and envelope contract | [`specs/desktop-ipc.md`](specs/desktop-ipc.md); `crates/webui-desktop/src/ipc/`, `packages/webui-desktop/src/envelope.ts` |
| Desktop website data ownership | [`specs/desktop-website-data.md`](specs/desktop-website-data.md); `crates/webui-desktop/src/local_server.rs`, `crates/webui-desktop/src/macos/website_data.rs` |
| Desktop app and window APIs | `docs/build/desktop.md`, `crates/webui-desktop/src/` |
| Host APIs and examples | `docs/build/integrations/`, `docs/reference/cli/`, package READMEs, `examples/` |
| Native SDK distribution and compatibility | [`specs/native-sdk.md`](specs/native-sdk.md), `xtask/src/publish_sdk.rs` |
| Native application tooling, resources, and checker distribution | [`specs/native-toolchain.md`](specs/native-toolchain.md), `crates/webui-cli/src/commands/app/` |
| AI authoring reference and agent skill | [`docs/ai.md`](docs/ai.md), `ai/SKILL.md`, `webui-reference` skill |
| Performance guidance and CI client bundle budgets | [`docs/build/performance.md`](docs/build/performance.md), `packages/webui-delivery/src/bundle-boundaries.test.ts` |
| Official cross-framework benchmarks | [`docs/reference/benchmarks.md`](docs/reference/benchmarks.md), <https://github.com/microsoft/webui-benchmarks> |

Tests at each boundary are the executable compatibility checks. Add focused
tests when behavior changes, including producer/consumer parity for binary
artifacts, SSR/client agreement for templates and routes, and host parity for
rendering and streaming. Measure performance-sensitive changes in release
mode, including payload size and retained client memory; do not turn
experiment notes into architectural requirements.
