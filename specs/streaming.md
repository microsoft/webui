# Progressive response contract

This is the internal contract shared by the Rust handler, host bindings, and
browser coordinator. See [DESIGN.md](../DESIGN.md#progressive-streaming-hydration)
for the architectural boundary, the
[boundary guide](../docs/learn/directives/boundary.md) for authoring,
and the [hydration guide](../docs/build/hydration.md#progressive-streaming-hydration)
for browser integration. The [hydration contract](hydration.md) covers how
complete streamed ranges adopt their SSR DOM. Streaming HTML is opt-in;
normal rendering and JSON/NDJSON navigation do not acquire its records
or retained state.

Deploy matching compiler output, handler, and browser assets together. The
stream has one wire contract, with no version negotiation or legacy fallback.

## One host-driven session

The compiler places declarations in entry or component records. Only a
declaration reached by the selected route and evaluated branches becomes a
response-local occurrence. Boundaries cannot nest or execute inside a repeat;
a repeat inside a boundary completes within that boundary. An occurrence has
a build-local declaration ID and a gapless response-local instance ID. If a
component declaration can have multiple live occurrences, the author supplies
keys unique within that declaration.

`start(initialState)` writes the shell up to the first occurrence or through
terminal when none exists. `resume(instanceId, state, mode)` writes and
flushes **only** the targeted occurrence and its checkpoint.
`resume_current(instanceId, mode)` (exposed as `resumeCurrent` in Node/WASM)
commits the occurrence against the session's retained state without merging a
new state payload.

The [prepared server locale](i18n.md#server-ownership-and-escaping) is fixed
when opening a localized response, even when the first use occurs after a
suspension. Losing the host's cache entry or rebasing state cannot change it.
Reject `$webui.i18n` in `start`, `resume` and `update` before applying the
input. The caller can retry the pending step with ordinary arguments and
request metadata. No state tape is pinned for the sake of translations.

The same session supports both zero-overhead in-order streaming and
out-of-order Declarative Partial Updates (DPU) within one response:

- Calling `resume(pendingId, state, mode)` / `resume_current(pendingId, mode)`
  while `pendingId` is at the live shell cursor streams the boundary **in-order
  inline** with zero `<template for>` or placeholder overhead.
- Calling `advance()` after a committed in-order boundary writes following
  parent bytes until the next occurrence or `body_end`.
- Calling `advance()` while a `deferrable` boundary is pending **defers** it:
  the handler emits `<?marker name="wb{id}">` (no fallback) or
  `<?start name="wb{id}">...fallback...<?end>` (when `<fallback>` was
  authored), parks only that occurrence's compact frame coordinates and lexical
  scope (no full-state clone and no DOM buffering), skips its body, and
  continues flushing the shell until the next boundary or `body_end`.
- Out-of-order deferral requires a Document TreeScope (Light DOM) HTML parent
  outside ShadowRoots — entry `<body>`, entry `<if>`, inline Document-scoped
  `<route>` content, or Light-DOM component templates and their routed
  `<outlet />` descendants (components *inside* a deferred boundary, whether
  Shadow DOM or Light DOM, hydrate normally when patched).
  Boundaries inside `<svg>` / `<math>` are rejected at compile time; boundaries
  authored with `<fallback>` or `defer` directly or transitively inside a
  ShadowRoot are rejected at compile time (`boundary-not-deferrable`) because
  `<template for>` patches appended to `<body>` cannot cross shadow boundaries.
  Boundaries inside ShadowRoots without `<fallback>` / `defer` remain valid for
  in-order `resume()`, and attempting to defer them via `advance()` fails before
  writing a byte without poisoning the session.
- When a deferred boundary sits directly inside a Light-DOM component template,
  that direct owner's span completion record (`kind: 3`) carries
  `pendingDeferred: N` and its deferred `<template for="wb{id}">` patches carry
  `enclosingSpanInstanceId` (omitting scriptless mode so the owner can settle).
  `streaming/spans.js` parks only that direct owner while decrementing enclosing
  ancestors' `openChildren`, so enclosing Light-DOM layout shells (for example a
  routed `<outlet />` shell) hydrate early as soon as shell + fallback markup
  arrives. Each deferred boundary activates its inner roots immediately via
  `enclosingSpanInstanceId` bypass and merges its resolved state into the parked
  owner, which hydrates once its final deferred boundary commits before `</body>`.
- If deferred occurrences remain when the shell reaches structural `body_end`,
  the handler flushes any `body_inject` / `$webui.bodyEnd` HTML and pauses
  before terminal (`boundary: None, done: false`). Deferred occurrences are
  then resolved in **any completion order** via `resume(id, state, mode)` or
  `resume_current(id, mode)`, releasing each parked occurrence immediately on
  commit. Once `deferred_count == 0`, a final `advance()` emits the terminal
  record and closes `</body></html>` (`done: true`).

`update(committedUpdatableId, state)` writes a markerless state record for any
previously committed updatable occurrence (in-order or out-of-order); it never
rerenders its HTML. `Final` releases roots after hydration, while `Updatable`
retains them until terminal. A session has one driver. Wrong step or wrong
occurrence fails before writing that step; updates require object-valued state.
Once a transport write fails, previously committed bytes cannot be rolled back
or repackaged as a successful response.

The continuation retains only the parent-state projection reachable from the
entry and the request's matched route chain (bounded per matched route to
4,096 top-level keys under component-scoped state projection), plus lexical
scope, not the entire original state or unmatched sibling routes. Matched
routes also retain the client hydration declarations of `pending` and `error`
navigation boundary components for their navigable descendant subtree so
navigation UI can mount before or without a successful partial fetch. Roots
required by server rendering or by a whole-value hydration declaration stay
intact. For roots needed only by template event arguments, the parked state
keeps the selected fields, including paths a later resume can open in a
deferred region. Passing a whole argument keeps its whole value. If a matched
route can generate a host whose plugin reads route-component state, the
continuation retains the full request state so the plugin's host-attribute
hook sees every top-level value. An unmatched top-level route never widens the
snapshot. The built-in WebUI plugin does not read route-host state.

A resume replaces each supplied top-level root and keeps omitted roots. A
state-only update is independent: it does not change the frozen inputs to a
future resume or advance. Resolution
within a resumed occurrence checks lexical locals, the supplied resume
state, then frozen parent state. Independent host bindings return writable
segments rather than requiring callers to own a Rust writer. A separate
versioned NDJSON API-proxy control stream drives this same session through
the CLI; its `start`/`resume`/`update` commands are **not** browser hydration
records. See the [CLI reference](../docs/reference/cli/index.md).

## Browser record wire

The handler emits one inert JSON payload script followed by a
`<webui-hydrate>` sentinel for each record. The only browser wire shape is
the unversioned four-element array
`[recordSequence, kind, target, payload]`:

| `kind` | Meaning | `target` |
| --- | --- | --- |
| `0` | Final checkpoint | Boundary instance ID (`0..511`, unique per response) |
| `1` | Updatable checkpoint | Boundary instance ID (`0..511`, unique per response) |
| `2` | State update | Previously committed updatable boundary ID |
| `3` | Completed generated component span | Span instance ID, a separate namespace |
| `4` | Terminal | `0` |

The sequence starts at zero and increases by one for **every** emitted record
in wire arrival order, including updates, span completions, and out-of-order
patches. Boundary IDs are gapless at discovery time (`0..MAX_BOUNDARY_OCCURRENCES-1`,
max 512) and may commit in any order; the browser coordinator enforces O(1)
range and duplicate checks using a 64-byte `Uint32Array(16)` bitset. Span IDs
occupy their own namespace.

For deferred out-of-order patches emitted at the tail of `<body>`, the handler
writes:

1. **Hoisted preload links** immediately *before* `<template for="wb{id}">` so
   Blink's `HTMLPreloadScanner` (which skips inside `<template for>`) discovers
   them immediately: document-scope `<link rel="preload">` and
   `<link rel="modulepreload">` hints move verbatim ahead of
   `<template for="wb{id}">` (preserving any authored `nonce` without injecting
   new ones), while document and Shadow DOM `<link rel="stylesheet">` tags stay
   in place inside `<template for="wb{id}">` to preserve CSS cascade order and
   emit a deduplicated `<link rel="preload" as="style">` sibling (copying fetch
   attributes and attaching the response CSP nonce only for compiler-generated
   `data-webui-resource` stylesheets). `<noscript>` and other HTML raw-text
   scopes are treated as opaque.
2. **Interactive patch**:
   `<template for="wb{id}"><!--wb:{id}-->...HTML...<!--/wb:{id}--><script type="application/json" data-webui-boundary>[seq, kind, id, payload]</script><webui-hydrate></webui-hydrate></template>`
   (omitting `enclosingSpanInstanceId` for entry/inline-outlet boundaries, or
   carrying `enclosingSpanInstanceId` when resolving a deferred slot inside a
   parked Light-DOM component span).
3. **Scriptless pure-HTML patch** (`BoundaryMode::Final` with zero WebUI
   component hosts and no virtual SSR seeds):
   `<template for="wb{id}">...HTML...</template>\n`, omitting `<!--wb:{id}-->`,
   `<!--/wb:{id}-->`, `<script data-webui-boundary>`, and `<webui-hydrate>`
   entirely (and not consuming a `recordSequence`). Both interactive and
   scriptless deferred patches terminate with `</template>\n` so non-DPU HTML
   parsers immediately append a following sibling text node when `</template>`
   closes.

In Chrome/Edge 150+ (`'htmlFor' in HTMLTemplateElement.prototype`), the browser
patches `<template for="wb{id}">` natively in the HTML parser with zero JS
fallback bytes loaded, zero allocations, and zero `MutationObserver`s. For
pure-HTML scriptless out-of-order pages, browsers supporting native DPU require
0 B of JavaScript and non-DPU browsers can conditionally import the standalone
`@microsoft/webui-framework/dpu-fallback.js` leaf module (~1.4 KB brotli). For
interactive streaming, applications start the coordinator with pure-ESM
`startStreaming(options?)` from `@microsoft/webui-framework/streaming-runtime.js`
(opting into `streaming/spans.js`, `streaming/styles.js`, and
`streaming/static-hosts.js` independently). In browsers without native
`<template for>` (Firefox, Safari), the coordinator defines `<webui-hydrate>`
immediately so in-order streams hydrate with zero extra network fetches or
fallback dependency. A lightweight body watcher lazily imports
`streaming-dpu-fallback.js` only when a deferred `<template for="wb...">` patch
arrives, temporarily pausing queue draining (and deferring `DOMContentLoaded`
truncation checks) until the fallback loads, adopts pending templates, and
reorders any unconsumed sentinels by wire `recordSequence`. Once loaded, the
fallback indexes `<!--?marker name="wb...">` / `<!--?start name="wb...">` /
`<!--?end-->` bogus comments lazily in a single `TreeWalker` pass and operates
with O(1) `MutationObserver` instances across the whole document (one `body`
observer plus at most one reused tail observer for a split interactive
`<template>`): interactive templates adopt once their trailing `<webui-hydrate>`
or closing `</template>\n` arrives, while scriptless templates always wait for
closing `</template>\n` (or `DOMContentLoaded` / terminal flush) before running
`prepareFragment` so network chunk splits mid-element or mid-Declarative-Shadow-DOM
never detach an open parser node. It attaches Declarative Shadow DOM (forwarding
`shadowrootreferencetarget`) and revives scripts inside the adopted fragment,
drains pending observer records ahead of subsequent top-level sentinels, and
disconnects cleanly on terminal or halt. When `streaming-runtime.js` finishes loading
after out-of-order patches have already landed in the DOM, the initial
synchronous upgrade batch is sorted by wire `recordSequence` in O(N) before
draining so `stateRef` deltas resolve strictly in wire order. Checkpoints attach
to compiler-owned range markers in the parsed DOM, not selectors or
document-wide searches. State updates and terminal have no range markers. A
completed span can activate eligible children before its enclosing component has
finished, without relaxing the usual parent hydration barrier for unrelated
roots.

Each checkpoint carries the boundary-local state and the additive style,
style inventory, route, and compact `staticHosts` information required after
earlier records (never interpreted `"templates"` JSON or template `"inventory"`
bitstrings for `--plugin webui`; FAST plugins retain `<f-template>` strings).
Already-published global metadata is not overwritten. The range end comment
must immediately precede the JSON script. Only Module CSS emits a batched
import map for newly available, unrendered components, after the JSON and
before the hydration sentinel. The style catalog supplies definitions for
future instances, including components already rendered.

An inline (`Style` strategy) boundary or enclosing parent span may send
`css: null` for a resource whose compiler-owned `<style data-ws-style>` was
written in the same range. The style's `data-webui-resource` is the exact
catalog key, which can identify an ordered bundle rather than a single
component. Source ownership is coordinated across open spans and boundaries so
each resource receives at most one `data-ws-style` marker per streaming
response; once a record delivers that definition or another open range claims
the marker, later SSR copies keep their CSS without `data-ws-style`.
Only static ShadowRoot installations with compiler-proven HTML placement
throughout their enclosing component scopes qualify. Generated hosts and
shared named repeat bodies lack that proof. Styles from outside the current
range, styles the browser cannot be guaranteed to see, and text changed by
HTML escaping or normalization retain their full definitions.
Before style registration, activation, or style-inventory publication, the
coordinator resolves these promises with one bounded forward range-local walk
and removes the source marker once it copies the text. Missing sources fail the
stream with the unresolved keys; exhausting the scan budget is reported
separately. The catalog retains only the CSS text and metadata, not the
source nodes; removing the original SSR hosts does not affect later mounts.

Buffered SSR (`#webui-data`) may likewise emit `css: null` for static `Style`
resources already rendered in `<head>` or in compiler-proven live ShadowRoots
within the document. The client harvests those inline `<style>` elements lazily
(checking `<head>` before `<body>`), before removing conditional/repeat,
route, or structural reconnect subtrees, and before validating a conflicting
non-null registration. Standalone partial and component-asset payloads
continue to carry full definitions.

A range payload may use `stateRef` pointing to the **most recent non-empty
range record** in the same response plus a top-level `stateDelta`, instead of a
full `state`, whenever the reference reuses unchanged keys from that prior
record without leaking partial narrow shapes or stale values. Empty `{}` or
stateless range records (for example an enclosing layout-shell span before
deferred tail patches) do not overwrite that single retained reference base, so
out-of-order deferred patches can reference the prior non-empty snapshot while
keeping browser retention strictly O(1) (at most one snapshot). Any non-empty
range record (complete `state` with at least one key, or a resolved `stateRef`
record) replaces the retained base with its own sequence and resolved state,
releasing earlier snapshots immediately; references to superseded earlier
sequences fail the stream. Whole keys present in the referenced record are
inherited directly; newly required whole keys, top-level keys modified since
the referenced record, and narrow event-read keys whose shape changed or was
not inherited are written in `stateDelta` (replacing any prior value at that
top-level key). Non-subset whole-key reuse (including `Full` followed by
projected keys) is gated so prior unrequested keys are retained only when the
saved shared bytes exceed the retained extra bytes; unrequested partial narrow
keys are never carried forward. When no unchanged key is inherited, the record
emits complete projected `state`.
The browser resolves a new state object before activation; missing, forward,
superseded, unknown, or malformed references fail the stream. Updates are
independent patches and never overwrite or become a range-state reference base. The update surface
preserves authored state and adds the committed resources' template state
keys, so bindings without authored fields can react to updates without
inflating initial hydration state. Narrow event reads still apply outside
the whole-key surface. Boundary state is not published as global application
state.

At the structural `body_end`, after the response tail and any body
injection, the handler writes exactly one markerless empty terminal
`[nextSequence, 4, 0, {}]` and flushes. The browser releases response-local
references and retained updatable roots; it emits successful hydration
completion only after queued records and pending activation are accounted
for. Readers tolerate unknown terminal payload fields but do not accept
another record after terminal. `JSON.parse` rejects truncated payloads; the
tuple-shape gate rejects incompatible envelopes. Ordering, target, range,
and state errors fail closed. A document that finishes parsing before
terminal is truncated, not complete. Error cleanup is bounded and must not
turn an incomplete stream into a successful hydration event.

## Delivery and resource ownership

The host owns request pacing, backpressure, cancellation, concurrent-session
limits, and propagation of writer failures. A transport flush hands bytes
to the HTTP layer; it does not guarantee an intermediary delivered them.
The browser coordinator is an explicitly imported, single ordered commit
queue with bounded work and retained state, not a separate observer/timer per
record. Script nonces are request-specific and must agree with the host's CSP.
Ordinary non-streaming output remains independent of this protocol.

## Defining sources

- [Rust session and step ordering](../crates/webui-handler/src/streaming/session.rs),
  [record serializer](../crates/webui-handler/src/streaming/checkpoint.rs),
  and [writer/backpressure adapter](../crates/webui/src/streaming.rs).
- [Browser tuple and kind definitions](../packages/webui-framework/src/streaming-protocol.ts),
  [coordinator validation](../packages/webui-framework/src/streaming-coordinator.ts),
  and [range-state references](../packages/webui-framework/src/streaming-record-state.ts).
- [Browser pipeline tests](../packages/webui-framework/src/streaming-pipeline.test.ts)
  and [server streaming tests](../crates/webui-handler/src/streaming/session.rs)
  are executable compatibility checks; exact limits and error codes belong
  with these sources rather than this overview.
