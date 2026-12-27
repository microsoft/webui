# Virtualized list and grid contract

This internal reference defines the complete, single-phase contract for
build-time-planned, strictly tree-shakeable virtualized lists and uniform 2D
grids across `webui-parser`, `webui-protocol`, `webui-projection`,
`webui-handler`, native host bindings (Rust, C FFI, Go, .NET, Dart, Node,
WASM), and `@microsoft/webui-framework/virtual/*`.

[DESIGN.md](../DESIGN.md) owns the overarching system boundaries;
[hydration.md](hydration.md), [projection.md](projection.md),
[streaming.md](streaming.md), and [client-delivery.md](client-delivery.md)
define the shared template, state-projection, streaming, and delivery
contracts that virtualization composes with.

All capabilities, invariants, and verification gates in this specification ship
together in **one release**. There is no partial phase, legacy compatibility
mode, or deferred memory/accessibility gate.

---

## Design principles and hard invariants

1. **Zero cost for non-virtualized applications.** Pages and components without
   virtualized `<for>` loops pay **0 B** (raw, minified, and gzip) on the
   default `buffered` runtime bundle, **0 B** in `#webui-data` and protobuf
   wire payloads, and **0** runtime branches on ordinary `<for>` reconciliation.
2. **Optimize client memory first (Blink C++ + V8 heap + ArrayBuffer).**
   Retained DOM nodes, `LayoutObject`s, `AXObject`s, and JS bindings scale with
   the visible viewport (`O(K + L)`), never with total dataset size `N`.
   Separate budgets govern Blink C++ memory, V8 JS heap, and flat typed-array
   backing stores.
3. **Logical order equals DOM order at every frame.** Rendered rows, leased
   interaction islands, sticky section headers, and compiler-proven pure-flat
   reused nodes always appear in strictly ascending logical order in the DOM.
4. **Build-time semantics over runtime heuristics.** Container validation,
   host-valid spacer tags, scroll-root resolution, row purity proof, and
   compact plan lowering are computed once in `webui-parser`, never discovered
   by scanning the live DOM at runtime.
5. **Explicit opt-in browser activation (mirroring `streaming-runtime.js` and
   `lazy-hydration.js`).** Applications that use virtualization import only
   the exact `@microsoft/webui-framework/virtual/*` subpath(s) they need before
   `startRuntime()`. Applications that do not import them bundle zero
   virtualization bytes and degrade safely without crashing.
6. **State, fetching, and caching remain application-owned.** Virtualization
   never bakes a network client, cursor engine, or LRU cache into the compiler,
   `webui-handler`, or host bindings.
7. **Normal HTML, strict CSP, and accessibility are first-class.** Windowed
   Rust SSR renders usable HTML with JS disabled, complies with strict
   `style-src 'nonce-...'` and Trusted Types policies without `'unsafe-inline'`,
   adopts in place with zero remounts, and preserves keyboard focus, IME,
   popovers, and Windows Edge + Narrator reachability.

---

## Authoring grammar and real-world scenarios

### Keeping the AI and author surface minimal

Virtualization extends `<for>` rather than introducing a second loop directive
or wrapper component. The common case requires **one attribute** on `<for>`
plus the existing compiler-only `key="{{item.id}}"` on the row element:

```html
<div class="history-list">
  <for each="entry in entries" virtual-row-size="44">
    <history-row key="{{entry.id}}" title="{{entry.title}}" url="{{entry.url}}"></history-row>
  </for>
</div>
```

#### Why `virtual-*` instead of `virtualization-*`

Every virtualization attribute shares one unambiguous `virtual-*` prefix:

- **Namespace clarity without token bloat:** `virtual-*` cannot collide with
  HTML, ARIA, SVG, or future `<for>` attributes, while avoiding verbose names
  like `virtualization-estimate-size` or `virtualization-scroll-root` that
  inflate templates and hurt AI authoring accuracy (`docs/ai.md`).
- **No redundant mode flags:** There is no `virtual="true"` or `layout="grid"`
  attribute. Presence of `virtual-row-size` or `virtual-estimate-size` opts a
  `<for>` into virtualization; presence of `virtual-column-size` selects 2D
  uniform grid mode at compile time.
- **Fail-fast coherence:** Any other `virtual-*` attribute or `@virtual-range`
  without a sizing attribute (`virtual-row-size` or `virtual-estimate-size`) is
  a compile-time error, and supplying both sizing attributes is a compile-time
  error.

### What `virtual-scroll-root` is for (and when to omit it)

By default (**omit `virtual-scroll-root`**), the **immediate parent element**
of `<for>` is the scrollport. That covers roughly 90% of virtualized lists
(scrollable `<div>`, `<ul>`, `<section>`, or component panel containing only
the repeated rows).

Use `virtual-scroll-root` **only** when the element whose `scrollTop` /
`scrollLeft` and viewport rect control visibility is **not** `<for>`'s direct
parent:

- **`virtual-scroll-root="#id"`**: Names a static ancestor element in the **same
  template section** (validated at build time so typos fail fast, and resolved
  at runtime by walking ancestors across ShadowRoot boundaries via `nodeType === 11`
  and `.host`). Use this when structural HTML sits between the scrolling
  container and `<for>`, such as:
  - a scrollable `<table>` where `<for>` lives inside `<tbody>` while an outer
    `<div id="table-scroll">` scrolls both `<thead>` and `<tbody>`, or
  - a shared scroll pane holding a non-virtualized header/summary banner above
    the virtualized `<ul role="list">`.
- **`virtual-scroll-root="window"`**: Binds visibility to the document viewport
  (`document.scrollingElement` / `window`). Use this for full-page scrolling
  feeds, catalogs, search result pages, or lists whose outer scroll container
  lives outside the component's own template.

### Complete attribute, event, and helper surface

| Surface | Placement | Required? | Purpose |
| --- | --- | --- | --- |
| `virtual-row-size="<length>"` | `<for>` | One of `row-size` or `estimate-size` | Fixed row pitch as a positive CSS length (bare number = `px`, or `px`, `rem`, `em`, `lh`, `vh`, etc.). Mutually exclusive with `virtual-estimate-size`. |
| `virtual-estimate-size="<length>"` | `<for>` | One of `row-size` or `estimate-size` | Estimated row pitch (CSS length: `px`, `rem`, `em`, `lh`, etc.) for measured variable-height rows (`virtual/measured.js`). Mutually exclusive with `virtual-row-size`. |
| `key="{{item.id}}"` | `<for>` or row root element (not both) | **Required** on virtualized `<for>` | Compiler-only stable identity (string or finite number) for keyed retention, leases, SSR adoption, and `$scrollToKey`. |
| `virtual-scroll-root="#id" \| "window"` | `<for>` | Optional (default: immediate parent) | Identifies the scrollport when it is an ancestor above the immediate parent, or the document window. |
| `virtual-anchor="start" \| "end"` | `<for>` | Optional (default: `"start"`) | `"end"` pins timelines/logs to the bottom with auto-follow, scroll-up detach, bottom reattach, and prepend anchor preservation. |
| `virtual-count="{{total}}"` | `<for>` | Optional (enables sparse mode) | Total logical item count when the client/SSR holds only a bounded slice (`O(K)` heap and SSR). |
| `virtual-start="{{offset}}"` | `<for>` | Required with `virtual-count` | 0-based global index of `collection[0]` within `0..total`. |
| `@virtual-range="{onRange(e)}"` | `<for>` | Required with `virtual-count` | Notifies the component when the active/prefetch index window shifts so app code can fetch or slice the requested range. |
| `virtual-column-size="<length>"` | `<for>` | Optional (enables 2D grid) | Fixed column pitch as a positive CSS length (`px`, `rem`, `em`, `vw`, etc.); selects `virtual/grid.js` at compile time. Requires `virtual-row-size` and `virtual-columns`. |
| `virtual-columns="{{colCount}}"` | `<for>` | Required with `virtual-column-size` | Dynamic or static column count per row for a row-major 2D uniform grid. |
| `virtual-overscan="<n>"` | `<for>` | Optional (default: velocity-aware) | Explicit non-negative integer row overscan override (`0..=64`). Rarely needed. |
| `virtual-ssr-count="<n>"` | `<for>` | Optional (default: `40` for resident 1D, full slice for sparse 1D, `12` row tracks for 2D grids) | Explicit server-only SSR row cap (`0..=1000`). Unrendered rows fold cleanly into spacer height (`bottomPx`, or `topPx` when `virtual-anchor="end"`). Use `0` to emit only inert spacers during SSR. Zero client runtime bytes. |
| `virtual-sticky` | Direct-child heading row inside resident 1D `<for>` | Optional | Keeps the active preceding section heading pinned via native CSS `position: sticky` in exact logical DOM order (no cloned overlay). Resident mode only (rejected in sparse mode, `table-body`, and 2D grids). |
| `$scrollToKey(key, opts?)` / `$scrollToIndex(index, opts?)` | `TemplateElement` method (added by `virtual/fixed.js`) | Imperative helper | Scrolls to, materializes, and optionally focuses a logical item for source-backed Find, deep links, jump-to-unread, and keyboard jumps. |

### Scenario guide: when and why to use each attribute

#### 1. Fixed-height list (`virtual-row-size`)

**When to use:** Every row shares one known CSS pixel pitch—browser History,
Downloads, Settings rows, Command Palette, Email/Inbox rows, File Explorer.
Pulls **only** `virtual/fixed.js` (zero `ResizeObserver`, zero Fenwick tree).

```html
<!-- inbox-list.html -->
<div class="inbox-viewport" role="listbox" aria-label="Messages">
  <for each="msg in messages" virtual-row-size="52">
    <mail-row key="{{msg.id}}" role="option"
      subject="{{msg.subject}}" sender="{{msg.sender}}"
      ?data-unread="{{msg.unread}}">
    </mail-row>
  </for>
</div>
```

#### 2. Variable-height measured list (`virtual-estimate-size`)

**When to use:** Row height varies with text wrapping, media cards, code
blocks, or expandable details—News/Activity feeds, Search results, Comment
threads. Pulls `virtual/fixed.js` + `virtual/measured.js`.

```html
<!-- activity-feed.html -->
<div class="feed-viewport" role="feed" aria-label="Activity">
  <for each="post in posts" virtual-estimate-size="148">
    <feed-card key="{{post.id}}" role="article"
      author="{{post.author}}" body="{{post.body}}">
    </feed-card>
  </for>
</div>
```

#### 3. Shared outer scroller, tables, and page scroll (`virtual-scroll-root`)

**When to use:** `<for>`'s direct parent is structural markup (`<tbody>`, `<ul>`
under a scrolling header) or the document itself scrolls.

```html
<!-- audit-table.html: <tbody> cannot own the scrollport independently of <thead> -->
<div id="audit-scroll" class="table-scroll">
  <table class="fixed-table">
    <thead>
      <tr><th>Time</th><th>Actor</th><th>Event</th></tr>
    </thead>
    <tbody>
      <for each="row in events" virtual-row-size="36" virtual-scroll-root="#audit-scroll">
        <tr key="{{row.id}}">
          <td>{{row.time}}</td><td>{{row.actor}}</td><td>{{row.summary}}</td>
        </tr>
      </for>
    </tbody>
  </table>
</div>
```

```html
<!-- shared-header-feed.html: hero header and list scroll together -->
<div id="page-scroll" class="scroll-pane">
  <section class="hero-banner"><h1>{{title}}</h1></section>
  <ul class="item-list">
    <for each="item in items" virtual-row-size="48" virtual-scroll-root="#page-scroll">
      <li key="{{item.id}}">{{item.name}}</li>
    </for>
  </ul>
</div>
```

```html
<!-- catalog-page.html: full-page browser window scrolling -->
<ul class="catalog-list">
  <for each="product in products" virtual-estimate-size="220" virtual-scroll-root="window">
    <li key="{{product.sku}}"><product-tile title="{{product.title}}"></product-tile></li>
  </for>
</ul>
```

#### 4. Bottom-anchored chat transcript and live logs (`virtual-anchor="end"`)

**When to use:** Copilot/Teams chat transcripts, live build logs, or diagnostic
consoles that open at the latest message, follow new appends automatically,
stop auto-scrolling when the user scrolls up to read history, reattach on
returning to the bottom, and keep the reading viewport anchored when older
messages prepend at index `0`.

```html
<!-- chat-transcript.html -->
<div class="transcript" role="log" aria-live="off">
  <for each="turn in turns" virtual-estimate-size="96" virtual-anchor="end">
    <chat-turn key="{{turn.id}}" role="{{turn.role}}" text="{{turn.text}}"></chat-turn>
  </for>
</div>
```

#### 5. 100k–10M+ sparse / server-windowed datasets (`virtual-count` + `virtual-start` + `@virtual-range`)

**When to use:** Enterprise logs, huge cloud mailboxes, or database browsers
where holding `N` items in browser memory or serializing `N` items during SSR
is unacceptable. Keeps SSR HTML, `#webui-data`, V8 heap, and Blink C++ strictly
`O(K)`. Pulls `virtual/rail.js` automatically so scrollbars remain accurate past
8M px.

```html
<!-- telemetry-logs.html -->
<div class="log-viewport">
  <for each="row in windowRows"
    virtual-row-size="28"
    virtual-count="{{totalRows}}"
    virtual-start="{{windowStart}}"
    @virtual-range="{onRange(e)}">
    <div key="{{row.seq}}" class="log-line">{{row.ts}} {{row.msg}}</div>
  </for>
</div>
```

```ts
// telemetry-logs.ts — application owns fetching, cancellation, and caching
export class TelemetryLogs extends WebUIElement {
  @observable totalRows = 0;
  @observable windowStart = 0;
  @observable windowRows: LogRow[] = [];
  private abort?: AbortController;

  async onRange(e: CustomEvent<VirtualRangeDetail>): Promise<void> {
    const { start, end } = e.detail;
    this.abort?.abort();
    this.abort = new AbortController();
    const res = await fetch(`/api/logs?start=${start}&end=${end}`, {
      signal: this.abort.signal,
    });
    const page = await res.json();
    this.windowStart = page.start;
    this.windowRows = page.rows;
    this.totalRows = page.total;
  }
}
```

#### 6. Uniform 2D grids and dense matrices (`virtual-column-size` + `virtual-columns`)

**When to use:** Spreadsheets, icon/photo libraries, asset pickers, and dense
2D matrices with many rows and/or many columns. Pulls `virtual/fixed.js` +
`virtual/grid.js` (plus `virtual/rail.js` when sparse).

```html
<!-- icon-gallery.html -->
<div class="gallery-viewport" role="grid" aria-label="Icons">
  <for each="icon in icons"
    virtual-row-size="96"
    virtual-column-size="96"
    virtual-columns="{{columnsPerRow}}">
    <icon-cell key="{{icon.id}}" role="gridcell" name="{{icon.name}}"></icon-cell>
  </for>
</div>
```

#### 7. Overscan tuning (`virtual-overscan`)

**When to use:** Rarely—the default velocity-aware overscan adapts between slow
reading and fast flings under a hard memory cap. Set explicitly only when rows
contain async-decoded thumbnails needing extra lead (`virtual-overscan="6"`) or
memory-constrained embedded surfaces needing minimal offscreen DOM
(`virtual-overscan="1"`).

```html
<div class="media-strip">
  <for each="clip in clips" virtual-row-size="140" virtual-overscan="6">
    <media-row key="{{clip.id}}" thumb="{{clip.thumb}}"></media-row>
  </for>
</div>
```

#### 8. Grouped lists with real sticky section headers (`virtual-sticky`)

**When to use:** Alphabetical contact lists, date-grouped History/Downloads, or
categorized settings where the current section heading should stay pinned while
scrolling through its items—without cloned overlay nodes or duplicate headings
in screen readers.

```html
<!-- grouped-history.html -->
<div class="history-viewport">
  <for each="row in rows" virtual-row-size="44">
    <if condition="row.isHeader">
      <h2 key="{{row.id}}" virtual-sticky class="date-heading">{{row.label}}</h2>
    </if>
    <if condition="!row.isHeader">
      <history-item key="{{row.id}}" title="{{row.title}}"></history-item>
    </if>
  </for>
</div>
```

#### 9. Source-backed Find and programmatic jump (`$scrollToKey` / `$scrollToIndex`)

**When to use:** In-list search over unmounted rows, "Jump to latest/unread",
deep-link navigation, and keyboard `Home`/`End` jumps.

```ts
// inbox-list.ts
async jumpToMatch(matchId: string): Promise<void> {
  await this.$scrollToKey(matchId, { align: 'center', focus: true });
}
```

### When NOT to use virtualization

Virtualization trades native browser `Ctrl+F` over offscreen text and
cross-viewport text selection for bounded DOM/Blink/V8 memory and 120 Hz
scrolling. Choose the lightest mechanism that fits the workload:

| Workload | Recommended WebUI pattern | Why |
| --- | --- | --- |
| Short lists (< ~100 lightweight rows) | Plain `<for>` | 0 B JS, instant SSR, native `Ctrl+F`, full selection and print. |
| Medium static/document lists (~100–2,000 lightweight HTML rows, docs, FAQs) | Plain `<for>` + CSS `content-visibility: auto; contain-intrinsic-block-size: auto <h>` (+ `hidden="until-found"` for collapsed sections) | 0 B JS; browser skips offscreen layout/paint while preserving native `Ctrl+F`, accessibility browse mode, and printing. Use `contain-intrinsic-block-size` (not the 2-axis `contain-intrinsic-size` shorthand) so flex/grid inline widths do not collapse. |
| Large lists (hundreds to millions of rows), heavy Shadow DOM component rows (e.g., `@edge/mai-ui`), live chat/log streams, or dense 2D grids | `<for virtual-*>` | Bounds Blink C++ (`Node`, `LayoutObject`, `AXObject`, ShadowRoots, adopted stylesheets) and V8 heap to `O(K + L)` and sustains 120 Hz scrolling. |

Do not virtualize static prose documents, print-primary pages, or tiny dropdowns.

---

## Build-time semantics and diagnostics

`webui-parser` validates and lowers every virtualized `<for>` iteratively (zero
regex, zero recursion) during template compilation. Invalid combinations fail
at build time with source-located diagnostics and actionable `help:` lines
(`crates/webui-parser/src/diagnostic.rs`).

### Validation rules and diagnostic codes

| Diagnostic code | Condition |
| --- | --- |
| `conflicting-virtual-sizing` | Both `virtual-row-size` and `virtual-estimate-size` are authored on the same `<for>`. |
| `missing-virtual-sizing` | Any supported `virtual-*` attribute or `@virtual-range` is present without `virtual-row-size` or `virtual-estimate-size`. |
| `unknown-virtual-attribute` | An unrecognized `virtual-*` or `@virtual-*` attribute is authored on `<for>`. |
| `invalid-virtual-size` | `virtual-row-size`, `virtual-estimate-size`, or `virtual-column-size` is not a positive finite CSS length literal (bare `px` number or supported unit like `px`, `rem`, `em`, `lh`, `vh`; rejects `<= 0`, `%`, unknown units, or dynamic `{{...}}`). |
| `missing-virtual-key` | A virtualized `<for>` lacks compiler-only `key="..."` on `<for>` or on its row root element (or consistent `key="..."` expressions across mutually exclusive top-level `<if>` branches when `key` is not placed on `<for>`). Specifying `key` on both `<for>` and a row element fails with `invalid-for-key`. |
| `invalid-virtual-scroll-root` | `virtual-scroll-root` is dynamic, empty, neither `"window"` nor `#<id>`, or `#<id>` does not match a static ancestor element in the same template section. |
| `invalid-virtual-anchor` | `virtual-anchor` is not `"start"` or `"end"`, or `"end"` is combined with a 2D grid. |
| `invalid-virtual-sparse` | Partial or malformed sparse configuration: `virtual-start` or `@virtual-range` without `virtual-count`; `virtual-count` without both `virtual-start` and `@virtual-range`; non-path binding in `virtual-count` or `virtual-start`; or `@virtual-range` in a scriptless component without a sibling `.ts`/`.js`. |
| `invalid-virtual-grid` | `virtual-column-size` without `virtual-columns` (or vice versa), `virtual-column-size` combined with `virtual-estimate-size`, or `virtual-columns` is not a positive integer literal or state path. |
| `invalid-virtual-overscan` | `virtual-overscan` is not an integer in `0..=64`. |
| `invalid-virtual-ssr-count` | `virtual-ssr-count` is not a non-negative integer in `0..=1000` (rejects negative, signed, fractional, empty, dynamic `{{...}}`, or out-of-bounds values). |
| `invalid-virtual-nesting` | Virtualized `<for>` nested inside another `<for>`, combined with recursive `<for id="...">`, containing a `<boundary>`, rendering multiple sibling root elements, or using sibling top-level `<if>` branches whose pairwise mutual exclusivity cannot be proved at build time. |
| `invalid-virtual-host-container` | Parent container cannot hold host-valid inert spacers (`<select>`, `<optgroup>`, `<colgroup>`, `<svg>`, `<math>`), or `<tbody>` mixes non-`<tr>` siblings / lacks statically determinable column count for spacer `colspan`. |
| `invalid-virtual-sticky` | `virtual-sticky` used outside a resident (non-sparse) 1D `block`/`list` virtualized `<for>`, on a non-direct-child element inside the repeat body, or combined with sparse mode (`virtual-count`/`virtual-start`/`@virtual-range`), `table-body`, or 2D grid. |

### Compile-time proofs emitted into `VirtualPlanV1`

1. **Host-container classification (`containerKind`):**
   - `0` (`block`): `<div>`, `<section>`, `<main>`, `<article>`, custom
     elements, ARIA `role="list|listbox|feed|log|tree"` blocks → inert `<div>`
     spacers.
   - `1` (`list`): `<ul>`, `<ol>`, `<menu>` → inert markerless `<li>` spacers.
   - `2` (`table-body`): `<tbody>` inside `<table>` → inert
     `<tr><td colspan="C"></td></tr>` spacers, where `C` is proven from the
     matching `<thead>` / `<colgroup>` / row cell count. The compiler emits a
     static `table-layout: fixed` rule for the owning table when not already
     declared so column widths never jitter as rows swap.
   - `3` (`grid-2d`): selected when `virtual-column-size` is present → full-row
     block spacers (`grid-column: 1 / -1`) + single container
     `padding-inline-start` / `padding-inline-end`.
2. **Scroll-root resolution:**
   - Omitted → `0` (immediate parent element of `<for>`).
   - `"window"` → `1` (document scrolling element / `window`).
   - `"#<id>"` → compiled `TemplateNodeIndex` of the verified static ancestor
     within the section's pre-order element table. Runtime resolves it in O(1)
     from the existing hydration element array with zero DOM queries.
3. **Pure-flat-row proof (`PURE_FLAT_ROW`):**
   Set **only** when the repeat body subtree is statically proven to contain:
   - zero custom elements (no hyphenated tag names),
   - zero native stateful/interactive/editable controls (`<input>`,
     `<textarea>`, `<select>`, `<button>`, `<details>`, `<dialog>`, `<audio>`,
     `<video>`, `<iframe>`, `<object>`, `<embed>`, `<canvas>`, `a[href]`, or
     elements carrying `contenteditable`, `popover`, `tabindex`),
   - zero nested `<if>`, `<for>`, `<outlet>`, `<boundary>`, or raw `{{{...}}}`
     ranges,
   - zero `w-ref` directives, and
   - zero per-row element event bindings (`eg` empty; root host delegated
     events on an enclosing open ShadowRoot remain allowed).
4. **Rail hint (`NEEDS_RAIL`):**
   - Automatically set whenever `virtual-count` (sparse mode) is present,
     because unbounded/sparse datasets routinely exceed `SAFE_NATIVE_EXTENT_PX`
     (`8,000,000` CSS px).
   - Applications opt into rail support explicitly via
     `import '@microsoft/webui-framework/virtual/rail.js'` before
     `startRuntime()`. Typical 500–50,000 row resident apps never import it
     and pay **0 B** for rail code. Without `virtual/rail.js` loaded,
     exceeding `SAFE_NATIVE_EXTENT_PX` warns once in `__WEBUI_DEV__` and
     clamps physical spacer extent in production to prevent Blink `LayoutUnit`
     overflow while keeping `$scrollToIndex`/`$scrollToKey` functional.
5. **Top-level `<if>` key consistency:**
   When a virtualized `<for>` uses mutually exclusive top-level `<if>` branches
   (such as grouped lists with `virtual-sticky` headings), each branch may
   carry `key="..."` on its first concrete child provided every branch resolves
   the same key path.

---

## Protocol, additive metadata, and SSR seed

### Protobuf schema (`crates/webui-protocol/proto/webui.proto`)

`WebUIFragmentFor` gains one additive optional field (`optional VirtualRepeatConfig virtual_config = 4;`). Ordinary `<for>` fragments leave it unset (0 wire bytes). `WebUIProtocol` carries no mandatory virtualizer manifest or generated installer script—applications explicitly opt into the browser subpaths they need via static ESM imports before `startRuntime()`.

### Additive client side table (`VirtualPlanV1`)

`CompiledRepeatMeta` (`[collection, itemVar, blockIndex, slot, keyPath?]`) is
**unchanged**.

Sections containing one or more virtualized `<for>` blocks emit an optional
side-table field `vp` on `TemplateBlockMeta` (`TemplateMeta` inherits it).
Ordinary templates omit `vp` entirely.

```ts
export const VIRTUAL_PLAN_VERSION = 1;

export interface VirtualPlanV1 {
  /** Schema version; compiler and runtime must match (`1`). */
  readonly v: typeof VIRTUAL_PLAN_VERSION;
  /** Index into `meta.r` (leaving `CompiledRepeatMeta` untouched). */
  readonly r: number;
  /** 0 = fixed 1D, 1 = measured 1D, 2 = fixed 2D uniform grid. */
  readonly m: 0 | 1 | 2;
  /** Row pitch value (CSS px by default, or in `ru` units when `ru` is set). */
  readonly rs: number;
  /** Optional CSS length unit for `rs` (omitted for `px`). */
  readonly ru?: string;
  /** 0 = immediate parent, 1 = window, [ancestorIndex] (same section), or static ancestor ID string (enclosing section). */
  readonly sr: 0 | 1 | readonly [ancestorIndex: TemplateNodeIndex] | string;
  /** 0 = start, 1 = end. */
  readonly an: 0 | 1;
  /** 0 = block, 1 = list, 2 = table-body, 3 = grid-2d. */
  readonly ck: 0 | 1 | 2 | 3;
  /** Bitmask: 1 = PURE_FLAT_ROW, 2 = NEEDS_RAIL, 4 = HAS_STICKY, 8 = IS_ARIA_GRID. */
  readonly fl: number;
  /** Optional static column span for `table-body` inert spacers. */
  readonly tc?: number;
  /** Optional 2D column pitch value (mode 2 only; CSS px or in `cu` units). */
  readonly cs?: number;
  /** Optional CSS length unit for `cs` (omitted for `px`). */
  readonly cu?: string;
  /** Optional 2D columns path or literal (mode 2 only). */
  readonly cp?: string | number;
  /** Optional sparse total count state path (`virtual-count`). */
  readonly ct?: string;
  /** Optional sparse window start state path (`virtual-start`). */
  readonly st?: string;
  /** Optional sparse `@virtual-range` handler spec (`[handlerName, args]`). */
  readonly rh?: readonly [handler: string, args: CompiledEventArgs];
  /** Optional explicit overscan override (`0..=64`). */
  readonly ov?: number;
  /** Optional compiled `PlannedCondition` identifying `virtual-sticky` rows. */
  readonly sk?: PlannedCondition;
}
```

### Additive SSR hydration seed (`VirtualSeedV1`)

When a rendered response emits one or more virtualized `<for>` occurrences,
`#webui-data` (and streaming checkpoint / partial navigation payloads) includes
an optional `virtualSeeds` table keyed by deterministic occurrence ordinal.
Responses with no virtualized `<for>` omit `virtualSeeds` entirely (0 B).

```ts
export const VIRTUAL_SEED_VERSION = 1;

export interface VirtualSeedV1 {
  readonly v: typeof VIRTUAL_SEED_VERSION;
  /** Stable request-local repeat occurrence ID matching `data-wv-seed` on the SSR start spacer. */
  readonly id: number;
  /** 0-based global index of the first SSR-rendered row. */
  readonly start: number;
  /** Number of SSR-rendered rows emitted between spacers (`K_ssr`). */
  readonly count: number;
  /** Total logical item count (`N`) known during SSR. */
  readonly total: number;
  /** Initial SSR top spacer height in CSS px. */
  readonly topPx: number;
  /** Initial SSR bottom spacer height in CSS px. */
  readonly bottomPx: number;
  /** Optional 2D grid seed (present only for mode 2). */
  readonly grid?: readonly [
    colStart: number,
    colCount: number,
    totalCols: number,
    inlineStartPx: number,
    inlineEndPx: number,
  ];
  /** Optional 0-based global index of an SSR-rendered preceding sticky heading. */
  readonly stickyIndex?: number;
}
```

---

## Strict tree-shaking and 4-subpath runtime graph

### Package exports and exact dependency DAG

`@microsoft/webui-framework` exports four subpath entries under `./virtual/*`,
all listed appropriately in `package.json` `exports` and `sideEffects`:

```text
                    @microsoft/webui-framework/virtual/fixed.js
                     (kernel, 1D spacers, fixed math, leases,
                      moveBefore, anchoring, SSR adoption,
                      $scrollToKey/$scrollToIndex, sparse dispatch)
                         ^              ^              ^
                         |              |              |
         virtual/measured.js      virtual/grid.js   virtual/rail.js
         (shared Document         (2D row+col       (segmented physical
          ResizeObserver,          windowing,        rail rebasing for
          Float64Array(N+1)        single container  >8M px extents)
          Fenwick tree /           padding-inline-
          bounded sparse           start/end)
          deviations, batched
          scroll correction)
```

| Subpath | Contents | Excluded code |
| --- | --- | --- |
| `@microsoft/webui-framework/virtual/fixed.js` | Kernel, `TemplateElement` prototype installation, 1D host-valid inert spacers, fixed-pitch `O(1)` geometry, keyed retention, bounded interaction leases (max 8 + max 1 sticky), progressive `moveBefore()`, `start`/`end` anchoring, `VirtualSeedV1` zero-remount adoption, sparse `@virtual-range`, benchmark-gated pure-flat reuse, `$scrollToKey`, `$scrollToIndex`. | No `ResizeObserver`, no Fenwick tree, no 2D grid math, no rail rebasing. |
| `@microsoft/webui-framework/virtual/measured.js` | Registers the measured 1D geometry engine onto the `virtual/fixed.js` kernel: one Document-owned shared `ResizeObserver`, `Float64Array(N+1)` deviation Fenwick tree (resident) / bounded local window deviations (sparse), and rAF-batched anchor-preserving scroll correction. | No 2D grid math, no rail rebasing. |
| `@microsoft/webui-framework/virtual/grid.js` | Registers the 2D uniform grid geometry & layout engine onto the `virtual/fixed.js` kernel: row+column windowing with full-span block spacers and a single container `padding-inline-start` / `padding-inline-end` offset. | No `ResizeObserver`, no Fenwick tree, no rail rebasing. |
| `@microsoft/webui-framework/virtual/rail.js` | Registers segmented physical scroll-rail rebasing onto the `virtual/fixed.js` kernel for logical extents exceeding `SAFE_NATIVE_EXTENT_PX` (`8,000,000` CSS px). | No `ResizeObserver`, no Fenwick tree, no 2D grid math. |

### Zero-byte decoupling from the ordinary framework runtime

Following the same prototype-extension architecture used by `lazy-entry.ts` for
`<if lazy>`:

- `TemplateElement.prototype` invokes repeat reconciliation through a prototype
  method (`$syncRepeat`, replacing the module-local `updateRepeat` helper in
  `template-element.ts` with zero extra bytes or branches) alongside existing
  `$hydrateRepeats`, `$wireStructuralSlots`, `$mount`, and `$disposeInstance`.
- Default framework entries (`index.js`, `runtime.js`, `styles.js`,
  `templates.js`, `lazy.js`, `streaming-runtime.js`, `lazy-hydration.js`) import
  **nothing** from `virtual/*` and contain **zero** virtualization identifiers
  or string tokens.
- Importing `@microsoft/webui-framework/virtual/fixed.js` wraps those prototype
  methods once and augments `TemplateElement` with `$scrollToKey` and
  `$scrollToIndex`. Ordinary repeats (`!meta.vp`) immediately pass through to
  existing `diff.ts` with no extra per-repeat allocations.
- `measured.js`, `grid.js`, and `rail.js` each register their strategy handler
  with the kernel installed by `fixed.js` as a module side effect.

### Explicit opt-in imports and graceful fallback (mirroring `streaming-runtime.js` and `lazy-hydration.js`)

Virtualization is **strictly opt-in** via explicit side-effect subpath imports
from `@microsoft/webui-framework/virtual/*` placed before `startRuntime()`—the
exact same pattern used by `@microsoft/webui-framework/streaming-runtime.js` and
`@microsoft/webui-framework/lazy-hydration.js`:

```ts
// Fixed 1D lists only:
import '@microsoft/webui-framework/virtual/fixed.js';

// Measured variable-height 1D lists (statically imports fixed.js):
import '@microsoft/webui-framework/virtual/measured.js';

// Uniform 2D grids (statically imports fixed.js):
import '@microsoft/webui-framework/virtual/grid.js';

// Segmented physical scroll rail for >8M px extents (statically imports fixed.js):
import '@microsoft/webui-framework/virtual/rail.js';

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
startRuntime();
```

- Each subpath is listed in `packages/webui-framework/package.json` `exports`
  and `sideEffects` so bundlers retain only the explicitly imported subpath(s)
  and tree-shake every unselected subpath cleanly.
- Importing multiple subpaths (or importing `fixed.js` alongside `measured.js`,
  `grid.js`, or `rail.js`) is idempotent; each capability registers once.
- **No generated `.webui.js` installer is required:** applications declare
  their chosen subpath imports directly in their browser entry module.

#### Safe, non-broken behavior when a virtual subpath is omitted

Rendering a template containing `<for virtual-*>` without importing its
corresponding virtual subpath **never crashes, throws during hydration, or
leaves an inert empty container**:

| Missing import | Runtime fallback behavior | Dev diagnostic (`__WEBUI_DEV__`) |
| --- | --- | --- |
| `virtual/fixed.js` not imported | Ordinary `<for>` hydration adopts the SSR-rendered items in place, strips inert SSR `[data-wv-spacer]` nodes immediately during hydration (including when collection state is deferred), and falls back to ordinary repeat behavior (all resident items, or the supplied slice + persistent navigable fallback links in sparse mode). | One-time console warning (stripped to 0 B in production) naming the exact `@microsoft/webui-framework/virtual/*` import(s) required. |
| `virtual/measured.js` not imported (with `fixed.js` loaded) | Runs fixed-pitch windowing using `virtual-estimate-size` (`rs`) without `ResizeObserver` or Fenwick measurement. | One-time console warning naming `@microsoft/webui-framework/virtual/measured.js`. |
| `virtual/grid.js` not imported (with `fixed.js` loaded) | Falls back to 1D fixed row windowing over the collection without crashing. | One-time console warning naming `@microsoft/webui-framework/virtual/grid.js`. |
| `virtual/rail.js` not imported (when extent exceeds `8,000,000` px) | Clamps physical spacer extent to `SAFE_NATIVE_EXTENT_PX` (`8,000,000` px) to prevent Blink `LayoutUnit` overflow; scrolling and `$scrollToIndex`/`$scrollToKey` remain functional within the clamped extent, and programmatic jumps targeting offsets at or beyond `SAFE_NATIVE_EXTENT_PX` return `false` without mutating `scrollTop`. | One-time console warning naming `@microsoft/webui-framework/virtual/rail.js`. |

---

## DOM, geometry, memory, and interaction contract

### Permanently rejected anti-patterns

The following techniques are **permanently prohibited** in WebUI virtualization:

| Prohibited pattern | Why it is rejected |
| --- | --- |
| **Wrapped physical DOM modulo rings** (reusing fixed slots with `transform: translateY` out of logical order) | Breaks Tab/Shift+Tab order, breaks screen-reader/Narrator browse order, corrupts native text selection and CSS structural selectors, and causes compositor paint/layer churn. |
| **Blanket `contain: strict`** on rows or list containers | Collapses auto-sized measured rows, clips focus rings, tooltips, popovers, and dropdown menus, and breaks `<table>` layout. |
| **`content-visibility: auto` on virtualized rows** | Defeats overscan pre-layout/pre-paint, delays `ResizeObserver` height measurements in measured mode, and implies `contain: layout style paint` (clipping focus rings/popovers and breaking `<tr>` layout). `content-visibility: auto` belongs on non-virtualized static lists; virtualized containers only isolate empty inert `[data-wv-spacer]` elements with `contain: strict` (`tr[data-wv-spacer]{contain:none}`). |
| **Per-row `transform: translateY(...)` positioning** | Creates per-row stacking contexts (trapping `position: fixed` and popovers), increases Blink C++ `PaintLayer` / property-tree memory, and requires JS style writes on every row during scroll. |
| **Offscreen DOM mirrors or parallel ARIA trees** | Multiplies Blink C++ `Node`, `LayoutObject`, and `AXObject` memory and drifts out of sync with live interactive state. |
| **Unbounded visited-key maps** (e.g. `Map<Key, Height>` retained across scroll history) | Leaks V8 heap proportional to total rows ever scrolled past instead of bounding memory. |

### Normal-flow ordered rows and inert host-valid spacers

Every virtualized repeat owns a marker-bounded normal-flow region inside its
container:

```text
<!--wr-->
  [inert top spacer: data-wv-spacer="start", aria-hidden="true", role="presentation"]
  [optional leased islands above viewport, strictly ascending, separated by inert gap spacers]
  [optional active virtual-sticky heading in exact logical position, separated by inert gap spacer]
  [materialized visible window rows: rStart .. rEnd - 1, strictly ascending]
  [optional leased islands below viewport, strictly ascending, separated by inert gap spacers]
  [inert bottom spacer: data-wv-spacer="end", aria-hidden="true", role="presentation"]
```

- **Host-valid inert spacer elements:**
  - `block`: `<div aria-hidden="true" role="presentation" data-wv-spacer="start|end|gap"></div>`
  - `list`: `<li aria-hidden="true" role="presentation" data-wv-spacer="start|end|gap"></li>`
    with `list-style: none; padding: 0; margin: 0; border: 0; min-block-size: 0`.
  - `table-body`: `<tr aria-hidden="true" role="presentation" data-wv-spacer="start|end|gap"><td colspan="C"></td></tr>`
    with `padding: 0; border: 0`, inside a `table-layout: fixed` table.
  - `grid-2d`: `<div aria-hidden="true" role="presentation" data-wv-spacer="start|end"></div>`
    spanning `grid-column: 1 / -1` on the block axis, plus **one** container
    `padding-inline-start` and `padding-inline-end` pair on the inline axis
    (zero per-row horizontal spacers—eliminating `2 * K_rows` DOM nodes and
    inline layout thrash).
- **Strict CSP styling:**
  - Static virtualizer base rules (`[data-wv-spacer]`, `[data-wv-list]{overflow-anchor:none}`
    on the virtualized container, `table[data-wv-table]{table-layout:fixed}` on virtualized
    tables, `position: sticky; inset-block-start: 0` on `virtual-sticky` headings) ship
    in the compiler-generated component/render CSS closure with zero universal-subject
    `:has()` selectors. `webui-parser` emits `data-wv-list` / `data-wv-table` on SSR
    containers and tables so Frame 1 renders without FOUC/CLS, and `virtual/fixed.js`
    maintains them with reference counting across client attach/detach.
  - SSR spacer heights and initial 2D container inline paddings are emitted in a
    nonce-bearing `<style nonce="...">` rule keyed by `[data-wv-s="<id>"]` /
    `[data-wv-g="<id>"]` rather than inline `style="..."` HTML attributes,
    preserving strict `style-src 'nonce-...'` CSP without `'unsafe-inline'`.
  - Client runtime updates mutate only CSSOM (`spacer.style.blockSize`,
    `container.style.paddingInlineStart`, `container.style.paddingInlineEnd`),
    which complies with strict `style-src` CSP and never touches authored row
    styles.
  - Spacers are constructed via `ownerDocument.createElement(...)`, never
    `innerHTML`, maintaining strict Trusted Types compliance.

### Keyed retention, bounded interaction leases, and `moveBefore()`

Rows are keyed by `key="{{item.id}}"` at all times. When the active window
shifts, keys remaining inside `[rStart, rEnd)` stay mounted in place with zero
DOM churn. Keys leaving `[rStart, rEnd)` are destroyed **unless** held by an
active lease. Consequently, non-leased custom-element rows fire
`disconnectedCallback` when scrolled out of `[rStart, rEnd)` and mount a fresh
instance (`connectedCallback`) when scrolled back in: row components MUST clean
up timers, subscriptions, and in-flight requests in `disconnectedCallback`, and
store persistent state (draft edits, fetched data, selection) in parent or
application state rather than private element fields. Leases cover active
transient interactions:

1. **Focus lease:** The row contains `activeElement` (resolved across open
   ShadowRoots via `node.nodeType === 11` and `(node as ShadowRoot).host`—never
   `instanceof ShadowRoot`, preserving iframe/cross-realm correctness).
2. **IME composition lease:** An active `compositionstart` inside the row has
   not yet received its matching `compositionend`.
3. **Open popover / dialog / invoker lease:** The row contains an open
   `:popover-open` element, an element invoking an open popover, or an open
   `<dialog>`.
4. **Sticky section heading lease (`virtual-sticky`):** At most **1** active
   preceding section heading row whose items intersect the viewport.

**Lease invariants:**

- **Hard cap:** Maximum **8** interaction-leased rows per virtualized list
  (plus at most **1** sticky heading lease). If an additional lease is required
  while at capacity, evict the oldest lease that is neither focused nor
  actively IME-composing; never evict the currently focused or composing row.
- **Ordered islands with inert gap spacers:** A leased row outside
  `[rStart, rEnd)` remains in its exact logical DOM position, bracketed by
  inert gap spacers whose heights exactly equal the logical span of unmounted
  indices between the island and adjacent islands/window. Because a
  `virtual-sticky` heading is a direct child of the scroll container in its
  exact logical position before the gap spacer, native CSS
  `position: sticky; inset-block-start: 0` pins it on the compositor thread at
  120 Hz with **zero cloned overlays** and **zero duplicate headings**.
- **Progressive `Element.prototype.moveBefore()`:** Whenever a keyed row or
  leased island must change DOM sibling position (data reorder, island merge,
  or sticky promotion), use `container.moveBefore(node, referenceNode)` when
  `typeof container.moveBefore === 'function'`, falling back to `insertBefore`
  only on browsers lacking `moveBefore`. This preserves live focus, IME
  composition, open popovers, and CSS transitions across structural moves.
- **Confirmed deletion of a leased/focused row:** When a subsequent data update
  removes a leased row's key (for sparse lists, confirmed when the updated
  slice covering that index omits the key or total shrinks past it):
  1. Unmount the deleted row and release its lease.
  2. Deterministically transfer focus to the nearest surviving logical neighbor
     in the same list (prefer the row now at the same index, else previous
     index, else the list/scroll container), materializing that neighbor row
     first if it is outside the current window.
  3. Dispatch a cancelable `virtualfocusrecovered` event carrying
     `{ deletedKey, targetIndex, targetKey }` so applications can customize
     status feedback; if uncanceled, emit a concise polite live-region
     announcement rather than silently dropping focus to `document.body`.

### Benchmark-gated compiler-proven pure-flat-row reuse

For rows statically proven `PURE_FLAT_ROW` by `webui-parser` (zero custom
elements, zero form/interactive/editable controls, zero nested structural or
raw blocks, zero `w-ref`, zero per-row event listeners):

- **Logical-order head-to-tail / tail-to-head reuse:** When scrolling forward
  by `Δ` rows (`0 < Δ < K`) and no exiting head row is leased, the runtime may
  move those `Δ` retired head `TemplateInstance`s to the **tail in exact
  logical DOM order** (and symmetrically tail-to-head when scrolling backward),
  updating their `ScopeFrame` and direct text/attribute bindings in place.
- **Strict order guarantee:** Moving nodes physically to the tail/head
  preserves `logical order === DOM order` on every frame. Stateful rows and
  custom elements (`@edge/mai-ui`, `WebUIElement`, inputs, buttons) are
  **never** cross-key recycled.
- **Release benchmark gate:** Enabling `PURE_FLAT_ROW` node reuse by default is
  explicitly gated on proving statistically significant improvements in Blink
  C++ allocation churn and 120 Hz p99 frame time over mount/unmount on both
  pinned Chromium and shipping Edge. If it fails to beat mount/unmount, the
  flag stays compiled for future evaluation while the runtime executes standard
  keyed mount/unmount with zero contract change.

### Measured geometry (`virtual/measured.js`)

- **One shared `ResizeObserver` per Document:** Stored in a
  `WeakMap<Document, SharedRowObserver>` with `{ box: 'border-box' }`. Only
  currently materialized rows are observed; exiting rows are unobserved
  immediately before disposal.
- **Resident mode (`Float64Array(N + 1)` deviation Fenwick tree):**
  - Allocates **exactly one** flat `Float64Array(N + 1)` storing height
    deviations `delta[i] = measured[i] - estimateSize` (1-indexed BIT).
  - Unmeasured rows naturally contribute `0` deviation—zero upfront fill loop
    and zero separate "measured" bitset or per-row JS objects.
  - Exact offset: `offset(i) = i * estimateSize + prefixSum(i)` in `O(log N)`.
  - Exact single-row prior deviation read via standard Fenwick point-query
    (`O(log N)` worst case, `< 2` array reads average) so updates compute
    `diff = newHeight - (estimateSize + pointQuery(i))` with **zero second
    array**. Collapsed `0px` rows (e.g. `display: none`) are recorded directly
    as `-estimateSize` deviation (`sizeOf(i) === 0`), while disconnected rows
    and rows inside a fully hidden container (`clientWidth === 0 &&
    clientHeight === 0`) are ignored so background-tab or detached layouts
    never corrupt cached measurements.
  - `indexAtOffset(y)` uses iterative Fenwick binary lifting in `O(log N)`
    (zero recursion, zero floating-point drift up to `2^53` px).
  - On resident collection growth/reorder, rebuilds the flat array in linear
    `O(N)` time without retaining any unbounded `Map<Key, Height>`.
  - **Responsive inline-width invalidation:** Observing the list container's
    `border-box` inline size (`> 1px` change) resets cached Fenwick/sparse
    deviations and re-observes active rows so text-wrapping height changes
    never retain stale offscreen measurements.
- **Sparse mode (`virtual-count` + `virtual-estimate-size`):**
  - Allocates **zero** `N`-sized arrays or maps.
  - Retains only a bounded deviation buffer covering active window + leased
    islands (`O(K + L)` floats), assuming `estimateSize` for unmaterialized
    indices outside the window.
- **Batched anchor-preserving scroll correction:**
  - `ResizeObserver` deliveries coalesce into one measurement pass per frame.
  - The virtualized container carries `overflow-anchor: none` so Blink's
    heuristic scroll anchoring never double-corrects against WebUI's exact
    adjustment.
  - When rows **above** the visual anchor row change size (excluding
    `scrollTop === 0` in `start`-anchored mode), `scrollRoot.scrollTop` is
    adjusted once by the exact net delta `Σ Δh_above` in the same frame,
    keeping the anchored row's viewport Y coordinate stable within `<= 1 CSS px`.

### Anchor engine (`virtual-anchor="start" | "end"`)

- **`"start"` (default):** Viewport anchors to the top-most visible row.
  Appends below the viewport extend the bottom spacer without moving the
  viewport; prepends/height changes above the anchor apply anchor-preserving
  correction when scrolled past the top.
  For resident lists in a shared element scrollport, a following sibling
  can still be a native scroll anchor. When the viewport starts inside the
  list and the pre-edit reading key survives, reconcile collection edits
  against the pre-edit reading position and apply the target after updating
  rows and spacers; if that key was deleted, keep the browser's adjusted
  position and reconcile from the live offset. Past the list, compensate by
  the net extent delta without adding it twice if the browser already
  anchored a sibling. Leave the scroll root's anchoring policy intact.
- **`"end"` (chat transcripts / live logs):**
  - **Initial pin:** Opens pinned to the logical end (`scrollTop = maxScroll`).
  - **Auto-follow:** While pinned (distance from bottom `<= 2 CSS px`),
    appended items and in-place streaming height growth of the trailing row
    keep the viewport locked to the bottom on every frame.
  - **Detach:** Any user-initiated upward scroll exceeding the bottom threshold
    detaches auto-follow immediately.
  - **Reattach:** Scrolling back within the bottom threshold—or calling
    `$scrollToIndex(total - 1)`—re-engages auto-follow.
  - **Prepend preservation:** While detached (reading older messages),
    prepending `M` older items at index `0` shifts the window indices by `+M`
    and adjusts the top spacer + `scrollTop` atomically by the exact prepended
    extent so the user's current reading row remains motionless (`<= 1 CSS px`).

### 2D uniform grid geometry (`virtual/grid.js`)

- Operates over a row-major flat collection with `totalCols = resolve(colsPath)`
  and `totalRows = Math.ceil(totalItems / totalCols)`.
- Computes active 2D slice `[rowStart, rowEnd) × [colStart, colEnd)` from
  `scrollTop`/`clientHeight` and `scrollLeft`/`clientWidth` (respecting RTL
  logical inline coordinates via `getComputedStyle(root).direction` cached on
  mount/resize).
- **Zero per-row horizontal spacers:** Sets `padding-inline-start = colStart * colSize`
  and `padding-inline-end = (totalCols - colEnd) * colSize` **once** on the
  grid container. Block-axis scroll extent uses the two full-span inert spacers
  (`grid-column: 1 / -1`).
  - **Flat gallery containers (`role="list"`, `<ul>`, or unroled CSS Grid):**
    Cells flow directly inside the container with
    `grid-template-columns: repeat(K_cols, <colSize>px)`.
  - **ARIA `role="grid"` / `role="treegrid"` containers:** To preserve valid
    ARIA 1.2 `grid -> row -> gridcell` hierarchy for UIA and Windows Narrator,
    `virtual/grid.js` groups each materialized row inside a lightweight
    normal-flow `<div role="row" aria-rowindex="...">`
    (`display: grid; grid-template-columns: repeat(K_cols, <colSize>px)`)
    inside the **same single** container carrying `padding-inline-start` and
    `padding-inline-end`—still emitting **zero** per-row horizontal spacers.
- Materializes cells strictly in row-major order (`row` ascending, `col`
  ascending within each row).

### Segmented physical scroll rail (`virtual/rail.js`)

Browsers clamp or lose precision on extreme scroll heights (Blink `LayoutUnit`
limits begin around `~16.77M–33.5M` CSS px depending on DPR). `virtual/rail.js`
keeps native physical scroll dimensions within `SAFE_NATIVE_EXTENT_PX = 8_000_000`
CSS px:

- When `totalLogicalPx <= SAFE_NATIVE_EXTENT_PX`, rail operates in transparent
  1:1 passthrough mode (`logicalOriginPx = 0`).
- When `totalLogicalPx > SAFE_NATIVE_EXTENT_PX`:
  - Physical scroll extent is capped at `SAFE_NATIVE_EXTENT_PX`.
  - The virtualizer maps `[logicalOriginPx, logicalOriginPx + SAFE_NATIVE_EXTENT_PX]`
    1:1 onto physical scroll coordinates during normal wheel, touch, trackpad,
    and keyboard scrolling—giving full 120 Hz native compositor physics with
    exact 1:1 CSS-pixel velocity.
  - **Threshold rebase:** When physical `scrollTop` enters the lower guard band
    (`< 1,000,000` px while `logicalOriginPx > 0`) or upper guard band
    (`> 7,000,000` px while `logicalOriginPx + SAFE_NATIVE_EXTENT_PX < totalLogicalPx`),
    the rail atomically shifts `logicalOriginPx` to re-center the viewport near
    `4,000,000` px, updates top/bottom spacer heights, and writes the equal
    counter-offset to `scrollRoot.scrollTop` in one frame (`<= 1 CSS px` visual
    error).
  - **Scrollbar thumb jump:** Large discontinuous physical scroll jumps (thumb
    drags exceeding `2 * viewportHeight` in one tick without wheel/key input)
    map proportionally across `[0, totalLogicalPx - viewportHeight]` using the
    physical scrollbar ratio `scrollTop / (SAFE_NATIVE_EXTENT_PX - viewportHeight)`,
    rebase `logicalOriginPx` to that target region, and materialize the target
    window cleanly.

### Scroll scheduling, CSS length probes, overscan, and memory discipline

- One `{ passive: true }` `scroll` listener per active scroll root + one
  `ResizeObserver` on the scrollport, coalesced onto at most one
  `requestAnimationFrame` update per display refresh.
- **Zero per-scroll style/layout readbacks & fresh outer-root origins:**
  Viewport dimensions (`vh`/`vw`) and writing direction (`rtl`) are cached on
  mount and updated only inside `ResizeObserver` / `window.resize`
  callbacks—never via `getComputedStyle` or `clientHeight`/`scrollHeight` on
  scroll frames. For all scroll root types (self-scrolling, outer `#id`, and
  `"window"`), passive scroll frames perform **zero** `getBoundingClientRect`
  and **zero** `getComputedStyle` calls, reading only the compositor-committed
  `scrollTop`/`scrollLeft` once at the top of `rAF`. For outer `#id` and
  `"window"` scroll roots, `ResizeObserver` (observing the scrollport and
  preceding sibling flow elements along the ancestor chain), direct-ancestor
  `childList` `MutationObserver`, `window.resize`, `IntersectionObserver`, and
  programmatic `$scrollToIndex`/`$scrollToKey` jumps refresh the list's origin
  offset (`oy`/`ox`) automatically when preceding flow content resizes or
  toggles without scroll-time layout reads. **Position-only limitation:** To
  keep passive scrolling strictly read-free, position-only moves that change
  neither preceding-sibling border-box sizes nor direct-ancestor `childList`
  (such as CSS `transform` or `top`/`inset` position animations on the list or
  an ancestor while the list stays within the `100%` `IntersectionObserver`
  margin) are not tracked automatically; keep animated panes inside their own
  scrollport (default, omitting `virtual-scroll-root`), use normal-flow sizing,
  or call `$scrollToIndex`/`$scrollToKey` after a position-only move.
- **CSS length units (`rem`, `em`, `lh`, `vh`, `vw`, `pt`, etc.):** When a
  sizing attribute uses a non-pixel CSS unit, SSR emits native CSS units
  directly in nonce-scoped spacer/grid rules (e.g. `block-size:1265rem`) and
  the client mounts a single inert `[data-wv-probe]` element observed by the
  existing `ResizeObserver` (`box: 'border-box'`) to resolve live CSS pixel
  pitch across root/host font-size or viewport changes with zero polling and
  zero `getComputedStyle` calls.
- **Outer scroll-root `IntersectionObserver` gating:** When
  `virtual-scroll-root` is `"#id"` or `"window"`, an `IntersectionObserver`
  (`rootMargin: '100% 0px'`) suspends scroll reconciliation while the list is
  far outside the scrollport and refreshes the list's logical origin from
  `entry.boundingClientRect` / `entry.rootBounds`. For an element root, the
  origin is relative to the scrollport, not its border box or the expanded
  observation area: remove half of the measured excess height over the root's
  cached `clientHeight` (`(rootBounds.height - clientHeight) / 2`) so origin
  recovery is independent of the percentage margin basis and any viewport
  height cap. Programmatic
  `$scrollToIndex`/`$scrollToKey` jumps bypass offscreen suspension so direct
  navigation always materializes immediately.
- **Velocity-aware overscan (default):** 2 leading / 2 trailing rows at rest;
  scales leading overscan smoothly with measured px/frame velocity up to a hard
  cap of **16 leading / 2 trailing** rows (or explicit `virtual-overscan`,
  hard-capped at `64`).
- **Allocation discipline:** Retained per-window arrays are exact-sized
  (`new Array(n)` then filled—never push-grown from `[]`). Steady-state scroll
  frames whose active `[rStart, rEnd)` did not change perform **zero** DOM
  mutations and **zero** JS heap allocations.
- **Render completion integration:** Reactive state writes, `$scrollToIndex`,
  and `$scrollToKey` enroll in `TemplateElement.$whenRendered()` using the
  existing completion scheduler ([hydration.md](hydration.md#affected-render-completion)).
  Passive scroll-driven window shifts never allocate promises or observer sets
  when no completion boundary is open.
- **`keep-alive` route suspension & seed hygiene:** Disconnecting or hiding a
  `keep-alive` virtualized view detaches its scroll listener, cancels active
  smooth jumps, and unobserves its `ResizeObserver` row targets while retaining
  its logical scroll offset and measured deviations, restoring the viewport and
  re-observing active rows on reconnection.   Deferred SSR hosts and regions (such as below-the-fold `w-render="lazy"`
  components, lazy regions inside eager hosts, and unupgraded Declarative
  Shadow DOM children) snapshot their `VirtualSeedV1` entries onto their SSR
  start spacer in `$primeSSRStateForDeferral()` / `$hydrate()` via a
  `WeakMap<Element, VirtualSeedV1>` before initial router hydration releases
  `window.__webui.virtualSeeds` (ensuring both accurate zero-remount tail
  adoption upon later activation and automatic GC on host teardown). Incoming
  streaming `virtualSeeds` deduplicate by `id` (replacing any unconsumed prior
  entry), aborted streaming halts clear pending `virtualSeeds`, and initial
  router hydration clears remaining unconsumed `virtualSeeds` so stale seeds
  never collide across soft navigations.

---

## Windowed Rust SSR, projection, zero-remount adoption, and cross-host contract

### Windowed Rust SSR (`webui-handler`)

During SSR, `webui-handler` evaluates `WebUIFragmentFor` with its
`VirtualRepeatConfig` without running JavaScript:

1. **Initial window selection:**
   - **Resident mode:** `total = collection.len()`, `ssrWindowRows` defaults to `40` (or the explicit `virtual-ssr-count="<n>"` in `0..=1000`).
     - `virtual-anchor="start"`: `ssrStart = 0`, `K_ssr = min(total, ssrWindowRows)`. Unrendered trailing rows fold into `bottomPx = (total - K_ssr) * rowSize`.
     - `virtual-anchor="end"`: `K_ssr = min(total, ssrWindowRows)`, `ssrStart = total - K_ssr`. Unrendered leading rows fold into `topPx = ssrStart * rowSize` (and when `K_ssr == 0`, no sticky heading is emitted).
   - **Sparse mode (`virtual-count` + `virtual-start`):**
     `total = resolve(countPath)`, `ssrStart = clamp(resolve(startPath), 0, total)`,
     `K_ssr = min(collection.len(), total - ssrStart)` (further capped to `virtual-ssr-count` when authored). The handler renders the
     bounded slice and folds unrendered trailing rows into `bottomPx`.
   - **2D Grid mode:** Computes `totalCols = resolve(colsPath)` and renders the
     initial bounded `[rowStart, rowStart + K_rows) × [colStart, colStart + K_cols)`
     cell window (`K_rows` defaults to `12` or `virtual-ssr-count` when authored).
2. **HTML emission (preserving `buildSSRIndex` lockstep):**
   - Emits `<!--wr-->`, the host-valid opening inert spacer (`data-wv-spacer="start"`),
     optional preceding `virtual-sticky` heading (resident mode when
     `ssrStart > 0`), each `<!--wi-->` + rendered row in `[ssrStart, ssrStart + K_ssr)`,
     the closing inert spacer (`data-wv-spacer="end"`), and `<!--/wr-->`.
   - Emits non-zero initial spacer block sizes (and initial 2D grid inline
     paddings) as compact nonce-bearing `<style nonce="...">` rules targeting
     `[data-wv-s="<id>"]` / `[data-wv-g="<id>"]`.
   - Emits `VirtualSeedV1` in `#webui-data` (or in the streaming checkpoint /
     partial-navigation payload when rendered inside `<boundary>` or a soft
     navigation).
3. **Field and range projection (`webui-projection` + `webui-handler`):**
   - Reuses the existing `HydrationReadPlan` lexical read graph
     ([projection.md](projection.md#template-owned-event-state)) to strip
     unused backend properties from each item in bootstrap state, retaining
     only fields read by the row template, `key`, `virtual-sticky` predicate,
     and reachable event arguments.
   - In **resident mode**, SSR HTML is `O(K_ssr)` while field-projected items
     remain available for instant client scrolling without network round-trips.
   - In **sparse mode**, SSR HTML, `#webui-data` JSON, and initial V8 heap are
     all strictly **`O(K_ssr)`**.
4. **Zero-JS and deferred-hydration usefulness:**
   - Because SSR renders real semantic HTML for `[ssrStart, ssrStart + K_ssr)`
     and applications pair the list with standard `<a href="?offset=...">` or
     pagination controls (see [Accessibility](#accessibility-keyboard-navigation-and-source-backed-find)),
     the page is immediately readable and navigable with JavaScript disabled,
     under `w-hydrate="lazy"`, and under `w-hydrate="interaction"`.

### Zero-remount client adoption

When the owning component hydrates (eagerly, lazily on visibility/interaction,
or from a streaming checkpoint):

1. `virtual/fixed.js` intercepts `$hydrateRepeats` for any repeat index present
   in `meta.vp` and reads its matching `VirtualSeedV1`.
2. Claims the SSR opening spacer, all `K_ssr` `<!--wi-->` `TemplateInstance`s,
   any SSR sticky heading, and the closing spacer **in place**. Adopted DOM
   nodes and custom elements never detach and see zero
   `disconnectedCallback`/`connectedCallback` churn.
3. Seeds keyed identity on `[ssrStart, ssrStart + K_ssr)` from bootstrap state.
4. Detects any **pre-activation user interaction** (existing `activeElement`,
   active IME, or open popover inside an adopted SSR row) and immediately
   establishes its lease *before* evaluating the current scrollport window.
5. Reads live scrollport dimensions and `scrollTop`/`scrollLeft` once:
   - If the browser restored a non-zero scroll position (Back/Forward
     navigation) or the user scrolled prior to lazy activation, reconciles to
     the real visible window while keeping leased SSR rows intact.
   - If `virtual-anchor="end"` and the user has not scrolled away, pins
     `scrollTop` to the bottom cleanly without flashing index `0`.
   - If `virtual/measured.js` is active, registers adopted rows with the shared
     `ResizeObserver` and applies at most one batched anchor-preserving
     adjustment on the first measurement frame.

### Cross-host contract (Rust, C FFI, Go, .NET, Dart, Node, WASM)

All windowed SSR logic, spacer sizing, `VirtualSeedV1` emission, and field
projection execute inside `webui-handler` behind the existing host render entry
points. Sparse windowing uses plain JSON state (`items` slice + `total` +
`start`) and ordinary application HTTP/action endpoints for subsequent ranges.
Consequently:

- **Zero** new host FFI RPCs, streaming cursor callbacks, or host-side cache
  layers are added to C FFI, Go, .NET, Dart, Node, or WASM bindings.
- Every host binding produces byte-identical SSR HTML, spacer rules,
  `VirtualSeedV1`, and projected bootstrap state for identical protocol + JSON
  inputs.

---

## Accessibility, keyboard navigation, and source-backed Find

### Native semantics and ARIA position metadata

- Prefer native elements (`<ul>`/`<ol>`+`<li>`, `<table>`+`<thead>`+`<tbody>`+`<tr>`/`<td>`)
  or standard ARIA widgets (`role="listbox"`/`option`, `role="feed"`/`article`,
  `role="grid"`/`row`/`gridcell`).
- Inert spacers always carry `aria-hidden="true" role="presentation"` so
  assistive technologies never count or announce them.
- When total count `N` is known (resident `items.length` or sparse
  `virtual-count`), the client runtime maintains accurate `aria-setsize="<N>"`
  and `aria-posinset="<globalIndex + 1>"` on flat semantic list/option/article/row
  roots (and `aria-rowcount` / `aria-colcount` / `aria-rowindex` / `aria-colindex`
  on 2D grids and ARIA tables), **never overwriting** explicitly authored
  bindings on those attributes. `role="treeitem"` is excluded from automatic
  flat list injection because treeitem `aria-setsize` and `aria-posinset` are
  sibling-scoped within each parent folder, not global flat list counts.
- **Virtualized trees (e.g., Favorites, File Explorer):** Recursive `<for id="...">`
  generates nested DOM (`<ul><li><ul>...`) and is rejected with
  `invalid-virtual-nesting` when combined with `virtual-*`, because nested DOM
  trees force expanded ancestors to wrap unbounded subtrees and break `O(K)`
  memory, fixed row pitch, and windowed SSR. Instead, project visible expanded
  tree nodes into a flat 1D array (or sparse server slice via `virtual-count` +
  `virtual-start` + `@virtual-range`) inside `<div role="tree">` using
  `<for each="row in visibleRows" virtual-row-size="32">` with `role="treeitem"`,
  `aria-level`, sibling `aria-setsize`/`aria-posinset`, `aria-expanded`, and
  CSS `data-depth` indentation.
- `virtual-sticky` headings are real heading elements (`<h2>`..`<h6>`) in exact
  logical DOM order, never cloned visual overlays—so Narrator's Headings list
  never sees duplicates.

### Keyboard materialization before focus transfer

For roving focus, listbox, grid, and jump commands (`Arrow*`, `PageUp`,
`PageDown`, `Home`, `End`):

- `$scrollToIndex(index, { align, behavior, focus })` and
  `$scrollToKey(key, { align, behavior, focus })` return `Promise<boolean>`.
- When the target index is not currently materialized:
  1. Scrolls (and rebases via `virtual/rail.js` if active) to bring the target
     into the active window; in sparse mode, dispatches `@virtual-range` and
     awaits the resulting window update (canceling cleanly if superseded or
     disconnected).
  2. Materializes the target row and awaits `this.$whenRendered()` (including
     measured-height convergence when `virtual/measured.js` is active).
  3. Only after the target DOM exists and is settled, transfers focus to the
     target row (or its first focusable descendant if the row itself is not
     focusable) when `focus: true`.
- Focus never falls through to `document.body` during scrolling, rebasing,
  window eviction, or confirmed item deletion.

### Persistent navigable fallback for Narrator Browse / Scan Mode

Screen readers in virtual-cursor / Browse Mode (notably Windows Edge +
Narrator Scan Mode) walk the live accessibility tree sequentially without
firing pointer scroll events, so they can only read currently materialized DOM
rows.

- Virtualized lists intended for sequential browsing **must** pair with
  persistent, keyboard- and Narrator-reachable range navigation controls (for
  example, server-backed `<a href="?offset=...">` Previous/Next range links
  progressively enhanced to invoke `$scrollToIndex`, or adjacent Previous/Next
  page buttons in a `<nav>` landmark).
- These controls remain visible in the accessibility tree after hydration
  (never hidden with `display: none` or `aria-hidden="true"` once JS starts),
  enabling Narrator Scan Mode users to traverse the entire `N`-item dataset
  reliably and also providing zero-JS pagination.

### Honest source-backed Find (never faking native `Ctrl+F`)

- Virtualization **cannot** make native browser `Ctrl+F` match unmounted items.
  WebUI permanently rejects hijacking `Ctrl+F` with hidden offscreen text
  mirrors or synthetic overlay clones.
- Applications requiring in-list search over virtualized datasets provide an
  explicit **source-backed Find** input (searching the resident array or server
  index) that navigates directly to matches via
  `$scrollToKey(match.id, { align: 'center', focus: true })` alongside a match
  counter and Previous/Next match controls.
- If native browser `Ctrl+F` across all items is mandatory, do not virtualize;
  use plain `<for>` + CSS `content-visibility: auto` + `hidden="until-found"`.

---

## Single-phase release gates

Every gate below is **mandatory** and ships together before merging
virtualization into `main`:

### 1. Tree-shaking and 0 B ordinary-bundle gate

- `packages/webui-framework/src/index-decoupling.test.ts` walks emitted
  `dist/index.js`, `dist/runtime.js`, and `dist/templates-entry.js` and asserts
  zero static or dynamic reachability to any `virtual/*` module and zero
  virtualization tokens in the default graph.
- `packages/webui-delivery/src/bundle-boundaries.test.ts` enforces:
  - **0 B raw, minified, and gzip delta** on the `buffered` profile.
  - Dedicated bundle profiles (`virtualFixed`, `virtualMeasured`, `virtualGrid`,
    `virtualRail`) proving strict layering: `virtualFixed` excludes
    `measured.js`, `grid.js`, `rail.js`; `virtualMeasured` excludes `grid.js`
    and `rail.js`; `virtualGrid` excludes `measured.js` and `rail.js`;
    `virtualRail` excludes `measured.js` and `grid.js`.

### 2. Cross-host conformance and randomized geometry/rebase oracle

- Canonical cross-host fixtures run across **Rust, C FFI, Go, Dart, and .NET** hosts
  and verify byte-identical SSR HTML, spacer rules, `VirtualSeedV1`, and
  field-projected bootstrap state across fixed, measured, end-anchored, sparse,
  sticky, and 2D grid templates.
- A deterministic seeded property-based oracle executes randomized sequences of
  smooth scrolls, wheel flings, scrollbar thumb jumps, dynamic row resizes,
  prepends, appends, mid-list inserts/deletes, and segmented rail rebases
  across `1x`, `1.25x`, `1.5x`, and `2x` DPRs, asserting:
  - Anchor screen-position error **`<= 1 CSS px`** across every operation and
    rail rebase.
  - Strict logical-order === DOM-order monotonicity after every frame.

### 3. SSR zero-remount identity and interaction preservation gate

- Playwright browser E2E suite verifies:
  - Zero remounts on adoption: SSR row element references (`===`) and custom
    element instances are retained with **0** `disconnectedCallback` /
    `connectedCallback` calls on hydration (eager, `w-hydrate="lazy"`,
    `w-hydrate="interaction"`, and streaming `<boundary>`).
  - Live focus, text-input selection range, active IME composition, open
    `popover` / `<dialog>`, and browser scroll restoration survive hydration,
    scrolling out of and back into the viewport, and keyed reordering.
  - Confirmed deletion of a focused leased row moves focus deterministically to
    its logical neighbor and dispatches `virtualfocusrecovered` / live-region
    announcement (never dropping focus to `document.body`).
  - Strict CSP (`style-src 'nonce-...'`, `script-src 'nonce-...'`,
    `require-trusted-types-for 'script'; trusted-types webui`) produces zero
    CSP or Trusted Types violations.

### 4. Blink C++ `memory-infra` oracle

- Measured with Chromium tracing (`disabled-by-default-memory-infra` across
  `blink_gc`, `partition_alloc`, `dom`, `layout`, and `cc`) against a static
  `K`-row reference oracle rendering the same visible row components with zero
  virtualizer:
  - Steady-state native Blink/PartitionAlloc overhead vs static oracle:
    **`<= +512 KiB`**.
  - Scaling dataset size from **`10^4` to `10^7` items** (sparse + rail):
    native Blink/PartitionAlloc delta **`<= +128 KiB`**.
  - Leak test: after **10,000 window changes** followed by forced GC, retained
    DOM nodes, `LayoutObject`s, `AXObject`s, `ResizeObserver` targets, and
    event listeners return to baseline with **0 leaks**.

### 5. Separate V8 JS heap and ArrayBuffer backing-store ceilings

Measured and gated separately (never combined into one opaque memory number):

| Mode | V8 JS heap ceiling | ArrayBuffer backing-store ceiling |
| --- | --- | --- |
| `virtual/fixed.js` | **0** `N`-sized allocations (`O(K + L)` only) | **0** `N`-sized allocations |
| `virtual/measured.js` (resident) | **0** `N`-sized JS object graphs or visited-key maps (`O(K + L)` only) | Exactly **one** `8 * (N + 1)`-byte `Float64Array` |
| `virtual/measured.js` (sparse) | **0** `N`-sized allocations (`O(K + L)` only) | **0** `N`-sized allocations |
| `virtual/grid.js` / `virtual/rail.js` | **0** `N`-sized allocations (`O(K_rows * K_cols + L)` only) | **0** `N`-sized allocations |

### 6. 120 Hz compositor frame-delivery and pure-flat reuse gate

- Measured on both **pinned Chromium** and **shipping Microsoft Edge** at
  **120 Hz** (8.33 ms refresh interval) across realistic Shadow DOM component
  rows (including `@edge/mai-ui`-class components) and pure-flat rows:
  - Presented compositor frames: **`<= 0.5%` missed refreshes** and **0
    consecutive missed refreshes**.
  - Virtualizer main-thread JS execution: **p99 `<= 2.0 ms`** per frame.
  - Resident content completeness: **0 uncovered/blank viewport pixels** during
    bounded scrolling.
- **Pure-flat-row reuse benchmark gate:** Enabling `PURE_FLAT_ROW` head-to-tail
  logical-order reuse by default requires statistically significant wins in
  Blink C++/V8 allocation churn and 120 Hz p99 frame time over mount/unmount on
  both pinned Chromium and shipping Edge.

### 7. Real Windows Edge + Narrator UIA and speech sign-off

- Verified on Windows with **Microsoft Edge + Windows Narrator** (both Scan /
  Browse Mode and Focus Mode) inspecting the UI Automation (UIA) tree and
  spoken output across:
  - Fixed 1D lists (`<ul>` and `role="listbox"`),
  - Variable measured feed and bottom-anchored chat transcript (`virtual-anchor="end"`),
  - Scrollable `<table><tbody>` with `virtual-scroll-root="#id"`,
  - Uniform 2D grid (`role="grid"` with accurate `aria-rowcount` / `aria-colcount` / `aria-rowindex` / `aria-colindex`),
  - Grouped list with `virtual-sticky` real headings (confirming zero duplicate
    headings in Narrator Headings navigation),
  - Persistent navigable fallback controls traversing beyond the initial window
    in Narrator Scan Mode,
  - Confirmed deletion focus transfer + announcement, and
  - Source-backed Find via `$scrollToKey`.

---

## Subsystem ownership and defining sources

| Subsystem | Existing anchors & planned defining sources |
| --- | --- |
| Authoring parser, validation, proofs, diagnostics | `crates/webui-parser/src/diagnostic.rs`, `crates/webui-parser/src/plugin/webui.rs` (planned `virtual` lowering & `PURE_FLAT_ROW` proof) |
| Binary protocol | `crates/webui-protocol/proto/webui.proto` (`WebUIFragmentFor.virtual_config`) |
| Field & range projection | `crates/webui-projection/src/lib.rs`, [specs/projection.md](projection.md) |
| Windowed SSR, nonce spacer styles, `VirtualSeedV1` | `crates/webui-handler/src/plugin/webui.rs`, [specs/hydration.md](hydration.md) |
| Tree-shakeable 4-subpath browser runtime | `packages/webui-framework/src/template-types.ts`, `packages/webui-framework/src/element/diff.ts`, `packages/webui-framework/src/virtual/{fixed,measured,grid,rail}.ts` |
| Decoupling & bundle-budget gates | `packages/webui-framework/src/index-decoupling.test.ts`, `packages/webui-delivery/src/bundle-boundaries.test.ts` |
| Cross-host bindings | Rust (`crates/webui/`), C FFI (`crates/webui-ffi/`), Go, Dart, .NET, Node (`crates/webui-node/`) |
| Public docs & AI reference | `docs/ai.md`, planned `docs/learn/directives/virtual.md` |
