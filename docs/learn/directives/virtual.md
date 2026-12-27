---
title: "Virtualized lists and grids"
description: "Render large lists, chat timelines, sparse server-windowed datasets, and uniform 2D grids with opt-in tree-shakeable virtualization."
---

# Virtualized `<for>` Lists and Grids

Add `virtual-*` attributes to `<for>` when rendering large collections, heavy
Shadow DOM component rows, live chat transcripts, or dense 2D grids so the
browser keeps only the visible viewport window mounted in the DOM.

Virtualization is **strictly opt-in**. Pages that do not import a virtual
subpath ship no virtualization code.

## Setup: opt-in subpath imports

Import only the subpath(s) your application uses **once before
`startRuntime()`**:

```ts
// Fixed-height 1D lists:
import '@microsoft/webui-framework/virtual/fixed.js';

// Variable-height measured 1D lists (also installs fixed.js):
import '@microsoft/webui-framework/virtual/measured.js';

// Uniform 2D grids (also installs fixed.js):
import '@microsoft/webui-framework/virtual/grid.js';

// Datasets whose total scroll extent can exceed safe native scroll limits:
import '@microsoft/webui-framework/virtual/rail.js';

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
startRuntime();
```

If a template uses `<for virtual-*>` without importing its virtual subpath,
development builds log a warning naming the missing import, inert SSR spacer
elements are stripped cleanly during hydration (including when state is
deferred), and the list falls back safely to ordinary repeat rendering without
crashing.

## Custom-element row lifecycle

Virtualization keeps only the visible viewport window (plus overscan and active
focus/IME/popover interaction leases) mounted in the DOM. Non-leased rows fire
`disconnectedCallback` when scrolled out of the active window and mount fresh
instances (`connectedCallback`) when scrolled back in:

- Clean up timers, subscriptions, and in-flight requests in
  `disconnectedCallback`.
- Store persistent row state (selection, draft edits, loaded data) in parent or
  application state rather than private custom-element instance fields.
- In `virtual-estimate-size` mode, collapsing a row to `0px` (`display: none`)
  and responsive container width resizes re-measure automatically.

## When to use virtualization (and when not to)

| Workload | Recommended pattern |
| --- | --- |
| Short lists | Plain `<for>` — preserves native `Ctrl+F`, printing, and full text selection with no extra JavaScript. |
| Medium static or document lists | Plain `<for>` with CSS `content-visibility: auto; contain-intrinsic-block-size: auto <height>` (and `hidden="until-found"` for collapsed sections). Use `contain-intrinsic-block-size` so inline width does not collapse in flex/grid layouts. |
| Large lists, heavy component rows, live chat/log feeds, or dense 2D grids | `<for virtual-*>` with `key="{{item.id}}"` and the matching `@microsoft/webui-framework/virtual/*` import. (Virtualized rows intentionally omit `content-visibility: auto` so overscan stays pre-painted, `ResizeObserver` measures accurately, and focus rings/popovers/tables are never clipped.) |

## Authoring attributes

Every virtualized `<for>` requires one sizing attribute (`virtual-row-size` for
fixed heights, or `virtual-estimate-size` for **variable row heights**) and a
compiler-only `key` attribute on `<for>` or on its row root element (not both). Sizing attributes accept
bare pixel numbers (`"44"`) or CSS length units (`px`, `rem`, `em`, `lh`, `vh`,
`vw`, `pt`, etc. — e.g. `"2.75rem"` or `"3em"`). Non-pixel units emit native CSS
units in SSR spacers and resolve live on the client via an inert `ResizeObserver`
probe with zero per-scroll style readbacks.

| Attribute | Purpose |
| --- | --- |
| `virtual-row-size="<length>"` | Fixed row height (e.g. `"44"`, `"44px"`, `"2.75rem"`, `"3em"`). Mutually exclusive with `virtual-estimate-size`. |
| `virtual-estimate-size="<length>"` | **Variable row heights:** initial height estimate (e.g. `"148"`, `"9rem"`) measured automatically via a single Document-shared `ResizeObserver` and Fenwick prefix tree (import `@microsoft/webui-framework/virtual/measured.js`). Mutually exclusive with `virtual-row-size`. |
| `key="{{item.id}}"` | Required on `<for>` or on its row root element (not both) to keep identity, focus, IME, and popovers attached to items. |
| `virtual-scroll-root="#id" \| "window"` | Optional. Defaults to the immediate parent of `<for>`. Use `#id` for an ancestor scroll container in the same template (such as a wrapper around `<table><tbody>` or a shared header+list pane) or `"window"` for full-page scrolling. |
| `virtual-anchor="start" \| "end"` | Optional. Defaults to `"start"`. Use `"end"` for chat transcripts and live log feeds that follow the bottom, detach on upward scroll, reattach at the bottom, and keep reading position stable when older items prepend. |
| `virtual-count="{{total}}"` + `virtual-start="{{offset}}"` + `@virtual-range="{onRange(e)}"` | Optional sparse / server-windowed mode for very large datasets where the page keeps only a bounded slice in memory. State and fetching remain application-owned. |
| `virtual-column-size="<length>"` + `virtual-columns="{{cols}}"` | Optional uniform 2D grid mode (requires `virtual-row-size`; accepts `px`, `rem`, `em`, `vw`, etc.; import `virtual/grid.js`). |
| `virtual-overscan="<n>"` | Optional explicit integer row overscan override (`0..64`). Omit to use the velocity-aware default. |
| `virtual-ssr-count="<n>"` | Optional server-only integer cap (`0..1000`) on SSR-rendered rows (default: `40` for resident 1D lists, full supplied slice for sparse 1D lists, `12` row tracks for 2D grids). Unrendered rows fold into spacer height so Frame-0 scroll extent stays exact. Set `"0"` to emit only spacers during SSR. |
| `virtual-sticky` | Optional on a direct-child heading inside a conditional `<if>` branch of a resident (non-sparse) 1D block or list `<for>` to pin the active section heading with native CSS `position: sticky`. Rejected at build time when combined with sparse mode (`virtual-count`), `<tbody>`, or 2D grids because off-slice preceding headings are not resident in memory. |

## Common scenarios

### Fixed-height list

```html
<div class="inbox-viewport" role="listbox" aria-label="Messages">
  <for each="msg in messages" virtual-row-size="52">
    <mail-row key="{{msg.id}}" role="option" subject="{{msg.subject}}"></mail-row>
  </for>
</div>
```

### Variable-height feed

```html
<div class="feed-viewport" role="feed" aria-label="Activity">
  <for each="post in posts" virtual-estimate-size="148">
    <feed-card key="{{post.id}}" role="article" body="{{post.body}}"></feed-card>
  </for>
</div>
```

### Outer scroll container (`<table><tbody>`, shared header, or `window`)

```html
<div id="audit-scroll" class="table-scroll">
  <table>
    <thead>
      <tr><th>Time</th><th>Actor</th><th>Summary</th></tr>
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

In a shared `#id` scroll container, put the header and footer alongside the
element containing `<for>`. Once you've scrolled into a fixed-size list,
prepending or appending rows keeps the current keyed row in place, even when
the footer is visible. You don't need to disable browser scroll anchoring on
the shared container.

For outer `#id` and `"window"` scroll roots, normal-flow resizes and
insertions/removals of preceding content refresh the list origin automatically
without scroll-time layout reads. Position-only moves that do not change box
sizes or ancestor `childList` (such as CSS `transform` or `top`/`inset`
animations on the list or an ancestor) are not tracked automatically while the
list stays near the viewport; prefer normal-flow layout changes or a
self-scrolling container (omitting `virtual-scroll-root`) for animated panes.

### Bottom-anchored chat transcript

```html
<div class="transcript" role="log" aria-live="off">
  <for each="turn in turns" virtual-estimate-size="96" virtual-anchor="end">
    <chat-turn key="{{turn.id}}" text="{{turn.text}}"></chat-turn>
  </for>
</div>
```

### Sparse server-windowed list

```html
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

### Uniform 2D grid

```html
<div class="gallery-viewport" role="grid" aria-label="Icons">
  <for each="icon in icons"
    virtual-row-size="96"
    virtual-column-size="96"
    virtual-columns="{{columnsPerRow}}">
    <icon-cell key="{{icon.id}}" role="gridcell" name="{{icon.name}}"></icon-cell>
  </for>
</div>
```

### Grouped list with sticky section headers

> `virtual-sticky` is supported on resident (non-sparse) 1D block and list
> `<for>` loops. Combining `virtual-sticky` with sparse mode
> (`virtual-count`/`virtual-start`/`@virtual-range`), `<tbody>`, or 2D grids is
> rejected at build time with `invalid-virtual-sticky`.

```html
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

### Virtualized tree (Favorites, File Explorer)

Recursive `<for id="...">` produces nested DOM (`<ul>`/`<li>`) and cannot be
combined with `virtual-*` (`invalid-virtual-nesting`). To virtualize a large
tree such as Favorites with bounded memory and uniform row height, flatten
currently visible expanded nodes into a 1D array (or sparse server slice) and
render flat `role="treeitem"` rows with WAI-ARIA hierarchy attributes and CSS
`data-depth` indentation:

```html
<div class="favorites-tree" role="tree" aria-label="Favorites">
  <for each="row in visibleFavorites" virtual-row-size="32">
    <div key="{{row.id}}"
      role="treeitem"
      tabindex="-1"
      aria-level="{{row.level}}"
      aria-setsize="{{row.siblingCount}}"
      aria-posinset="{{row.siblingPos}}"
      aria-expanded="{{row.expandedAttr}}"
      data-depth="{{row.level}}"
      @click="{toggleOrOpen(row.id)}">
      {{row.title}}
    </div>
  </for>
</div>
```

### Tuning the SSR row window (`virtual-ssr-count`)

By default, windowed SSR renders up to `40` rows for resident 1D lists (or `12`
row tracks for 2D grids) and folds remaining items into inert spacer heights.
Use `virtual-ssr-count="<n>"` (`0..=1000`) to match your above-the-fold
viewport height and avoid emitting excess SSR DOM nodes that hydration would
immediately trim:

```html
<div class="inbox-viewport" role="listbox" aria-label="Messages">
  <for each="msg in messages" virtual-row-size="52" virtual-ssr-count="16">
    <mail-row key="{{msg.id}}" role="option" subject="{{msg.subject}}"></mail-row>
  </for>
</div>
```

- Unrendered trailing rows fold into `bottomPx` (or leading rows into `topPx`
  with `virtual-anchor="end"`), keeping Frame-0 scroll height exact with zero
  layout shift on hydration.
- Setting `virtual-ssr-count="0"` emits only the inert spacers sized to the full
  scroll extent and lets client hydration populate the visible viewport rows on
  mount.
- `virtual-ssr-count` is server-only and adds zero bytes to client template
  metadata.

## Programmatic jump and source-backed Find

Virtualization keeps unmounted items out of the DOM, so native browser `Ctrl+F`
only searches mounted rows. Provide an application search input backed by your
data source and jump directly to matches with `$scrollToKey()` or
`$scrollToIndex()`:

```ts
await this.$scrollToKey(matchId, { align: 'center', focus: true });
await this.$scrollToIndex(0, { align: 'start', focus: true });

// When a component hosts multiple virtualized lists, select the target repeat by 0-based index or container element:
await this.$scrollToKey(matchId, { target: 1, align: 'start' });
```

## Accessibility and screen-reader browse mode

- Use native list/table markup (`<ul>`/`<li>`, `<table>`/`<tbody>`/`<tr>`) or
  standard ARIA widget roles (`listbox`/`option`, `feed`/`article`,
  `grid`/`row`/`gridcell`).
- Pair virtualized lists with persistent keyboard-reachable range navigation
  controls (for example, server-backed Previous/Next range links or buttons)
  so screen readers in virtual-cursor browse mode and zero-JS sessions can
  traverse the entire dataset.
- Listen for cancelable `virtualfocusrecovered` events on the host component if
  you want to customize status announcements when a focused item is deleted.
