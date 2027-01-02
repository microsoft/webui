<!--
Copyright (c) Microsoft Corporation.
Licensed under the MIT license.
-->

# Hydration and rendering contract

This internal reference describes how the parser, handler, and
`@microsoft/webui-framework` agree on template metadata, SSR markers, DOM
adoption, and reactive updates. [DESIGN.md](../DESIGN.md#browser-hydration)
covers the architecture; defining source and tests own the exact executable
behavior.

This document is for framework contributors and plugin authors. For component
authoring, read the [framework README](../packages/webui-framework/README.md)
and the [Interactivity guide](../docs/learn/interactivity.md).

---

## Why a separate document

WebUI is built on a hard rule: the server emits HTML, the browser parses HTML, and the framework adopts that HTML in place. Nothing is re-rendered. No virtual DOM, no diff against a fresh tree, no `innerHTML = ...` to swap content. To make that work without DOM annotations on every dynamic node, the framework leans on:

- compiled template metadata (element indices, not selectors),
- lightweight HTML comment markers around structural blocks and raw HTML ranges,
- a single pre-order walk pairing the SSR DOM with compiler-owned static topology,
- build-time per-section dependency maps (`dp`), an interned path-segment table (`p`), and flat per-instance target slot tables so reactive updates touch only the bindings that actually depend on a changed property with zero per-instance index maps.

The rest of this document explains each of those pieces, in the order the runtime executes them.

---

## Lifecycle at a glance

```
Build time              Server render              Client hydration
──────────────          ────────────────           ──────────────────
Parse templates   →     Render with state    →     Framework adopts
Compile metadata        Inject SSR markers         existing DOM,
                        Emit Declarative           wires bindings,
                        Shadow DOM                 strips markers
                        Emit webui-data            O(affected) updates
```

1. **Server renders HTML.** The handler walks compiled template metadata and application state and emits Declarative Shadow DOM (or light DOM) with structural and raw-range comment markers, plus an inert `#webui-data` block carrying state and per-component template metadata.
2. **Browser parses HTML.** The parser creates shadow roots inline. The user sees a fully painted page before any framework code runs.
3. **JavaScript loads.** The component class registers via `customElements.define`. The browser upgrades pre-existing tags and fires `connectedCallback`.
4. **`$mount` decides client-or-SSR.** If a shadow root exists or the element already has children, the framework treats the DOM as SSR. Otherwise it parses the static template HTML (`meta.h`) into a detached staging root, upgrades custom elements, wires bindings, applies the first binding pass, and only then appends the nodes. Child `connectedCallback` methods see initial parent `:` property bindings.
5. **`$applySSRState` seeds observables.** Backing fields (`_count`, `_title`, ...) are written directly from `window.__webui.state` so reactive bindings observe values that match the painted DOM.
6. **`$hydrate` walks the DOM once.** One marker-aware pre-order pass numbers the subtree; text, attribute, conditional, repeat, and event bindings then resolve by index. The attribute pass also transfers known complex `:` values. An unupgraded compiled WebUI child holds those values behind a weak key and consumes them after bootstrap but before its own binding walk, without a promise or strong retained element reference.
7. **Stale markers are removed.** Item markers (`<!--wi-->`) and closing markers (`<!--/wc-->`, `<!--/wr-->`) are deleted; start markers (`<!--wc-->`, `<!--wr-->`) stay as anchors for runtime updates, except on compiler-proven anchorless sole-child `<for>` blocks whose opening marker is also stripped.
8. **Reactive updates dispatch directly through compiled `dp` tables.** No per-instance path-index `Map` is built or invalidated on structural changes; subsequent updates are O(affected bindings).

Compiled client templates strip HTML-namespace `<noscript>` bodies to empty
`<noscript></noscript>` placeholders (preserving opening-tag attributes, and
normalizing self-closing HTML `<noscript/>` syntax since HTML ignores `/` on
non-void `<noscript>`). Fallback markup stays intact in SSR HTML for
scripting-disabled documents, while compiled client HTML ships zero fallback
bytes and contributes no descendant elements, bindings, blocks, refs, or event
targets to the client topology. Because scripting-enabled SSR parsing also
produces zero child elements inside HTML `<noscript>`, SSR and client element
numbering and sibling slot indices stay aligned. Foreign-namespace `<noscript>`
elements inside `<svg>` or `<math>` (outside HTML/MathML integration points,
with `<annotation-xml encoding>` character references decoded) remain ordinary
elements and retain their descendants and bindings. Named `<for>` bodies whose
markup reaches `<noscript>` compile per use-site namespace rather than reusing a
single definition-namespace variant, while `<noscript>` inside a MathML
`<annotation-xml>` with a dynamically bound `encoding` attribute is rejected at
build time because its HTML vs MathML namespace cannot be determined statically.

Authored decorated setters store construction and pre-connection values
without invoking user callbacks or reflecting host attributes. On connected
hydration, own refs and DOM are wired before the initial authored
`nameChanged(oldValue, newValue)` callbacks, which see field, attribute, and SSR
state once per decorated property with an undefined old value. Detached streamed
activation postpones callbacks until connection. Live `@attr` reflection and
per-property author callbacks are synchronous; targeted template bindings
coalesce across the microtask. A real disconnect defers callbacks until
reconnection and does not repeat initial reconciliation.

Initial and reconnect delivery consume each pending property before invoking
author code. A reentrant write to another pending property uses that property's
original old value and replaces its pending delivery, rather than causing a
second stale callback. A callback-triggered disconnect pauses the remaining
work. Exceptions propagate without retrying the failed callback; unentered
callbacks resume on an explicit flush or reconnect. Hydration notification is
latched only when `hydratedCallback` is entered, separately from DOM mount
completion.

### Symmetric post-hydration lifecycle (`mountedCallback` / `unmountedCallback`), `$signal`, and cleanup return

Native `connectedCallback()`, `disconnectedCallback()`, and
`connectedMoveCallback()` remain standard unwrapped Custom Elements callbacks
with zero prototype patching (preserving pre-`super.connectedCallback()`
ordering, multi-level `super.*` chains, and direct `customElements.define()`
registration). For post-hydration connection-scoped work, `AotElement` provides
symmetric lifecycle hooks and lazy teardown primitives with zero per-instance
allocation when unused:

- **Post-hydration, symmetric `mountedCallback(): void | (() => void)`:** Runs
  only after the element is connected and hydrated (synchronously during client
  mount or eager SSR hydration; deferred until activation on lazy,
  ancestor-barrier, streamed, or stylesheet-gated mounts), and re-runs
  symmetrically on every subsequent reconnection (same-turn coalesced
  reconnect, post-`$destroy()` remount, and synchronous `insertBefore()`
  reparenting).
- **Once-ever `hydratedCallback()`:** Runs once per instance immediately before
  the first `mountedCallback()` (never re-run on reconnect).
- **Strict 1:1 pairing for `unmountedCallback()`:** Runs on disconnect (including
  `insertBefore()` reparenting) or imperative `$destroy()` only when
  `mountedCallback()` ran for the retiring connection (never unpaired on detach
  of an unhydrated/deferred element).
- **Lazy `$signal: AbortSignal` and optional cleanup return:** Reading
  `this.$signal` while connected lazily allocates one `AbortController` per
  connection (zero allocation when unused); reading it while detached or
  unmounting returns a fresh pre-aborted `AbortSignal` (avoiding global
  listener retention). Returning a `() => void` cleanup function from
  `mountedCallback()` registers per-connection teardown (invoked immediately if
  the element self-detached during `mountedCallback()`). On every disconnect
  (including `insertBefore()` reparenting) or `$destroy()`, teardown captures
  and clears `$signal`/cleanup slots before invoking user callbacks and
  executes in deterministic order: abort `$signal` -> invoke returned cleanup
  -> invoke `unmountedCallback()` -> run framework teardown (each protected by
  `try`/`finally`; synchronous re-attach inside `unmountedCallback()` skips
  stale disconnect bookkeeping).
- **Atomic `moveBefore()` / `connectedMoveCallback()`:** Atomic moves preserve
  `$signal` and returned cleanup without firing `unmountedCallback()` or
  `mountedCallback()`, while deferred elements still recheck their ancestor
  hydration barrier.
- **Shadow `<link>` promotion fast path:** Warm instances (`#2..N`) of Shadow
  DOM `<link>` templates synchronously adopt promoted constructable sheets even
  when the class overrides `hydratedCallback()` or `mountedCallback()`. For
  classes with such hooks, a retained reconciler runs in `finally` after every
  connection and reverts adoption back to native `<link>` cascade order if
  author code appends an inline `<style>`, replaces `adoptedStyleSheets`, or
  mutates/removes a template `<link>` (classes without lifecycle hooks skip
  reconciler allocation and DOM scans completely).

Captured pre-upgrade own properties survive constructor defaults and initial
attribute reactions. An explicit property assignment after upgrade supersedes
the captured value, including while the element remains detached. On SSR hosts,
captured pre-upgrade properties and post-hydration parent complex-property
updates (`replay = true`) are kept separate from initial SSR priming
(`replay = false`) so the child adopts server-rendered DOM against SSR state
first and replays live deltas immediately after hydration.

Bootstrap metadata loaded from `#webui-data` merges losslessly with any
templates, inventory bits, and fallback styles pre-registered before startup,
preserving full client HTML over `"se": 1` SSR-elided entries. Bootstrap state
(`window.__webui.state`) stays readable via `getSSRState(key?)` while active
SSR-open lazy script loads, interaction boundaries, or explicit
`retainSSRState()` leases are open, and releases automatically once every lease
settles, times out, or a soft navigation replaces the page. For long-lived
multi-route SPAs, `clearTplCache()` and `collectAotTemplates(liveTags?)`
(tree-shakeable exports from `@microsoft/webui-framework/runtime.js` and
`@microsoft/webui-framework/aot-runtime.js`) evict cached parsed `<template>`
`DocumentFragment`s for inactive routes on idle or visibility sweeps without
removing registered `aotRegistry` specs. Development-only
hydration-mismatch checks snapshot state and DOM synchronously at hydration so
asynchronous post-hydration updates never produce false positives.

### Affected-render completion and synchronous flush

`WebUIElement.$whenRendered(callback?)` is the public asynchronous
completion control (`Promise<void>` without a callback, or
`Promise<Awaited<T> | undefined>` with a guarded post-render callback).
`WebUIElement.$flush()` and the top-level `flush()` export from
`@microsoft/webui-framework` provide the opt-in synchronous commit boundary
without requiring `renderCompletion`. Legacy `$update` and `$flushUpdates`
methods remain removed; internal reactive update requests and single-host
flushes (`setState`, reconnect, and SSR replay) use internal symbols.

A shared FIFO scheduler drains ready component updates and their synchronous
consequences within one microtask, or immediately when `$flush()` / `flush()`
is invoked. Later application microtasks do not interleave between parent and
descendant jobs in a drain. A failed job still throws to the caller/host while
restoring batching state and keeping remaining queued jobs scheduled (and
synchronously flushable on a follow-up `flush()`). Active-job bookkeeping
clears a host's queue slot before execution (including single-host `flushRender`
and SSR hydration replay) and tracks nesting depth (`flushing`) so nested
flushes never re-enter an active host or prematurely compact its slot; nested
`flush()` calls drain other queued hosts immediately up to a bounded depth (32)
and defer deeper calls to the enclosing iterative loop so large batches never
overflow the call stack, while new writes to an actively rendering host commit
before its in-flight render returns. Trailing microtasks are reused across
repeated write+`flush()` cycles in the same turn. During a scheduled drain or
`flush()`, parent complex-property bindings use this same queue instead of
flushing a child after each property; explicit single-host flushes (`setState`)
retain synchronous child propagation for navigation snapshots.

Reactive property setters queue their update request immediately after storing
the backing value — before `@attr` host attribute reflection and
`<property>Changed` callbacks — so synchronous `$flush()` inside either
`attributeChangedCallback` or `<property>Changed` observes and commits the
triggering write alongside any derived writes. If a `<property>Changed`
callback genuinely disconnects its host (`$dq === 1`), scheduled rendering skips
binding updates and child callbacks on the removed subtree while retaining
dirty paths so a same-turn reconnect replays them cleanly.

Completion captures pending jobs, started staged mounts,
and retained blocked writes in the root's rendered ancestry scope. Walk
assigned slots, parent elements, and shadow hosts, not DOM subtrees. Keep
enrollment open until one explicit microtask checkpoint so same-turn writes
made after opening a wait (including from a Changed callback) are captured.
Jobs that run before that checkpoint (including via `$flush()`) must still be
accounted for, and async work started during a synchronous flush remains
observed by any open `$whenRendered()` wait.

Each observation captures its root's visible ShadowRoot (or the root itself)
as a positive containment hint. The hint never proves exclusion: live shadow
host and assigned-slot traversal still determines ownership after movement,
redistribution, or a late `attachShadow`. Child ancestry is never cached across
turns; only a short-lived turn-scoped discovery index may exist while multiple
boundaries open simultaneously, invalidated on topology mutations and bypassed
for slotted targets and newly attached shadow roots.

After enrollment closes, propagate membership only through synchronous work
executing in captured renders and explicitly carried mount continuations.
Coalesced writes are inseparable from their captured job; new independent
jobs, user microtasks, async callback returns, timers, and later stream records
are not automatically included. The boundary covers own DOM/refs and
synchronous lifecycle work, not foreign component schedulers or paint.

The scheduler's actual ready queue discovers work queued before a request;
do not mirror updates in a persistent second pending index. Cleared queue slots release
completed targets. Explicit resource-gated mount work remains separate from
the ready queue and does not block its drain. Neither path allocates per-job
wrapper objects or eager promises. Blocked targets use weak
references and retain no copied state or strong subtree ownership. Open
boundaries are indexed by their root element (`completionsByRoot`), and
opening enrollment and initial discovery share a turn-scoped ancestor index
(discarded once enrollment closes or on topology changes, with slotted work
and late `attachShadow()` roots checked live) so
enrollment and discovery scale as `O(depth)` per pending target rather than
`O(W * depth)` across open sibling waits. Waiter membership exists only for
requested boundaries: jobs share a single observer set unless requests overlap;
allocate that set only when the first job enrolls. Release membership on
settlement, and bypass observer-scope bookkeeping when no boundary is
requested. Allocate observation indexes on demand and weakly cache idle
machinery so collection does not retain completed observer callbacks or lose
pending mounts and tasks. Retire active hooks after the current stack has
unwound; a callback can request a new boundary after an earlier boundary fails.
Do not equate an empty instance queue or the startup hydration event with
affected-descendant completion.

Untouched dormant descendants do not participate. Seeding a child's property
from an SSR parent is not pending render work: the server has already rendered
that DOM. Live writes that remain blocked on hydration, streaming, definitions,
or templates reject instead of succeeding partially. Check blockers observed
while enrollment is open or during a captured render after that turn or render
can finish synchronous activation, barrier release, and insertion. Started stylesheet-gated DOM mounts and framework visibility-guarded component
stylesheet installations participate even if they started before the request,
so completion never resolves while a framework visibility guard hides an
affected host. Carry render membership through their reconciliation/append
callbacks and report explicit load/error/cancellation outcomes; already-adopted
or synchronously settled stylesheets allocate no pending render work. A link
failure may preserve native-link fallback rendering while releasing the guard
and rejecting the boundary. This does not impose a resource deadline or wait
for all CSS on the page.

Structural disposal retires removed descendant jobs. Genuine disconnection
(`!element.isConnected`) or explicit root destruction abandons that root's
pending boundaries without fulfillment or rejection, including on same-stack
`remove()` + `appendChild()` reconnect. Synchronous connected DOM moves
(`insertBefore()`, `appendChild()`, `before()`, `after()`, and atomic
`moveBefore()`) keep the moved element's own pending waits and live bindings
intact without flushing mid-`[CEReactions]`, while pruning any ancestor waits
whose rendered scope the moved element left. Calls made while disconnected
return independent pending promises without starting observation. Reconnection
requires a new boundary; it never revives old continuations. Abandonment
releases observer membership and callbacks just like settlement, without
keeping an application continuation alive in framework-owned storage. Loss or
independent cancellation of captured descendant work also abandons the affected
boundary rather than creating a synthetic error. When a `callback` is passed,
completion stays cancellable until the delivery microtask enters `callback`: if
the root stays connected in the same connection, `callback` runs synchronously
with its result (or thrown error) settling the returned promise; across all
cancellation paths (including calls made while disconnected, without starting
observation, and genuine disconnects or same-turn remove/reconnect before
delivery), `callback` is skipped and the promise resolves `undefined` so
callers with `try/finally` cleanup or return values settle without sprinkling
`isConnected` checks, allocating errors, or conflicting with plain overlapping
waiters. Same-stack descendant moves that restore the scope remain valid.
Destruction clears pending and weak blocked entries.
Failures reject affected waiters with the original error without changing
existing callback retry or unprocessed-path recovery behavior. Overlapping
waiters settle independently and exactly once; a settled boundary is never
reopened. A genuine failure, including an original `AbortError`, is not
reclassified as teardown cancellation. DOM is not frozen between settlement
and an await continuation, and already-settled promises cannot be cancelled.

### Component hydration and upgrade completion

The opt-in `@microsoft/webui-framework/hydration.js` subpath provides
`hydrationCompletion` (passed as `startRuntime({ renderCompletion: hydrationCompletion })`
to install both `$whenRendered()` and `$whenHydrated()`) and the standalone
`whenHydrated(element, callback?)` helper for elements whose custom-element
class has not upgraded yet. Applications that do not import this subpath ship
zero bytes of hydration-completion tracking.

Unlike `$whenRendered()`, which observes pending reactive render batches on an
already-mounted component and rejects while hydration is deferred or unmounted,
`$whenHydrated()` / `whenHydrated()` passively awaits the element's own
custom-element upgrade (`customElements.whenDefined`) and initial hydration or
client mount (covering `w-hydrate="lazy"`, `w-render="lazy"`,
`w-hydrate="interaction"`, ancestor hydration barriers, `<boundary>` commits,
stylesheet-gated client mounts, and pre-mount `createElement()` instances).
It never forces deferred hydration, survives synchronous connected DOM moves,
uses weak element ownership so never-connected elements remain GC-eligible,
abandons or skips guarded callbacks on post-mount disconnect/destruction, and
rejects without hanging on missing template metadata, mount or
`hydratedCallback` exceptions, abandoned streaming boundaries, or enclosing
`lazyerror` failures.

There is no flash of content, because the HTML was already on screen at step 2. There is no first render, because the framework never re-renders the DOM that SSR emitted.

---

## SSR markers

SSR emits structural marker pairs for blocks, route outlets, and raw HTML
bindings. The client counterparts are defined in
`packages/webui-framework/src/element/markers.ts`:

| Marker | Meaning |
|---|---|
| `<!--wr-->` | Repeat block start (one per `<for>`) |
| `<!--/wr-->` | Repeat block end |
| `<!--wi-->` | Repeat item boundary (one per iteration) |
| `<!--wc-->` | Conditional block start (one per `<if>`) |
| `<!--/wc-->` | Conditional block end |
| `<!--wo-->` | Route outlet start |
| `<!--/wo-->` | Route outlet end |
| `<!--wN-->` | Raw HTML binding range start (`N` is its index) |
| `<!--/wN-->` | Raw HTML binding range end |

Ordinary escaped text bindings, attribute bindings, and event handlers are
**not** marked. They are located via compiled element indices.

The WebUI compiler brackets every SSR outlet, even when it renders no child
routes. For hydration, the range occupies the single element slot that
`<outlet>` occupies in the client template. The opening comment is also the
text insertion boundary at that slot. Routed children stay unwrapped and are
not indexed as part of the outlet's owner. Both comments stay in the DOM so
reconnecting an outlet owner can adopt the same route range again.
Rebuild existing SSR protocols with the matching
compiler and runtime to get the corrected outlet topology.

The compiled ownership bit includes dynamic text, raw ranges, conditions and
repeats, even when a custom element has no static light-DOM children. Static
element counts and successor ordinals still exclude those dynamic slots.

Ordinary escaped bindings use stable Text nodes, including when their values
become empty. Native slot assignment therefore treats them as supplied content;
no reactive empty-text fallback policy is applied. Serialized HTML cannot
represent a zero-length Text node, so an initially empty run may acquire its
Text during hydration. No slottable sentinel is emitted solely to hide that
distinction.

An empty SSR conditional range does not prove that the condition was false: a
true empty, text-only, or localized-only body can render no bytes. Its text
dependencies must remain reachable until a client write can reconcile the
conditional with known state. That provisional dependency tracking ends after
the first evaluation, so known-inactive or client-created bodies do not receive
unrelated body writes. When a potentially empty conditional block owns
`@window:*` or `@document:*` global event listeners, build-time hydration-read
analysis retains the condition's operand reads at hydration and AOT codegen
emits a post-hydration prime (`_ah`) that evaluates the condition (honoring
missing-path falsiness for negations and `||` expressions, and guarding
unhydrated `<for>` scopes via `_sk(s)`) so initially true empty SSR branches
attach their global listeners immediately.

An emitted text run preserves all of its static pieces, including indentation
around bindings. SSR fragments and client text parts must agree on those
pieces; formatting-only text between elements is not a reason to discard
whitespace within a binding's text node. State values are never trimmed.
Static text parts follow browser HTML parsing: source CR/CRLF becomes LF,
character references are decoded, and the initial LF after
`pre`/`textarea`/`listing` is ignored before client text assignment.
SSR drops whitespace-only text that contains a line break and keeps inline
spaces and tabs, except inside whitespace-preserving elements (`<pre>`,
`<textarea>`, `<listing>`, `<script>`, `<style>`, inert `<template>`, `<xmp>`,
`<plaintext>`) and their descendants. Compiled client `h` — including inner
markup, leading/trailing edges, and extracted `<if>`, `<for>`, and shared
named `<for id>` bodies — follows the exact same preservation rule, so
client-created blocks match SSR DOM layout and child-node indices.

Whole-value dynamic attributes omit missing and null values during SSR and
client binding updates. Empty strings, zero, and false remain values; mixed
attributes retain their static text. Omitting an attribute does not remove an
element or change its compiled index. FAST attribute markers count compiled
bindings, not the attributes emitted for a particular state. Component property
collection remains independent of whether its host attribute is emitted: an
unresolved forwarded whole-value host attribute or `:prop` input shadows outer
state as absent rather than forwarding an empty string (ordinary host-only
attributes such as `class`, `style`, `role`, and `data-*` remain on the host).

Ordinary and conditional attribute bindings reconcile content attributes,
not live form properties. SSR encodes carriage returns in whole-value
`value` strings as `&#13;` so parsing preserves the attribute text. The
browser owns any normalization or state changes of the live property.
Explicit `:prop` bindings on supported native form controls write the live DOM
property instead (`<input :value>` requires an omitted or statically known
non-file `type`, entity-decoded at build time): string properties coerce
nullish values to `""`, boolean properties evaluate compiled conditions to a
boolean, and writes skip unchanged values to preserve input/textarea selection. SSR emits the corresponding HTML
default when one exists (including a leading LF plus escaped content inside an
empty `<textarea :value="{{note}}"></textarea>` so HTML5 parsing preserves
leading newlines), and hydration skips priming those SSR-emitted native
properties so pre-hydration user edits are not overwritten, while priming
client-only `:indeterminate` from projected hydration reads (requiring an
authored component module).

A `textarea` takes its HTML default from authored content, not from its
`value` attribute: author `<textarea>{{note}}</textarea>` for an HTML default
or an empty `<textarea :value="{{note}}"></textarea>` for live property
assignment.

### Why markers exist for blocks but not bindings

Blocks change cardinality. A `<for>` produces zero, one, or many child runs. An
`<if>` may render its content or not. Raw HTML can introduce an arbitrary number
of nodes. The compiled indices in `meta.h` describe the static skeleton, so
the framework cannot derive those ranges from indices alone. Markers make
their boundaries explicit.

Static-position bindings (text, attributes, events) do not have this problem. Their position relative to the static skeleton is fixed at compile time, so a pre-order element index is enough.

### Localized text and attributes

`{{@key ...}}` uses an [immutable message slot](i18n.md). Only path operands enter
the path table, read plans and dirty masks. A mixed sentence has one target;
changing any live input rebuilds the sentence with all required arguments.
Neither the key nor the static parts have independent subscriptions. Do not
replace painted content on adoption when inputs are not projected.

Static runs use build-only `il` entries `[element, childIndex | attributeName,
parts]` for creation. Position zero is the fragment. An inert text placeholder
preserves the ordinal in the creation HTML, **not** the server output. When
stripping a directive would merge neighboring text nodes, an empty comment
holds the trailing position until the initializer replaces it with a text node.
The initializer writes text and allowed attributes before cloning or upgrading
children. Do not parse translated markup. Elide the root initializer
for proven SSR-only HTML, not the update operands or nested creation sites.
Where structural boundaries separate text runs, preserve their order even
when the intervening block is absent. Localized fast-leaf prototypes share
the scope's lifetime, never an unconditional module-lifetime cache.

### Compile-time inlining of pure Light-DOM scriptless leaves

On `--plugin webui` builds (both one-shot `webui build` / `webui serve` and
split `prepare_build` / `prepareBuild` workflows used by `webui app build` and
`webui app dev`, excluding `--keep-client-templates` and explicit
`ProjectionManifestSource::Pending` barriers), `webui` and `webui-wasm`
automatically run a bounded, iterative, all-or-nothing build-time inlining pass
in `webui-parser` for pure Light-DOM scriptless leaf components (effective Light
DOM, no authored `.ts`/`.js`, `component_modules`, local `.define('tag')`
registration, or projection-manifest class, no CSS custom-property `--*`
definitions, no `w-render`/`w-hydrate` work policy, no
`<slot>`/`<script>`/`<style>`/`<boundary>`/`<route>`/`<outlet>`/`<if lazy>`/
named `<for id>`/virtual repeat/`@event`/`w-ref`). Direct low-level
`HtmlParser` callers keep inlining disabled by default so consumers that do not
forward style-only resources never lose leaf CSS. When no up-front projection manifest is pinned, a bounded Oxc script scan
discovers non-sibling `.define('tag')` registrations across `app_dir`, local
and resolved npm `--components` sources (following in-boundary symlinks,
relative imports, `#subpath` package `imports`, static-literal `require(...)`
and dynamic `import(...)`, explicit HTML `<script src>`, and declared package
entries/exports, while skipping non-runtime `*.test.*`/`*.spec.*`/`*.stories.*`/
`*.d.{ts,mts,cts}` and `__tests__`/`__mocks__`/`__snapshots__` entries during
implicit directory walks) before compilation, failing closed when scanning is
incomplete due to unresolved or missing package runtime targets, unmapped
root-relative HTML scripts, escaping/broken code symlinks, dynamic/computed
`.define(...)`/`require(...)`/`import(...)`, or file/directory limits.
In split `prepare_build` workflows, `finish()` checks late projection manifests
against inlined leaves and dematerializes any colliding tag from retained
in-memory preparation sources (failing closed if dematerialization would widen
`__WEBUI_FEATURES__` beyond `prepared.runtime_defines()`). Eligible leaves
expand directly inside their preserved outer `<leaf-tag ...>` host element in
enclosing component templates while stripping `:prop` bindings from the host
opening tag and substituting host inputs into the parent's scope (preserving
shadowed-absent forwarding, missing-field dotted fallback, evaluated-boolean
boundaries, and `<for>` variable alpha-capture safety).

For explicit hostless composition, `<template w-inline>` (and wrapper-preserving
`<template w-inline="host">`) scriptless Light DOM fragments expand at compile
time with static `<slot>` / `<slot name="...">` projection, strict lexical
scope isolation, and caller attribute/`class`/`style`/`@event`/`w-ref`/`key`
merging.

Because `window.customElements` is global per tag name, leaf eligibility is
all-or-nothing across the build: if any call site is top-level in the entry
document, inside `<boundary>`, a `<route>` target, a component-asset root,
carries `w-*` attributes, would violate unpassed-root soundness, exceeds the
size/depth budget, or would inline a `<for>`-owning component into an eagerly
hydrating scripted parent (defeating dormant `StaticTemplateHost` deferral),
the tag is not inlined anywhere. Fully inlined leaves and `<template w-inline>`
fragments emit no standalone client component modules and never call
`customElements.define()`, while any paired `.css` file stays registered as a
style-only resource in exact cascade order within its enclosing `style_closures`
and CSS token analysis.

### Example

Template:

```html
<h1>{{title}}</h1>
<button @click="{toggle()}">Toggle</button>
<if condition="visible">
  <p>Now you see me</p>
</if>
<for each="item in items">
  <span data-id="{{item.id}}">{{item.name}}</span>
</for>
```

Server output:

```html
<template shadowrootmode="open">
  <h1>My List</h1>
  <button>Toggle</button>
  <!--wc--><p>Now you see me</p><!--/wc-->
  <!--wr-->
    <!--wi--><span data-id="1">Alice</span>
    <!--wi--><span data-id="2">Bob</span>
  <!--/wr-->
</template>
```

Notice that there are no markers on `<h1>`, `<button>`, or the text inside `<span>`. Pre-order element indices reach those.

### Blocks adopt their marker ranges in place

A visible conditional owns the SSR nodes between `<!--wc-->` and its matching
`<!--/wc-->`; each repeat item owns the nodes from its `<!--wi-->` to the next
`<!--wi-->` or `<!--/wr-->`. The block's walk and root-level slots are bounded
by that range, so it cannot claim a following sibling's markers. Hydration
binds the range where the parser placed it: adopted nodes never leave the
document, so custom elements see no disconnect or reconnect. The instance owns
every node in the range, including static text beside its elements, so later
moves and removals take the whole range. An empty conditional range stays
empty and keeps its start marker as the anchor.

Ordinary component views keep their DOM in the render root without duplicating
its child list. Fresh, binding-free Shadow DOM views with built-in wiring
need no per-instance binding record. Styles and authored lifecycle callbacks
still run in the same order. Movable blocks keep their own node snapshots,
and client mounts with template-owned stylesheet links track their staged
nodes across the load gate so reconnecting does not lose ownership.

### Marker removal is deferred

`<!--/wc-->`, `<!--/wr-->`, and `<!--wi-->` must remain in the DOM for the **entire** hydration pass, because the walk uses marker pairs to skip block content. Removing a closing marker mid-pass corrupts later resolution calls. The framework collects them into a `staleMarkers` array and deletes them after `$finalize` (events + refs).

`<!--wc-->` and `<!--wr-->` start markers are kept after hydration as runtime anchors. They are the insertion points used when the condition flips or the repeat collection grows. When the AOT compiler statically proves a non-virtual `<for>` (including a fused `<if><for>`) is the sole child of an empty non-custom, non-`<table>` static container element (`beforeIndex = -1`), client mount omits the anchor comment node altogether and SSR hydration strips its opening marker as stale too; bulk clear then wipes the container via `container.textContent = ''` with zero persistent comment-node churn (preserving `$whenRendered()` expected-removal tracking for general repeats).

The removed closing markers make structural SSR hydration intentionally
one-shot. If delayed disconnect cleanup destroys a hydrated binding graph,
reconnect remounts templates containing conditions or repeats from current
component state rather than trying to claim the marker-stripped DOM again.
When `__WEBUI_FEATURES__` compiles out `FEATURE_HYDRATE` (bit 6, `64`) for pure
client-mounted apps, reconnect after delayed teardown remounts all views fresh
via `$wire` rather than re-adopting DOM nodes in place; attempting to hydrate
server-rendered DOM (or mount an elided `se: 1` SSR-only template) fails loudly
at mount time (and `startRuntime()` additionally checks active `se: 1` registry
entries at startup in development).
Reconnecting before cleanup retains the graph and flushes only pending writes,
including those made while detached. A move alone does not reevaluate bindings.

Hydration assumes SSR DOM, marker comments, and compiled metadata come from the same trusted WebUI compiler/handler version. Hand-edited marker streams are unsupported; every `<!--wr-->` and `<!--wc-->` must have its matching closing marker.

---

## Compiled client modules & SSR bootstrap (`#webui-data`)

For `--plugin webui`, the parser emits compact in-memory build-time component IR (`TemplateMeta` v8), and `webui-codegen-js` compiles that IR at build time into split, zero-`eval` ES modules under `aot/` (`aot/entry.client.mjs`, `aot/components/<tag>.client.mjs`, `aot/styles/<id>.client.mjs`, `aot/routes/*.client.mjs`, `aot/lazy/*.client.mjs`). Neither `template_json` nor `Fragment::Plugin(WebUIElementData)` is serialized into `protocol.bin`; the `WUP2` binary retains only the compact boolean flags (`is_template_host` and `has_client_template`) required by SSR, partial navigation, and streaming handlers.

SSR does **not** embed interpreted `"templates"` JSON or template `"inventory"` bitstrings in `<script type="application/json" id="webui-data">`, partial navigation responses, or streaming checkpoints (`<script data-webui-boundary>`). Instead, `#webui-data` carries only the request-time bootstrap payload:

```json
{
  "buildId": "8f3a91c204b7e6d1",
  "state": { "items": [] },
  "componentStyles": { "version": 1, "strategy": "link", "resources": {}, "closures": {} },
  "styleInventory": "01",
  "staticHosts": ["todo-badge"]
}
```

(Plus `"chain"`, `"params"`, and `"virtualSeeds"` when routing or virtual repeats are active; `"staticHosts"` is omitted when no scriptless static hosts exist. FAST plugins `--plugin fast-v2` / `--plugin fast-v3` continue emitting `<f-template>` strings unchanged.)

The internal compiler IR fields compiled into AOT ES modules by `webui-codegen-js` are:

| Field | Purpose |
|---|---|
| `h` | Static HTML, marker-free, used for client-created cloning. **Never has SSR markers.** |
| `l` | Pre-order static element shapes, starting with the section root. |
| `p` | Deduplicated per-template (or per-lazy-fragment) path-segment table: each entry is either a single-segment `string` (`"title"`) or a pre-split `string[]` (`["item", "name"]`). Text, attribute, condition, and repeat bindings reference entries by integer index so runtime updates perform zero string splitting or prefix slicing. |
| `tx` | Text-binding runs, ordered slot + parts (strings or integer `p` indices), optional raw flag and static successor. |
| `a` / `ag` | Attribute bindings (with integer `p` path refs) and the elements they target. |
| `c` | Conditional blocks with `[condition, blockRef, slot, trigger?]`; a lazy region's trigger is `1` intent, `2` idle, `3` eager, or `4` demand. |
| `r` | Repeat blocks with `[collectionRef, itemVar, blockRef, slot, keyPathRef?]`. |
| `dp` | Per-section compiled multi-root dependency map (`Record<string, number[]>`). Maps each reactive root key to packed signed slot integers targeting this section's `tx`, `a`, `c`, `r` bindings and negative child-block descent indices (`-1 - k` in reverse document order for LIFO stack push) for nested `<if>`/`<for>` blocks whose descendants read that root. On `<for>` blocks that also read outer roots (or contain nested `<for>` blocks), `dp` includes the block's own `itemVar` (empty `[]` when the body reads only outer roots) so collection updates reconcile only item-dependent bindings while legacy v8 blocks omitting `dp[itemVar]` fall back to full row updates; component root `dp` never leaks shadowed `itemVar` keys. |
| `fs` | Optional build-time `<for>` row skip capability: `3` when compiler-verified that no native live-property (`:value`, `:checked`, …) binding reads `itemVar` or any nested loop alias derived from it (safe to skip any reused row satisfying `Object.is(prevItem, nextItem)` under WebUI's immutable-item contract, including unfrozen objects, deep paths, `:prop` child bindings, and nested `<for>` loops); legacy v8 `1` / `2` hints (emitted prior to nested derived-alias live-input verification) and absent `fs` (uncompiled metadata or native live-property item bindings) reconcile conservatively without skipping. |
| `eg` | Event bindings grouped into `[name, bindings, flags?]` tuples, where `flags` is an optional bitmask (`1` = capture, `2` = passive, `3` = both; omitted when `0`). Each binding carries a signed target index: `0` = section root, `> 0` = pre-order element index, `-2` = `host.ownerDocument` (`@document:*`), and `-3` = `host.ownerDocument.defaultView` (`@window:*`). Grouping preserves per-target listener registration order across groups so same-target listeners with different modifier flags attach in authored order. |
| `b` | Nested block table (sub-templates for conditional/repeat bodies). |
| `sd` | Shadow DOM configuration when client-created instances attach a shadow root: `1` for a plain open shadow root (using a shared `{ mode: 'open' }` constant), or a pre-compiled `ShadowRootInit` object (`{ mode: 'open', delegatesFocus?, clonable?, serializable?, referenceTarget? }`) passed directly to `attachShadow`. Omitted for Light DOM. |
| `re` | Root-level host events as individual `[name, handler, args, flags?]` tuples (same optional `flags` bitmask as `eg`: `1` = capture, `2` = passive, `3` = both; omitted when `0`), authored on a top-level `<template shadowrootmode="open" @event>` or unwrapped Light DOM `<template @event>` wrapper. Attached once to the custom-element host; observe events targeted at the host itself plus anything bubbling to it (`composed` is required only to cross a shadow boundary). |
| `v` | Required format `8`, shared by ordinary components and hostless sections (adds per-section multi-root `dp` dependency maps and interned pre-split `p` path tables, replacing single-root `rp` and inline string path references; builds on v7 `ShadowRootInit` on `sd` and v6 native live-property attribute kinds `4..6`). Missing or different versions are rejected. |
| `tr`, `ta` | Component-level state roots and corresponding observed attributes. When `tr` is present and `ta` is absent, each uppercase ASCII letter after the first character in a root becomes a hyphen and its lowercase form. Registration validates these roots. The renderer derives names at element definition or when resolving an attribute against refreshed metadata. Irregular and non-ASCII mappings use explicit `ta`. |
| `d` | Sorted direct ordinary resource dependencies. Absence is empty. Route activation and nested lazy edges are excluded. |
| `f`, `o` | External section resource identity and owning template. These sections have no component host or DOM mode of their own. |
| `e` | `1` for a lazy region's root section; absent on internal shared sections. |
| `lp` | Pack paths, relative to the asset base, for the lazy regions whose conditions this template contains, keyed by region identity. |
| `lc` | Link builds only: for the same regions, the stylesheet paths, relative to the asset base, that each region's pack registers, in closure order without duplicates. Regions without any are left out, and the field is absent when none remain. The lazy runtime preloads them in parallel with the pack. |
| `lm` | When `prefetchLazy` is retained in projection manifests: servable non-startup JS module chunk hrefs for each lazy region in this template, resolved against `document.baseURI`. Omitted when empty or when `prefetchLazy` is unused. |
| `rf` | Compiler-owned refs `[name, elementIndex]`. Absence is proven empty; the renderer never scans attributes to reconstruct refs. |
| `fc` | Present (`1`) when this section or a nested conditional/repeat block contains live form controls (`<input>`, `<textarea>`, `<select>`, `<option>`) or bindings on form-control properties (`value`, `checked`, `selected`, `indeterminate`). Absent on non-form templates so SSR hydration skips focus/selection snapshotting and pre-hydration edit checks with zero DOM reads. |

Ref source attributes are compiler-only. Both SSR HTML and compiled template
HTML omit `w-ref`; `rf` is the sole delivered ref-binding representation.
Only removable views retain ref-release callbacks: ordinary component roots
retain their DOM on destruction, while local blocks and hostless lazy fragment
roots clear a ref only if it still points at their own node.

The same metadata serves both paths:

- **SSR hydration** numbers the live SSR DOM in the same pre-order the compiler numbered the template, skipping structural block ranges.
- **Client-created creation** clones `h` into a detached staging root, upgrades custom elements, numbers it with a plain pre-order walk, and applies initial bindings before the staged nodes are appended to the connected DOM. Flat HTML component templates and blocks can use the cloned fragment itself as their staging root. Structural blocks retain their insertion container's native parsing context, including SVG, MathML and their HTML integration points. Staging preserves that context for nested blocks whose final parent is not connected yet.

`l` is `[rootShape, ...elementShapes]`. Each pre-order shape encodes
twice its direct static element-child count, plus an ownership bit. The bit
allows marker collection inside ordinary elements and explicitly authored
projected children, but not inside an otherwise empty child component.
The root is index zero. Inert `<template>` contents are not numbered.
A layout format change also renames its key, so metadata from a mismatched
compiler fails the layout check instead of being read with the wrong shape.

Each `tx` tuple may carry a static successor as its fourth entry. Omission
means no static successor; otherwise the low two bits encode element (1),
text (2), or comment (3), and the
remaining bits encode the successor's ordinal among siblings of that kind.
The third entry remains the raw flag (0 or 1) when a successor is present.
Structural and raw marker boundaries still take precedence. No separate
per-section text-successor array is serialized or retained by the browser.

Compiled SSR adoption does not parse `h`, including for absent conditionals or
empty repeats. The first client creation of a block materializes its template
through the existing Trusted Types sink, then reuses its weakly cached DOM.
HTML and foreign-context instances of a shared block must not reuse incompatible
parsed DOM. Foreign variants remain owned weakly by the template metadata and
distinguish the namespace, container name and MathML HTML-integration mode,
not arbitrary attribute values. Native parsing, rather than tag-name guessing,
determines each child's namespace. Parsing uses the inert template-owner
document so cache population never constructs live custom elements inside
foreign HTML integration points. Clones are imported into their destination
document before live wiring and upgrades.
Registration, immutable compiler HTML, and CSP policy-name checks remain in
force during SSR adoption. By default the compiler policy is created lazily under
the name `'webui'` and cached per `(window, name)`; hosts may reconfigure it via
`startRuntime({ trustedTypes: trustedTypesPolicy(name | policy | undefined) })`
(or `startStreaming({ trustedTypes })`) without re-creating already
created policy names in the same window. Dynamic `<link>` and `<style>` elements
resolve CSP nonces via `resolveCspNonce(doc?)` (`window.__webui.nonce`, then
`<meta name="webui-nonce">`). Missing or malformed topology fails explicitly;
there is no template-parsing compatibility path. Rebuild the protocol and
browser bundle together with matching compiler and framework versions.
Stylesheet preparation can still materialize a template containing authored
links to preserve its existing browser-based stylesheet discovery semantics.

### Template ownership

The WebUI parser finalizes ownership metadata against typed fragment records,
not HTML text. It follows if/for and attribute-template records and stops at
known component roots, retaining sparse direct edges rather than materializing
every root's transitive closure. Named fragment cycles are traversed iteratively.
Plugins that do not need the graph retain their existing finalization behavior.

Identical immutable leaf sections within one delivery owner may share a local
block index. Sharing compares their complete compiled bindings, layout, events and
refs, not just HTML, and never crosses independently addressable lazy regions.
Each mounted view still creates its own DOM, bindings, scope and cleanup records.
Local block positions are compiled references, not source-order identities.

Native constructors keep observed-attribute names, not a complete template
object. Instances use native `localName` for tag identity rather than a second
constructor registry, and look up current metadata at mount time. The optional template
cache adapter must be installed before metadata is consumed; otherwise it cannot
reconstruct the ownership of existing consumers and fails explicitly.

While the adapter is active, each live metadata object owns its direct
dependency records. The tag index holds weak references to those records.
Registry collection drops cache ownership; mounted metadata and DOM-keyed SSR
pins retain only what their consumers may still need. Collection scans the
current Document and open Shadow roots on explicit request, not on updates.
Retained parents keep conditional/repeat descendants available even when those
descendants have no live DOM or native definition yet.

Equivalent responses reuse canonical metadata; conflicting live templates fail
rather than replacing an artifact still in use. Conditions participate in
the same structural metadata comparison. Browser-native ESM/custom-element lifetimes and CSS ownership
remain independent and are not reclaimed by this adapter.

See [Client delivery](client-delivery.md) for inventory acknowledgement,
capability boundaries, and partial-stream ownership.

### Condition references

Template metadata version `8` stores conditions as `[plan, paths]`, where each entry in `paths` is an integer index into the owning template's `p` path table (including `VirtualPlanV1.sk` sticky conditions). Boolean literals
(`true` and `false`) do not contribute hydration roots. `[0]` tests the
truthiness of the first path and `[1]` negates it. A single non-negated comparison
or constant uses `[op, leftSlot, argument]`. The general form uses flat, five-value
records `[op, leftSlot, argument, onTrue, onFalse]`. The last record is the
entry point; branches point to an earlier record or terminate with `-1` for
false or `-2` for true. This encodes short-circuiting without allocating an
evaluation stack. `op` `0` tests truthiness, `1` through `6` are protocol
comparison operators, and `7` uses a boolean constant. Bit `8` in a comparison
makes the right operand a path slot rather than a literal. Template registration
checks the compiled metadata version and build identity rather than re-scanning
every plan up front. The renderer evaluates plans against the live resolver and
repeat scope without compiling an expression or creating closures, and rejects
invalid opcodes or non-decreasing jumps during evaluation.

Identifier operands use server truthiness for collections. The compiler and SSR
classify predicate operands the same way. Numeric literals are emitted as JSON
numbers, not JavaScript source tokens. For SSR equality, a float equals an
integer only if it represents that exact integer (for example, `100 == 1e2`).
Client comparisons retain their existing JavaScript coercion and number
precision. The runtime rejects earlier metadata versions; rebuild the protocol,
AOT client modules, and generated component assets with the matching compiler.

---

## DOM resolution: one numbering, two walks

Every locator names an element by its **pre-order index** within its own
compiled section: `0` is the section root, and elements are numbered `1..N` in
the order a depth-first walk of `h` meets them. The root template and each
`<if>` / `<for>` block number independently, matching the `b[]` split.

Both paths rebuild that numbering in a single walk, then resolve every binding
by array index.

### `collectTemplateElements` (client-created)

The DOM was cloned from `meta.h`, so it matches the template node for node. A
plain pre-order walk reproduces the compiled indices - no markers are involved
and nothing is skipped.

### `buildSSRIndex` (server-rendered)

The SSR DOM contains extra content the static template does not: the rendered
bodies of `<if>` and `<for>` blocks, delimited by markers. The walk pairs the
compiled child counts with the server output in lockstep and **skips entire
`<!--wc-->...<!--/wc-->` and `<!--wr-->...<!--/wr-->` ranges** (with depth
tracking for nested blocks), because that content belongs to the block's own
metadata. This is why closing markers must survive the whole hydration pass:
they delimit the regions to skip.

The same pass captures conditional end markers and repeat item/end boundaries
in document order. Block hydration consumes those temporary records instead
of scanning the same range again; the records do not survive hydration.
Sections without static elements or structural/raw markers only index their
root and do not traverse siblings. For a single wrapper with only leaf
children and no structural or raw bindings, a straight child walk can
produce the same table without a stack. Comments and SSR style resources
encountered before a required element fall back to the general walk.
The compiler emits `c` / `r` in source order and the server renders in source
order, so the two line up by index - which is what makes each block's anchor
unambiguous.

Two details shape the walk:

- The counter follows the **compiled topology**, never the server output. A run of
  missing SSR elements leaves holes rather than shifting every later index onto
  the wrong node.
- It descends where the template has children, and also into a template-empty
  element when the section has blocks to place - `<ul><for …></ul>` compiles to
  an empty `<ul>`. Child components are the exception: they contribute no
  children to the parent's `h`, so whatever the server rendered inside belongs
  to them.

### Text slot boundaries

Text bindings cannot use the pre-order element table directly because that
table contains only elements. The compiler instead emits each dynamic slot as
`[parentIndex, beforeIndex, order?]`. `order` disambiguates text, conditional,
and repeat bindings removed at the same static child offset.

During hydration, the runtime finds the slot's right-hand boundary: the next
co-located structural marker by `order`, or the next static child. A
server-rendered text node is the boundary's immediate previous sibling. When an
empty server value produced no text node, the runtime inserts one at that exact
boundary. The text-to-marker relation is encoded once into an `Int32Array`
cached by template metadata, so every instance resolves a structural boundary
in O(1) without retaining a `Map`. This avoids rescanning sibling ranges and
prevents adjacent dynamic slots from claiming the same text node.
Sections without text, without structural/raw markers, or without any
co-located text-to-marker relation use the shared empty index; they do not
allocate or retain a per-template boundary array.

---

## State seeding

When the server renders `<span>42</span>` for `@observable count = 0`, the JS class default is still `0`. An immediate update would overwrite `42` with `0`.

`$applySSRState` runs **before** any binding is wired:

1. Read `window.__webui.state` (loaded lazily from the handler-emitted `#webui-data` block).
2. Look up the component's `@observable` property names via the decorator registry.
3. For each key in state that matches an observable name, write directly to the backing field: `this._count = 42`. **Not** through the setter, so no reactive update fires.

After this step, `this.count === 42` matches the rendered DOM, and the subsequent hydration walk wires bindings without disturbing the painted output.

Properties not present in state, or not on the observable list, are left at their class defaults.

Compiler-owned dormant hosts follow a stricter first-write rule: activation
wires the SSR DOM, then updates only roots explicitly supplied by that write
(including live parent writes queued before the host upgraded).
Newer writes to a deferred host take precedence over queued SSR parent values.
Omitted text, attribute, conditional, and repeat roots retain their trusted SSR
output until state supplies those roots.

---

## Reactive update model

After hydration, each `TemplateInstance` stores a flat `targets: (Node | undefined)[]`
slot table of length `tx.length + a.length` (`0..T-1` for text nodes or raw-range
start comments, `T..T+A-1` for bound elements), plus an optional `raws` array
allocated only when the section contains raw HTML bindings. All static binding
metadata (`tx`, `a`, `dp`, `p`) stays shared on the compiled `TemplateBlockMeta`
rather than being copied into per-binding runtime wrapper objects. There is no
virtual DOM, no `querySelector`, and no diffing.

### Compiled dependency maps (`dp`) and flat slot dispatch

The compiler computes a per-section dependency map `dp` via an iterative
bottom-up / top-down fixed point across the component's block graph (respecting
`<for>` item-variable shadowing, recursive named `<for>` loops, empty SSR
text-only `<if>` bodies, and virtual repeat scroll-key/plan roots):

- `0 .. T-1`: text slot `s` (`instance.targets[s]`)
- `T .. T+A-1`: attribute slot `s - T` (`instance.targets[s]`)
- `T+A .. T+A+C-1`: conditional `ci = s - (T+A)` (toggle only)
- `T+A+C .. T+A+2*C-1`: conditional `ci = s - (T+A+C)` (toggle, and descend into `c.instance` if it remained the same mounted instance)
- `T+A+2*C .. T+A+2*C+R-1`: repeat `ri = s - (T+A+2*C)` (reconcile collection or virtual plan)
- `s < 0`: pure child-block descent (`k = ~s`: `0..C-1` active conditionals, `C..C+R-1` active repeat item instances), emitted in reverse document order so LIFO stack pushes visit children in forward document order with no 32-child limit.

Empty SSR text-only conditionals (`c.instance === undefined` with `block.h === ''`)
remain reachable through their negative child-descent slot until their first
reconciliation resolves them to an instance or `null`.

Authored non-observable roots (such as computed getters) are discovered lazily
once per host from `Object.keys(meta.dp)` and cached on the host as wildcard
roots (`$wc`), rather than building a per-instance `Map` across all live
bindings. Authored member lookup caches each constructor's prototype member
names once in a `WeakMap<Function, ReadonlySet<string>>` so repeated state
reads do not walk the prototype chain.

### Update flow

```
this.count = 5
  → @observable setter writes _count, requests an update for 'count'
  → the scheduler queues 'count' on $dirtyPaths and schedules a microtask
  → flush walks $dirtyPaths once (plus any cached wildcard roots once per flush)
  → iterative dispatch reads instance.meta.dp[root] directly:
      - patches local text/attr slots via instance.targets[slot]
      - toggles affected conditionals / reconciles affected repeats
      - pushes only active child instances whose negative descent slot appears in dp[root]
  → DOM is patched via direct .data / setAttribute / live property writes
```

Updates are coalesced via `queueMicrotask`. Multiple synchronous setter calls inside a single tick produce one DOM pass.
Pure-DOM component roots with at most 31 reactive roots (and no `{{{raw}}}` bindings, complex `:prop` bindings, or root custom elements that require per-key write-order isolation across throws or mid-batch disconnects) compile with a 31-bit root dirty-key bitmask (`bm: 1`): multi-key writes OR into a single integer on `$dp`, wildcard getters OR into the same mask, and the root patch runs in one pass with zero string comparisons or array allocations. Components with more than 31 roots, raw HTML, `:prop`, or root custom elements fall back automatically to string dispatch (`string | string[] | null` on `$dp`, storing a single key directly and promoting only on a second distinct key). The current batch is detached before applying it, so reentrant writes form a subsequent batch. A failed binding preserves only unprocessed paths and new writes, not an automatic retry of the failing path.

### Why this is fast

- `meta.dp[root]` is an O(1) static lookup shared across every instance of the component, compiled into integer bitmask guards (`bm: 1`) on eligible component roots.
- Structural changes (`<if>` toggle, `<for>` insert/remove) never invalidate or rebuild any per-instance dependency index (`$changeStructure()` is O(1)).
- Flat `instance.targets[slot]` eliminates per-binding JS wrapper objects, cutting JS heap and GC work on large lists and wide component trees.
- Pre-split `meta.p` path arrays and a dotless compiled-string fast path let hot bindings resolve single-segment roots without `indexOf('.')` scanning and traverse multi-segment paths without string slicing.
- Collection-only `<for>` updates rebind reused row scopes before DOM placement, dispatch through `row.meta.dp[itemVar]` when present (skipping outer-scope bindings while falling back to full updates on legacy v8 blocks omitting `dp[itemVar]`), and skip any reused row satisfying `Object.is(prevItem, nextItem)` (`fs: 3`, for primitives and objects alike, including deep paths, `:prop`, and nested `<for>`) in O(1) - including reusing cached keys on keyed `fs: 3` repeats without re-extracting the key property on verified unchanged rows or prefix/suffix slices. Replace the changed item object when a row's bound values or key property change. Legacy v8 blocks carrying `fs: 1 | 2` or omitting `fs` (e.g., rows whose subtree binds a native live form-control property to `itemVar` or a derived nested loop alias), unknown-to-known SSR transitions, partial-scope transitions, retries after a failed update, deferred-write SSR replays, full refreshes, shared collection-root descents, and virtualized `<for>` visible windows always reconcile.
- Eligible leaf `<for>` rows compile into monomorphic single-object specs (`_lf`) that clone a cached prototype element, walk whitespace/comment-free children directly via `.firstChild`/`.nextSibling`, write sole-child text containers via `textContent` on mount and in-place `Text.data` on updates (avoiding pre-inserted empty `Text` nodes), inline string/primitive-cache fast paths, and lazy-walk cold inner DOM slots bound exclusively to a repeat's compile-time `key` property instead of pinning their V8 wrappers on every row.
- Non-lazy `<if>` blocks without `<else>` that wrap a sole child leaf `<for>` fuse at compile time into a single gated leaf repeat (eliminating the empty wrapper block, extra `AotView`, and double patch pass), while proven sole-child non-virtual `<for>` blocks run anchorless (`beforeIndex = -1`) for single `container.textContent = ''` bulk clears.
- Contiguous newly created `<for>` rows (`>= 2` rows in positional mount/append or keyed middle/prepend runs) are coalesced into a single `DocumentFragment` insertion in forward document order, issuing one live `insertBefore` and preserving forward `connectedCallback()` ordering.
- Bitmask (`bm: 1`) and single-path dirty tracking need zero collection allocations.

---

## Repeat reconciliation (`<for>`)

Implemented in `packages/webui-framework/src/element/diff.ts`.

### Positional mode (default)

Every repeat matches items by array index:

1. Rebind the shared prefix of existing instances to the current items.
2. Append instances for any new tail.
3. Destroy instances in any excess old tail.

Repeated-root attributes are never inferred as keys. Duplicate values and
attributes are therefore safe, and attribute order has no effect on identity.
On reorder, reused instances keep local browser and component state at their
positions while bindings update to the new positional items.

### Explicit-key mode

`<for each="item in items" key="{{item.id}}"><x></x></for>` or
`<for each="item in items"><x key="{{item.id}}"></x></for>` compiles the
relative path `id` as an optional fifth repeat metadata field (specifying `key`
on both `<for>` and a child element fails with `invalid-for-key`). Direct
`<for key="...">` placement also supports multi-element bodies and `<if>`
branches without repeating `key` on each branch. `key="{{item}}"` compiles an
empty path and keys primitive items directly. `key` is compiler-only: it is
omitted from SSR HTML, client `h`, and attribute metadata. `data-key` is an
ordinary application attribute and has no identity semantics. Unkeyed repeat
bindings do not allocate key state.

Explicit keys must resolve to unique strings or finite numbers. The runtime
validates the complete next key set before changing DOM, scopes, or instances.
Stable order, append, and truncate use the positional fast path, which skips
re-placing reused rows and coalesces contiguous newly created tail rows into a
single forward `DocumentFragment` insertion after the repeat's live end
boundary. A real order change skips unchanged leading and trailing keys, maps
only the changed middle keys to old indices in one reusable map, computes a
longest increasing subsequence when surviving keys actually reordered so only
the minimum out-of-order subset moves, coalesces each contiguous run of newly
created middle/prepended rows into a single forward `DocumentFragment`
insertion (preserving forward `connectedCallback()` order), and clears the map
and scratch arrays afterward.
Eligible `fs: 3` rows whose item reference satisfies `Object.is(prevItem, nextItem)`
(with a known, settled scope and matching metadata) reuse their previously
verified cached keys without re-extracting the key path — both in the fused
same-length/deletion/swap fast path and in verified unchanged prefix/suffix
slices during key collection (including full refreshes, where bindings still
reconcile). Treat keyed `fs: 3` items and their key property as immutable
snapshots and replace the item object when its key changes; non-`fs: 3` rows
(such as live form-control rows or legacy v8 blocks) continue reading every key
on every reconciliation, including in-place mutations.
An unchanged prefix (or disjoint verified prefix/suffix subsequence) inherits
its prior uniqueness proof without populating the scratch map.
Connected DOM moves use atomic `ParentNode.prototype.moveBefore()` when
supported (with `WebUIElement.connectedMoveCallback()` preventing
`disconnectedCallback()`/`connectedCallback()` churn on moved WebUI elements),
falling back to `insertBefore()` with cross-shadow focus restoration on
browsers without `moveBefore()` (where custom elements still run disconnect and
connect callbacks).

Instances use stable binding-field shapes and share empty binding arrays.
Each instance's `nodes` array retains only its own root nodes (excluding
descendant root-repeat item ranges), while live boundaries for movement,
appending, and range scans are resolved iteratively from the instance tree via
`lastInstanceNode()` / `lastRepeatNode()` within the same DOM parent.
Single-node adopted ranges and two-node adopted ranges whose first node cannot
start a repeat range retain an exactly sized node array rather than a growable
backing store.
Client wiring and stylesheet-gated client mounts snapshot own-root `nodes`
before running the initial binding pass (including conditional and repeat
expansion) while detached; conditional and raw-HTML swaps maintain those
own-root snapshots in place without retaining removed repeat subtrees.
Repeat records retain no consumed marker ordinal or closing marker. Wiring and
relocation always supply the live container; disposal clears it rather than
rediscovering ownership from historical nodes.
Disposal clears all owned nodes, bindings, effects, and scopes; it
does not retain previous row generations.

Duplicate, invalid, or throwing key reads clear established identity, warn
once, and use positional reconciliation. A later valid update first reconciles
positionally and establishes fresh identity; subsequent updates can move by
key.

### SSR repeat reading

On initial hydration, `$hydrate`'s repeat phase walks `<!--wi-->` markers to
discover the rendered items, then runs `$hydrate` recursively on each item with
a scope frame that introduces the item variable. When the repeat collection is
present in client state, that frame is synchronized immediately. When the
collection is template-only and intentionally absent from bootstrap state, the
frame remains unknown and its SSR bindings are preserved during unrelated
updates. A later explicit collection reconciles the repeat normally; an
explicit empty collection removes the SSR items. The `<!--wi-->` markers are
then collected for deletion.

SSR item markers do not contain separate key values. When bootstrap collection
state exists and its length matches the hydrated instance count, hydration
derives typed keys by index from that collection. Missing state, a count
mismatch, or invalid keys leave identity unestablished, so the next valid
update reconciles positionally once before establishing fresh keys. This uses
the same invariant as repeat scope hydration: SSR HTML and bootstrap state
represent the same render.

---

## Conditional reconciliation (`<if>`)

The `<!--wc-->` start marker is the runtime anchor. On hydration:

1. Evaluate the condition tuple against the resolver. If truthy and an SSR marker pair exists, recursively `$hydrate` the content between the markers.
2. If falsy, the SSR pair already contains nothing the framework cares about. The closing marker is queued for removal; the opening marker is kept as the anchor.

On reactive flip:

- `false → true`: clone the block template under the anchor, wire it via the client-created path, run an immediate flush.
- `true → false`: tear down the existing `TemplateInstance`, remove its nodes, keep the anchor.

When a non-lazy `<if>` (without `<else>`) wraps a sole child leaf `<for>` with
no sibling static markup, bindings, refs, or events, the AOT client compiler
fuses them into a single gated leaf repeat (omitting the empty wrapper block).
During SSR hydration, `_ufc` unwraps the `<!--wc-->`..`<!--/wc-->` pair and
adopts any inner `<!--wr-->`..`<!--/wr-->` and `<!--wi-->` markers in place,
preserving full parity for both SSR-open and SSR-closed states; flipping the
condition to false forces repeat teardown (`_U` sentinel) even when collection
state is unknown or partial.

---

## Events

Three flavours:

- **Element events** (`@click="{handler(item.id, e)}"`, plus optional `.capture` / `.passive` modifiers and `$event` alias; `.` in `@event` attribute names is reserved for modifiers, so custom events use hyphens or colons rather than dots): wired during view finalization. The compiled metadata emits `eg` groups shaped as `[event, [[handler, argSpecs, targetIndex, usesEvent?]], flags?]`, where optional `flags` is a bitmask (`1` = capture, `2` = passive, `3` = both; omitted when `0` so unmodified events add 0 bytes). Consecutive bindings sharing `(event, flags)` are grouped unless doing so would reorder two listeners targeting the same target with different modifier flags, preserving authored `addEventListener` registration order. Hydration resolves `targetIndex >= 0` to the real element and retains the active scope frame so `argSpecs` resolve against the same repeat item or component state at dispatch time. Listeners attach to the bound element, so `event.currentTarget` is correct and `stopPropagation()` behaves as authored.

  Bindings are never delegated to the render root. Finalization runs once per block instance and the render root is shared across instances, so delegating would stack one listener per block on the same node and fire all of them per dispatch - O(N) for no reduction in listener count. It would also miss non-bubbling events (`focus`, `blur`, `mouseenter`, `load`, `error`, `toggle`, media) and app-defined events dispatched without `bubbles: true`, which no shipped event-name table can cover.
- **Root events** (`re` field): used for local `@event` (with optional `.capture` / `.passive` modifiers) on a component's top-level `<template shadowrootmode="open" @event>` or unwrapped Light DOM `<template @event>` wrapper. Emits individual `[event, handler, argSpecs, flags?]` tuples (same optional `flags` bitmask as `eg`, omitted when `0`) and attaches once to the **host element** (AOT target index `-1`). In Shadow DOM, the host observes events dispatched on the host itself and `composed` events crossing out of the shadow tree (`event.target` is retargeted to the host - use `event.composedPath()[0]`). In Light DOM, the wrapper is unwrapped (no inert `<template>` is rendered) and the host observes any bubbling event (or non-bubbling event such as `@focus.capture`) from descendant Light DOM nodes with `event.target` preserved, enabling 1-listener host delegation for repeated rows.
- **Global events** (`@window:<event>` and `@document:<event>` with optional `.capture` / `.passive` modifiers): only the exact `window:` and `document:` prefixes are reserved, leaving custom colon-namespaced events (such as `@cart:updated`) as ordinary element or root events. Valid on scripted component root `<template>` wrappers, `<if>` blocks (including `<if lazy>` and `<if>` inside `<for>`), and inner elements; emit into the owning section's `eg` table with target index `-3` (`host.ownerDocument.defaultView`) or `-2` (`host.ownerDocument`). Global listeners are tracked per host in a lazy `WeakMap` and keep local `AotListener` records free of extra fields. Unlike DOM-element listeners whose removal can wait for coalesced `$destroy()`, global listeners detach **synchronously** inside `disconnectedCallback()` when `!host.isConnected` (including during in-progress mounts/hydrations before `$r`/`cd`/`rp` publication), re-attach or migrate without duplicates on `connectedCallback()` (handling same-turn reconnects, cross-document `adoptNode()`/`<iframe>` moves, and `null` `defaultView` safely), and dispose deterministically on block teardown, failed mount/hydration, or `$destroy()`.

Each direct listener is also its removal record and shares dispatch code;
listeners do not allocate separate dispatch and removal closures. The view sizes
its listener storage from compiled binding counts. Listener cleanup is automatic.
`$destroy` (called from `disconnectedCallback` via a microtask, so repeat
reconciliation moves don't trigger teardown) removes everything wired during
`$mount`, including listeners on retained root DOM, while global listeners
detach synchronously on disconnect and re-attach on same-turn reconnect.

---

## CSS strategies

Three delivery modes are set by the compiler:

| Strategy | How it works |
|---|---|
| **Link** | Installs an external stylesheet resource |
| **Style** | Installs compiled CSS in a `<style>` element |
| **Module** | Starts with an SSR style fallback, then imports and adopts a shared `CSSStyleSheet` |

Compiler-ordered closures install resources once per Document or ShadowRoot.
Partial navigation, progressive streaming, and component assets share the same
required `componentStyles` catalog. Per-component CSS strategy overrides can mix
Link, Style, and Module resources in one build; `startRuntime({ styles })`
accepts either one style installer or an array of installers when strategies are
mixed. Single-strategy Shadow roots share constructable `CSSStyleSheet`s across
instances, while CSS trees that mix delivery strategies keep their resources in
ordered DOM `<link>` and `<style>` nodes so `adoptedStyleSheets` never overrides
later DOM rules. Module resources carry their CSS directly;
the catalog installs each specifier's import map once per owning Document
before importing it, then shares that load and parsed sheet across targets
in the same Document. A failed load is not cached for later calls.
Once bootstrap state is released with the style bridge installed, the
Document-owned validated catalog remains available for future mounts and the
serialized bootstrap catalog is discarded. Resource-only consumers without
that bridge retain their fallback catalog.

Client Shadow roots share Link resources per owning Document and resolved URL.
The sharing lookup uses the same effective asset base as native link
installation, so a change to the base cannot reuse a sheet from the old URL.
The first newly attached root to mount a stylesheet keeps its native link and
records whether that load is authorized: unredirected, not served by a service
worker, and successful. The next root promotes the authorized CSSOM of a loaded
link once into a constructable sheet, and every later root adopts it before its
template is appended. A root switches only while hidden by its loading guard,
never after it is visible. Roots whose cascade includes other author styles (a
template's own `<style>` or `<link>`, server-rendered or reused roots, and
Light descendants installing into a containing root) promote on first use
instead, so all instances of a component adopt the same sheet. A failed
authorization is remembered for the Document's response.

---

## Light DOM vs Shadow DOM

Unwrapped components follow the build fallback: Shadow by default, or Light with
`dom: "light"`. A sole bare top-level `<template>` explicitly selects Light and
is unwrapped; a sole top-level `<template shadowrootmode="open">` always selects
Shadow. Static `shadowrootdelegatesfocus`, `shadowrootclonable`,
`shadowrootserializable`, and `shadowrootreferencetarget="<id>"` attributes on
that top-level wrapper are preserved verbatim in SSR Declarative Shadow DOM and
rejected at build time if dynamically bound, duplicated, invalid, or placed
outside the wrapper. The effective result is surfaced as `meta.sd`:

- **Shadow DOM** (`meta.sd` truthy): SSR uses Declarative Shadow DOM.
  Client-created instances (including structural reconnect remounts) pass a
  shared `{ mode: 'open' }` constant when `meta.sd === 1`, or the pre-compiled
  `meta.sd` `ShadowRootInit` object directly to `attachShadow(...)`, with zero
  per-instance option allocation for SSR/client parity; per WebIDL, browsers
  without `referenceTarget` support ignore unknown dictionary members. Slot
  content stays in light DOM and projects through.
- **Light DOM**: SSR renders children directly into the host. Client-created
  instances populate the host. Authored/global CSS is installed in the owning
  Document or ShadowRoot, and native `<slot>` is rejected at build time.

`$mount` auto-detects:

- `this.shadowRoot` present → shadow DOM SSR.
- Children present and `meta.sd` not set → light DOM SSR.
- `meta.sd` set, no shadow root → shadow DOM client-created (existing children become slot content).
- Otherwise → light DOM client-created.

Style resources follow compiler-ordered closures and install once per Document
or ShadowRoot. A ShadowRoot is a closure cut point. For fresh client-created
ShadowRoots with no authored `<style>` tags or lazy Light-DOM style owners,
`Style`-strategy resources without `@import` (or escaped at-rules) promote once
per Document into a shared constructable `CSSStyleSheet` adopted via
`adoptedStyleSheets`; roots that mix authored `<style>` tags, lazy style owners,
or unpromotable CSS fall back to native `<style>` insertion before template
children to preserve SSR cascade order. Deferred `css: null` entries emitted by
buffered SSR are harvested on demand (`<head>` before `<body>`), before DOM
teardown (conditional/repeat, SPA route clearing, and structural reconnect),
and before conflict validation against later registrations.

---

## Performance instrumentation

`packages/webui-framework/src/lifecycle.ts` integrates with the [Performance API](https://developer.mozilla.org/en-US/docs/Web/API/Performance_API):

| Mark | When |
|---|---|
| `webui:hydrate:total:start` | First component begins hydrating |
| `webui:hydrate:entry` | Synchronously registered entry components finish Phase 1 hydration and flush |
| `webui:hydrate:total:end` | Full startup cohort (including initial `aotRoutes` Phase 2 batch) finishes |
| Measure `webui:hydrate:total` | Total wall-clock hydration time |

```typescript
window.addEventListener('webui:entry-hydrated', () => {
  // Entry shell components are hydrated and flushed while async route modules load.
});

window.addEventListener('webui:hydration-complete', () => {
  const entry = performance.getEntriesByName('webui:hydrate:total', 'measure')[0];
  if (entry) console.log(`Hydration: ${entry.duration.toFixed(1)}ms`);
});
```

When `startRuntime()` runs with `{ client, aotRoutes }`, activation proceeds in
two phases: Phase 1 synchronously activates and hydrates entry definitions
already registered in `aotRegistry`, flushes Phase 1 renders, and emits
`webui:hydrate:entry` / `webui:entry-hydrated` while keeping the SSR bootstrap
state lease, `staticHosts`, and `webui:hydration-complete` open across
`aotRoutes`. Route components whose classes or hosts arrive while initial route
loading is pending park cleanly without blocking render completion, and Phase 2
hydrates all newly loaded route components together in one atomic batch before
scheduling `staticHosts` and firing `webui:hydration-complete`.

The `webui:hydration-complete` event fires once after the full parser-startup
hydration cohort (including initial `aotRoutes`) settles. For lazy roots, the
cohort waits for the first intersection result: initially visible roots finish
first, while dormant roots do not keep the event open or redispatch it later.
Use `hydratedCallback()` for per-instance readiness.

---

## Performance characteristics

| Operation | Cost | Why |
|---|---|---|
| Initial hydration | O(bindings) | Single pass over compiled paths |
| Reactive update | O(affected) | Path index skips unrelated bindings |
| Conditional toggle | O(block size) | Create or destroy a block instance |
| Repeat reconciliation | O(items) | Positional scan; keyed map only for changed explicit-key order |
| Event wiring | O(events) | One-time during hydration |

### What the framework does NOT do

- No virtual DOM, no tree copy, no diff algorithm.
- No `innerHTML` on updates. Only `textContent` and `setAttribute`.
- No `querySelector` on updates. All node references are pre-resolved.
- No recursion in hot paths. Conditions evaluate on an explicit stack.
- No runtime template parsing. The compiler does all syntax work ahead of time.

---

## Module map

The public API entry (`@microsoft/webui-framework`) exports `WebUIElement`,
`observable`, `attr`, `flush`, `getSSRState`, `retainSSRState`,
`hydrationStart`, `hydrationEnd`, and `ComponentStyles` without registering DOM
listeners or scheduling work. `startRuntime(options?)` from the pure
`@microsoft/webui-framework/runtime.js` entry accepts
`{ client, styles, staticHosts, renderCompletion }`, registers the compiled AOT
client specs (`registerAotClient` from `aot/entry.client.mjs`), installs
selected CSS and host capabilities, enables authored definitions, and runs the
initial hydration batch. Streaming and visibility coordinators initialize
lifecycle tracking when selected, without making those coordinators
dependencies of ordinary rendering.

Declarations evaluated before startup wait without calling native
custom-element registration, even when compiled specs arrive meanwhile. Startup
runs after the application's static imports, including selected installers and
shared component chunks. Available declarations then register synchronously in
one completion cohort, so an early root cannot release shared SSR state before
the remaining roots consume it. Empty batches do not start hydration timing.
Missing specs keep a declaration pending. Authored pending definitions run
before fallback scriptless hosts, including when streaming demands the host
runtime. After startup, registering compiled specs completes pending
definitions and later declarations with registered specs activate immediately.

Build-time AOT client JS codegen is the default and sole client output for
`--plugin webui`. It compiles component templates, `<if>`, `<if lazy>`, and
`<for>` (including virtualized `<for>`) blocks into a split, zero-`eval`, strict
CSP and Trusted Types compliant ES module graph (`aot/entry.client.mjs`,
per-component `aot/components/<tag>.client.mjs`, per-style
`aot/styles/<id>.client.mjs`, per-lazy-region `aot/lazy/<slug>.client.mjs`
registered directly by its owning `aot/components/<owner>.client.mjs`, and
per-route `aot/routes/<slug>.client.mjs` + `aot/routes.client.mjs`, each with
`.d.mts`). Each component module imports
only its own helpers from `@microsoft/webui-framework/aot-runtime.js`, its
CSS style closure, and dynamic loaders for its own `<if lazy>` regions (so
`aot/entry.client.mjs` imports only entry-reachable components and never pulls
an app-wide lazy index onto startup). Bundlers deliver only the functions and
styles actually used on each route (with `WebUIRouter`'s `aotRoutes` option
loading per-route chunks on initial startup and soft navigation). The AOT
runtime preserves SSR marker adoption, Trusted Types template policy (`'webui'`
by default or configured via `startRuntime({ trustedTypes: trustedTypesPolicy(...) })`),
`w-hydrate` / `w-render` deferred hydration, progressive streaming `<boundary>`
activation, form-control preservation, CSS strategy installers, `$whenRendered()`
observation (auto-enabled by `<if lazy>` and `@microsoft/webui-framework/virtual.js`,
or explicitly via `startRuntime({ renderCompletion })`), and keyed `<for>`
reconciliation (with `Object.is` skipping, LIS, and `moveBefore()`).

In `packages/webui-framework/src`, `element.ts` owns the AOT custom-element
base (`AotElement` / `WebUIElement`), SSR bootstrap state loader, and
`startRuntime()`; `aot-runtime.ts` exports the monomorphic helpers imported by
generated `aot/*.client.mjs` modules; `static-hosts.ts` owns dormant scriptless
custom elements; `form.ts` exports `WebUIFormElement`; `virtual.ts` provides
the unified single-entrypoint AOT virtualizer; `lifecycle.ts` owns timing and
completion; and `element/` owns marker traversal, repeat reconciliation, lazy
region loading, styles, and binding helpers. Unused subsystems are stripped at
build time via the 9-bit `__WEBUI_FEATURES__` mask (`FEATURE_FOR=1`,
`FEATURE_RAW_HTML=2`, `FEATURE_CLIENT_MOUNT=4`, `FEATURE_STREAMING=8`,
`FEATURE_CONDITIONS=16`, `FEATURE_FORMS=32`, `FEATURE_HYDRATE=64`,
`FEATURE_LAZY=128`, `FEATURE_WORK_POLICY=256`; `FEATURE_ALL=511`).

Installation is idempotent. A pure API import cannot seal parser startup or
consume the one-shot SSR state. Package side-effect declarations must retain
the selected installer graph, while helper-only bundles omit renderer code.
The public entrypoint map is defined in the package manifest and documented
in the interactivity guide.

---

## Debugging

- Performance: `performance.getEntriesByName('webui:hydrate:total', 'measure')` after `webui:hydration-complete`.
- Per-component lifecycle: instrument `connectedCallback` / `disconnectedCallback` on a subclass.
- Marker layout: View Source on the SSR HTML. Repeat, conditional, and numbered raw-HTML ranges need matching end markers; mismatches almost always indicate a handler-plugin bug.
- Missing component spec: confirm `registerAotClient` from `aot/entry.client.mjs` was passed to `startRuntime({ client: registerAotClient, ... })` (and `aotRoutes: loadRouteAotClient` to `router.start(...)` for routed apps).
- A binding that does not update: confirm the property is `@observable` (not just a class field) and the path appears in the template.

---

## Where to look next

- `examples/app/todo-webui` — minimal SSR + interactivity example
- `examples/app/contact-book-manager` — repeat block reconciliation
- `examples/app/commerce` — larger composition, multiple components per page
- [Interactivity guide](https://microsoft.github.io/webui/learn/interactivity) — component-author view of the same machinery

## Defining sources

- [Parser metadata compilation](../crates/webui-parser/src/plugin/webui.rs),
  [AOT client codegen](../crates/webui-codegen-js/src/client/mod.rs),
  and [handler SSR markers](../crates/webui-handler/src/plugin/webui.rs).
- [AOT element and hydration runtime](../packages/webui-framework/src/element.ts),
  [AOT runtime helpers](../packages/webui-framework/src/aot-runtime.ts),
  [marker resolution](../packages/webui-framework/src/element/markers.ts),
  and [repeat reconciliation](../packages/webui-framework/src/element/diff.ts).
- [Framework tests](../packages/webui-framework/src/) and
  [browser hydration guide](../docs/build/hydration.md) for
  executable coverage and supported application behavior.
