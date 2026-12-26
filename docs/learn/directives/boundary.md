---
title: "Streaming boundaries"
description: "Mark regions that can become interactive early, then pace their HTML and state through a host-owned streaming response."
---

# Streaming Boundaries

`<boundary>` marks a complete region that WebUI can render, flush, and hydrate
before the rest of the response arrives. It is a compile-time directive and
does not create a DOM wrapper. Use it with a host's progressive streaming API
and the browser streaming coordinator; adding the directive alone does not
turn an ordinary render into a progressively hydrated response.

## Put boundaries where readiness changes

An entry can contain one component while that component owns the useful
checkpoint:

```html
<!-- index.html -->
<html>
  <head>
    <script type="module" async src="/index.js"></script>
  </head>
  <body>
    <ntp-page></ntp-page>
  </body>
</html>
```

```html
<!-- ntp-page.html -->
<main>
  <h1>{{title}}</h1>

  <boundary name="search-ready">
    <search-box query="{{query}}"></search-box>
  </boundary>

  <section class="feed">{{slowFeed}}</section>
</main>
```

The server reaches `search-ready` while rendering `<ntp-page>`. It can send
`<search-box>` for hydration before the remaining parent content arrives.
Do not add an outer boundary around `<ntp-page>`: boundaries cannot nest.
`resume` writes through the checkpoint; `advance` writes the following parent
content.

Load the coordinator before component registrations using
`startStreaming(options?)` from `@microsoft/webui-framework/streaming-runtime.js` so
unused spans, inline-style, and static-host code tree-shake cleanly (pure-HTML
scriptless out-of-order pages can use only a conditional
`@microsoft/webui-framework/dpu-fallback.js` import so browsers with native
`<template for>` support download no extra JavaScript):

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';
import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js';
import './ntp-page.js';
import './search-box.js';

// `streamingSpans` is required when <boundary> is declared inside a component
// like <ntp-page>; omit it for entry-document-only boundaries.
startStreaming({ spans: streamingSpans });
startRuntime();
```

The coordinator must load early with `async`, or an equivalent non-blocking
strategy, in `<head>`. To keep the application entry separate, use the
[coordinator asset integration](/build/hydration#separate-coordinator-and-application-assets).
Component registrations may arrive later; a boundary becomes interactive only
after the registrations it needs are available.

## Runtime occurrences

A declaration becomes an occurrence only when rendering reaches it. Boundaries
are allowed in:

- entry templates
- reusable component templates
- true `<if>` branches
- selected route content and outlets

False conditions and unselected routes produce no occurrence. A boundary is
not allowed in a `<for>` body, directly or through a component, condition,
route, or outlet reached from that body. The build fails with
`boundary-in-repeat`. A `<for>` may be wholly inside one boundary, and
boundaries before or after a `<for>` are valid.

The host receives the next occurrence as:

```text
{ instanceId, declarationId, owner, name, key, deferrable }
```

- `instanceId` identifies this occurrence in one response.
- `declarationId` identifies the compiled declaration.
- `owner` is the entry or component template that authored it.
- `name` is unique only within that owner.
- `key` distinguishes multiple static occurrences of one component-owned
  declaration when required.
- `deferrable` is `true` when the boundary sits in a Document TreeScope (Light
  DOM) HTML parent — in the entry document or inside Light-DOM component
  templates and routed `<outlet />` descendants, outside ShadowRoots — and can
  be deferred out of order via `advance()` and later resolved via `resume()` /
  `resume_current()` (`resumeCurrent()`).

## Fallback markup

By default, deferring a boundary without `<fallback>` via `advance()` emits an
empty Declarative Partial Updates marker placeholder (`<?marker>`) with no
visible markup until `resume()` / `resume_current()` (`resumeCurrent()`)
arrives. Place an optional direct `<fallback>` child inside `<boundary>` to
render placeholder HTML when the host defers the boundary with `advance()`:

```html
<boundary name="hero">
  <fallback>
    <div class="skeleton">Loading {{sectionTitle}}...</div>
  </fallback>
  <hero-card></hero-card>
</boundary>
```

- When deferred with `advance()`, WebUI emits the rendered `<fallback>` inside
  a Declarative Partial Updates placeholder and flushes the rest of the page
  shell immediately. Without `<fallback>`, deferring emits an empty marker
  placeholder.
- When resumed immediately in order (or rendered without streaming),
  `<fallback>` is skipped with zero overhead.
- `<fallback>` may contain static HTML, `{{bindings}}`, `<if>`, and `<for>`,
  but not nested `<boundary>`, `<fallback>`, `<route>`, `<outlet>`, `<if lazy>`,
  or WebUI component hosts.
- Add the boolean `defer` attribute (`<boundary name="hero" defer>`) when you
  want build-time verification that a fallback-free boundary is placed in a
  deferrable Document TreeScope (Light DOM) HTML parent.

### Keys for multiple static callsites

```html
<!-- result-card.html -->
<boundary name="result-actions" key="{{resultId}}">
  <result-actions result-id="{{resultId}}"></result-actions>
</boundary>

<!-- index.html -->
<result-card result-id="first"></result-card>
<result-card result-id="second"></result-card>
```

When one entry traversal reaches a boundary-bearing component from more than one
static callsite, that component's declaration must have a key. Independent
entries that each call the component once do not trigger this rule. At runtime
the key must resolve to a string or finite JSON number, and simultaneously live
occurrences of that declaration must have unique keys. `<for>` is not a source
of multiple boundary occurrences because boundary-bearing subtrees under its
body are rejected.

## Drive the response

Every host binding exposes the same operations:

| Operation | Result |
|---|---|
| `start(state)` | Bytes through the first occurrence, or a completed step |
| `resume(instanceId, state, mode)` | Bytes for only the targeted occurrence (inline in-order or out-of-order `<template for>` patch) |
| `resume_current(instanceId, mode)` / `resumeCurrent(instanceId, mode)` | Same as `resume`, reusing retained state without a state overlay |
| `advance()` | After a committed occurrence: next parent bytes; on a pending deferrable occurrence: emits its placeholder, parks it, and flushes onward; at `body_end` once all deferred occurrences resumed: emits terminal and closes `</body></html>` |
| `update(instanceId, patch)` | State-only bytes for a committed updatable occurrence (in-order or out-of-order) |
| `deferred_count()` / `deferredCount()` | Number of deferred occurrences still awaiting `resume` |

### In-order streaming

Write and flush each returned step before waiting for more data. Calling
`resume` while a boundary is pending streams it directly inline with zero
`<template for>` overhead:

```rust
let mut response =
    handler.stream_response(&protocol, &options, &mut writer)?;
let mut step = response.start(&initial_state)?;

while !step.done {
    step = match step.boundary.as_ref() {
        Some(boundary) => {
            let state =
                load_state(&boundary.owner, &boundary.name, boundary.key.as_ref());
            response.resume(
                boundary.instance_id,
                &state,
                BoundaryMode::Final,
            )?
        }
        None => response.advance()?,
    };
}
```

### Hybrid out-of-order streaming

When slow data should not block painting the rest of the shell or fast
boundaries, call `advance()` on a pending `deferrable` boundary to emit its
placeholder and park it, then call `resume()` or `resume_current()` in whatever
order backend work finishes once the shell reaches `body_end`:

```typescript
const session = protocol.streamResponse({ requestPath: req.url });
const inFlight = new Map<
  number,
  Promise<{ id: number; state: Record<string, unknown> }>
>();

let step = session.start(shellState);
res.write(step.bytes);

// Flush the full shell and kick off slow deferrable boundary fetches in parallel:
while (!step.done && step.boundary) {
  const b = step.boundary;
  if (b.deferrable) {
    inFlight.set(
      b.instanceId,
      loadBoundary(b).then((state) => ({ id: b.instanceId, state })),
    );
    step = session.advance(); // emits placeholder, parks b, flushes onward
    res.write(step.bytes);
  } else {
    // ShadowRoot-enclosed boundaries stream inline in-order:
    const state = await loadBoundary(b);
    step = session.resume(b.instanceId, state, 'final');
    res.write(step.bytes);
    step = session.advance();
    res.write(step.bytes);
  }
}

// Resolve deferred boundaries in any completion order:
while (inFlight.size > 0) {
  const { id, state } = await Promise.race(inFlight.values());
  inFlight.delete(id);
  step = session.resume(id, state, 'final');
  res.write(step.bytes);
}

// Emit terminal and close </body></html>:
if (!step.done) {
  step = session.advance();
  res.write(step.bytes);
}
res.end();
```

You can mix both modes in the same response: call `resume()` immediately for
fast or cached boundaries (inline, zero patching overhead) and `advance()` for
slow boundaries (deferred, patched out of order at the tail of `<body>`).
Scriptless pure-HTML deferred boundaries omit `<script>` and `<webui-hydrate>`
scaffolding altogether.

`update` is also valid after a boundary-only `resume` and before the next
`advance`. This lets the host flush a checkpoint, emit a state-only patch, and
then continue the parent or close the stream.

### Final or updatable

| Mode | Use when |
|---|---|
| `Final` | No later server state is needed |
| `Updatable` | Complete HTML should hydrate now and accept state later |

An update is a shallow projected state patch. It uses the component's normal
reactive `setState()` path. It does not insert markup, replace DOM, or rerun
hydration or `hydratedCallback()`.

## State at a suspension

WebUI freezes only the projected parent keys needed to continue, plus lexical
locals such as component attributes and selected route context. Resume state
overlays that frozen parent state. Resolution order remains:

1. lexical locals
2. state supplied to `resume`
3. frozen parent state

## Authoring rules

- `name` is required, static, non-empty, and unique within its owner. Supported
  `<boundary>` attributes are `name`, `key`, and boolean `defer`
  (`invalid-boundary-attribute`).
- Authored boundaries cannot contain another boundary, directly or through a
  component or runtime branch.
- A boundary-bearing subtree reached from a `<for>` body is rejected with
  `boundary-in-repeat`. A boundary may wrap a complete `<for>` or sit before or
  after one.
- A component-owned declaration reached from multiple static callsites in one
  entry traversal requires `key`.
- Do not place a boundary in component host children, `<svg>` / `<math>` foreign
  content, raw or inert elements, authored `<template>`, or table/select
  foster-parenting contexts.
- Out-of-order deferral (`advance()` on a pending boundary, `<fallback>`, or
  `defer`) requires a Document TreeScope (Light DOM) HTML parent outside
  ShadowRoots — entry `<body>`, entry `<if>`, inline `<route>` content, or
  Light-DOM component templates and routed `<outlet />` descendants. Pass
  `{ spans: streamingSpans }` (`@microsoft/webui-framework/streaming/spans.js`)
  to `startStreaming()` so enclosing Light-DOM layout shells hydrate early
  while direct-owner component spans park until their deferred boundaries
  resolve before `</body>`. Authoring `<fallback>` or `defer` directly or
  transitively inside a ShadowRoot fails the build with
  `boundary-not-deferrable` because `<template for>` patches in `<body>` cannot
  cross shadow boundaries. Boundaries inside ShadowRoots without `<fallback>`
  or `defer` remain valid for in-order `resume()`. Shadow DOM and Light DOM
  components *inside* a deferrable `<boundary>` are fully supported for
  out-of-order streaming.
- `<fallback>` must be a single, attribute-free direct child of `<boundary>`
  (`invalid-boundary-fallback`) and cannot contain component hosts, routes,
  outlets, lazy `<if>`, or nested boundaries.
- Never author `<webui-hydrate>` or the `data-ws*` attributes. WebUI owns them.

Invalid authoring fails the build with a stable diagnostic and actionable help.

## Production checklist

- Preserve HTTP backpressure and cap concurrent rendering sessions.
- Disable response buffering in proxies and CDNs where appropriate.
- Pass the request CSP nonce so generated record scripts are allowed.
- Declare reactive fields with `@observable` or `@attr` so WebUI can keep
  checkpoint state local. No projection manifest is required.
- Use `Final` unless later state is required.

See [Hydration](/build/hydration#progressive-streaming-hydration),
[Performance](/build/performance), and the
[integration guides](/build/integrations/) for host-specific examples.
