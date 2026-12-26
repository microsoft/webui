# CSS minification, style closures, bundling, and tokens contract

This reference specifies the build-time CSS scanning/minification invariants,
DOM tree style ownership, per-component strategy overrides, bundling legality,
and design-token resolution shared by `webui-css`, `webui-tokens`,
`webui-parser`, `webui-handler`, and `@microsoft/webui-framework`.

## CSS minifier (`webui-css`) invariants

`minify_css` / `minify_css_into` operates iteratively with **zero recursion**
and **zero regular expressions**, and MUST uphold four observable invariants:

1. **Panic-freedom & convergence:** Arbitrary UTF-8 (including malformed
   unclosed strings, comments, or unbalanced braces) never panics and reaches a
   fixed point within at most two passes (`minify(minify(minify(s))) == minify(minify(s))`),
   with strict idempotence (`minify(minify(s)) == minify(s)`) on valid CSS.
2. **Semantic equivalence:** Computed browser styles for minified CSS must match
   unminified CSS across selectors (`:host(...)`, `::slotted(...)`, `:not(...)`,
   escaped identifiers like `.foo\:bar`), `calc(...)` whitespace around `+`/`-`,
   strings (`content: "..."`), and media/layer/container at-rules.
3. **Custom property preservation:** Every `--name` declaration and `var(--name,
   fallback)` reference must survive minification intact, including fallback
   commas and whitespace-sensitive values (e.g., empty custom properties `--x: ;`).
4. **Cascade & escape preservation:** Rule order is never reordered across
   potentially overlapping selectors, and CSS hex escapes (`\31 `) preserve
   their trailing delimiter space when followed by a hex digit.

## Effective DOM mode and CSS tree ownership

- **Effective DOM mode:**
  - Sole top-level `<template shadowrootmode="open">` -> **Shadow DOM**.
  - Sole bare top-level `<template>` (or `<template w-inline>`) -> **Light DOM**.
  - Unwrapped component template -> inherits build default (`DomStrategy::Shadow`
    unless `--dom light` was selected).
- **CSS tree boundaries:**
  - A **Document** starts a CSS tree; every **ShadowRoot** starts a new isolated
    CSS tree.
  - Light-DOM descendants contribute their CSS (in first-discovery cascade
    order) to their containing tree's `ComponentStyleClosure`.
  - Shadow-DOM descendants own their own closure keyed by their component tag.
  - Lazy `<if lazy>` bodies own separate closures; exclusive lazy Light CSS
    must never leak into the enclosing eager closure.
  - Inlined Light-DOM leaves and `<template w-inline>` fragments retain their
    paired `.css` as style-only resources in exact cascade order.

## CSS delivery strategies & per-component overrides

- Build-wide default: `WebUIProtocol.css_strategy` (`Link`, `Style`, or `Module`).
- Optional per-component (`ComponentData.css_strategy`) and per-chunk
  (`StyleChunk.css_strategy`) overrides supersede the build default across Rust
  SSR, AOT Rust/JS codegen, lazy region modules, partial navigation, and browser
  installers.
- **Inline `<style>` safety:** Any CSS emitted inside `<style>...</style>` must
  escape mixed-case `</style` sequences as `<\/style` (`style_text_needs_escape`
  must agree 100% with the writer).
- **`css: null` SSR harvesting:** Static inline `Style` resources rendered into
  compiler-proven Document `<head>` or ShadowRoot positions may carry `css: null`
  in `#webui-data` or streaming checkpoints (with at most one `data-ws-style`
  claim per resource per streaming response) only when escaping/normalization did
  not alter the CSS text.

## CSS bundling legality

Optional CSS bundling (`--css-bundle`) may concatenate component styles into a
`StyleChunk` **if and only if**:

1. Every component in the chunk shares the **same effective `CssStrategy`**.
2. Every consuming CSS tree (`style_closures`) requires **all** components in
   the chunk in the **same contiguous cascade order** — delivering a chunk must
   never over-deliver unused styles or alter cascade precedence.
3. Exclusive lazy closures remain independent consumers and cannot promote
   lazy-only rules into an eager chunk.

## Design tokens (`webui-tokens`)

- The CSS scanner extracts every `var(--name)` usage (excluding local `--name:`
  definitions that are purely private) into `WebUIProtocol.tokens` (sorted,
  deduplicated).
- Theme resolution resolves referenced tokens and chained fallbacks at
  build/serve time; unresolved required tokens fail explicitly with the
  `missing-theme-token` error, while tokens with a literal `var()` fallback
  that no theme defines emit the non-fatal `unthemed-token` warning.

## Defining sources

- `crates/webui-css/src/` & `verification/rust/tests/proptest_css.rs`
- `crates/webui-tokens/src/`
- `crates/webui-parser/src/css_parser.rs` & `crates/webui-parser/src/css_light.rs`
- `crates/webui-handler/src/html_encode.rs` (`style_text_needs_escape`)
