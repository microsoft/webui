# Template syntax, compile-time inlining, and diagnostics contract

This reference specifies the build-time template grammar, directive semantics,
whitespace normalization, compile-time Light-DOM inlining rules, and the stable
diagnostic code inventory owned by `webui-parser` so any clean-room compiler
produces compatible artifacts and actionable errors.

## Directives and bindings

| Construct | Syntax | Semantics |
|---|---|---|
| Escaped text binding | `{{path}}` | HTML-escapes `&`, `<`, `>`, `"`, `'`, `/` (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#x27;`, `&#x2F;`). Missing paths render empty. |
| Localized message | `{{@key}}`, `{{@title "text"}}`, `{{@files count}}`, `{{@results count=n query=term}}` | Escaped text or an inert `title`, `label`, `alt`, `placeholder`, `aria-label` or `aria-description` value. Literal key; one positional or up to 16 named operands. Only paths are reactive. Plain SSR and WebUI support messages, FAST plugins do not. |
| Trusted raw binding | `{{{path}}}` | Emits trusted HTML unescaped (not sanitized by WebUI). Inside HTML raw-text elements (`<style>`, `<script>`), `raw_text_context = true` omits sibling comment range markers. |
| Dynamic attribute | `attr="{{path}}"` / `attr="pre {{path}} post"` | Whole-value bindings omit the attribute when missing or `null`; empty string `""`, `0`, and `false` remain emitted. Mixed attributes retain static text. Whole-value `value` attrs encode `\r` as `&#13;`. |
| Boolean attribute | `?disabled="cond"` | Evaluates a compiled `ConditionExpr`; emits a valueless HTML attribute when true and omits when false. |
| Complex component prop | `:prop="{{path}}"` | Forwards structured state values (objects/arrays/primitives) to child component scope without HTML serialization; unresolved forwarded props shadow outer state as absent rather than `""`. |
| Native live property | `:value="{{path}}"` / `:checked="cond"` / `:selected="cond"` / `:indeterminate="cond"` | On supported native form controls (`<input>` with omitted, non-file, or dynamic `type` — rejecting static `type="file"` at build time and guarding `el.type !== 'file'` at runtime — plus `<textarea>`, `<select>`, `<option>`), writes the live DOM property in the browser and emits the HTML default during SSR (leading LF + escaped content inside empty `<textarea :value>`). |
| Event binding | `@click="{handler(arg)}"`, `@window:<event>`, `@document:<event>`, `.capture`, `.passive` | Compiled into grouped `[name, bindings, flags?]` tuples (`1` = capture, `2` = passive, `3` = both). Root-level host events on `<template shadowrootmode="open" @event>` or unwrapped Light `<template @event>` emit into `re`. Exact `window:` and `document:` prefixes (leaving custom colon-namespaced events like `@cart:updated` untouched) compile into AOT `_evs` target sentinels `-3` (`host.ownerDocument.defaultView`) and `-2` (`host.ownerDocument`) on root `<template>`, `<if>`, and inner elements; they detach synchronously on disconnect, re-attach or migrate on reconnect/adoption without duplicates, and fail closed (`invalid-global-event`) on empty event names, `<for>`, entry-page `<if>`, and `<template w-inline>`. |
| Ref binding | `w-ref="{name}"` | Stripped from SSR HTML and compiled static client HTML; compiled directly into AOT client slot/ref resolution (and protocol IR `rf`). Unbraced `w-ref="name"` is rejected with `invalid-w-ref`. |
| Conditional | `<if condition="expr" [lazy[="intent\|idle\|eager\|demand"]] [@window:*\|@document:*]>...</if>` | Compile-time directive; not emitted as a browser element. Lazy bodies compile into `client_fragments` and bundler-split AOT ES modules (`aot/lazy/<slug>.client.mjs`). Optional `@window:*` / `@document:*` attributes bind global listeners scoped to the `<if>` block's live view. |
| Repeat | `<for each="item in collection" [key="{{item.id}}"] [id="name"] [virtual-*]>...</for>` | Compile-time directive; `key` MUST be braced (`{{item}}` or `{{item.field}}`). Named `<for id="name">` allows finite data-driven recursive reuse without expanding at callsites. |
| Route & Outlet | `<route path="..." component="..." [exact] [query="a,b"] [keep-alive] [pending="..."] [error="..."]>`, `<outlet />` | Nested route tree inside the fragment graph; at most one `<outlet />` per component (`multiple-outlets`). |
| Streaming boundary | `<boundary name="..." [key="{{...}}"] [defer]>[<fallback>...</fallback>]...</boundary>` | Cannot nest (`nested-boundary`) or execute inside `<for>` (`boundary-in-repeat`). Out-of-order deferral (`defer` / `<fallback>`) is forbidden inside ShadowRoots (`boundary-not-deferrable`) and foreign namespaces (`<svg>`, `<math>`). |

The message scanner reads at most 4096 bytes of trimmed expression. Outside
quoted literals, ASCII whitespace separates operands. The key is an ASCII
identifier optionally followed by dotted segments; hyphens are allowed after
the initial character of a segment. Named arguments use `name=value` without
whitespace around `=`. Values are paths, finite decimal literals, or quoted
text. Quotes protect embedded `}}`. Resolve paths in the original lexical
scope and sort named operands by name before assigning slots. Reject raw
messages, computed keys and executable contexts. See
[immutable translations](i18n.md) for the
release linker and loading contract.

## Whitespace and HTML5 text normalization

- Source CR/CRLF (`\r\n`, `\r`) normalizes to LF (`\n`).
- Whitespace-only text nodes containing a line break (`\n`) between structural
  elements/directives are dropped identically in SSR and compiled client `h`;
  inline spaces and tabs are preserved.
- Inside whitespace-preserving elements (`<pre>`, `<textarea>`, `<listing>`,
  `<script>`, `<style>`, inert `<template>` without `shadowrootmode`, `<xmp>`,
  `<plaintext>`) and all of their descendants — including extracted `<if>`,
  `<for>`, and shared named `<for id>` bodies — formatting whitespace is
  preserved identically in both SSR and compiled client `h`.
- Nested HTML-namespace `<template>` elements inside WebUI components remain
  inert static markup (their descendants live in `HTMLTemplateElement.content`
  rather than live DOM and are unnumbered in `l`). HTML `<template>` must use a
  paired `</template>` closing tag — self-closing `<template />` fails with
  `unclosed-html-tag` because HTML ignores `/` on non-void elements. Dynamic
  bindings, `w-ref`, and `@event` on the `<template>` element itself are live,
  while dynamic bindings, directives (`<if>`, `<for>`), `w-ref`, and `@event`
  *inside* an inert HTML `<template>` fail the build with
  `inert-template-binding` (virtualized `<for>` continues to report
  `invalid-virtual-host-container`). A `<template>` inside a dynamically
  encoded MathML `<annotation-xml encoding="{{...}}">` (outside a direct
  `<svg>` child) also fails with `inert-template-binding` because its HTML vs.
  MathML namespace is runtime-dependent. Foreign-namespace `<template>`
  elements (inside `<svg>` / `<math>`) keep ordinary live child numbering and
  honor self-closing `<template />` per HTML5 §13.2.6.5.
- Formatting indentation surrounding bindings inside a single text run is
  preserved verbatim in both SSR fragments and client `tx` static parts; state
  values are never trimmed.
- Leading LF immediately after `<pre>`, `<textarea>`, or `<listing>` follows
  HTML5 parsing before client text assignment.

## Compile-time Light-DOM inlining and `<template w-inline>`

1. **Automatic pure Light-DOM leaf inlining** (enabled on `--plugin webui`
   unless `--keep-client-templates` or pending projection barrier is active):
   - Eligible only when the component is effective Light DOM, has no authored
     `.ts`/`.js` sibling, `component_modules` entry, local `.define('tag')`
     registration, or projection-manifest class, defines no CSS `--*` custom
     properties, has no `w-render`/`w-hydrate` policy, and contains none of
     `<slot>`, `<script>`, `<style>`, `<boundary>`, `<route>`, `<outlet>`,
     `<if lazy>`, named `<for id>`, virtual repeat, `@event`, or `w-ref`.
     Keep localized leaves and localized invocation attributes materialized
     unless the author opts into explicit inline expansion.
   - Eligibility is **all-or-nothing** per custom element tag across the build
     within bounded depth/growth limits.
   - Expansion preserves the outer `<leaf-tag>` element, strips `:prop` from
     the opening tag, substitutes host inputs into enclosing scope with
     `<for>` variable alpha-capture safety and shadowed-absent forwarding, and
     retains paired `.css` as a style-only resource in exact cascade order.
   - Soundness invariant: plain SSR HTML and effective CSS cascade order of an
     inlined build must match the non-inlined build for every state.
2. **Explicit `<template w-inline>` / `<template w-inline="host">`**:
   - Scriptless Light-DOM fragments expand at compile time with static `<slot>`
     and `<slot name="...">` projection, strict lexical prop isolation, and
     caller `class`/`style`/attribute/`@event`/`w-ref`/`key` passthrough while
     emitting zero standalone client component modules.

## Stable diagnostic code inventory (105 codes)

Build-time authoring errors return `ParserError::Template(Box<Diagnostic>)`
(and non-fatal warnings such as `unthemed-token` emit `Diagnostic::warning`)
with a plain color-free message, `--> owner:line:column` span, source snippet,
actionable `help:`, and one of these stable machine-readable codes (defined in
`crates/webui-parser/src/diagnostic.rs`):

- **Loops & virtualization (22):** `missing-for-each`, `invalid-for-each`,
  `invalid-for-identifier`, `invalid-for-key`, `invalid-for-id`,
  `duplicate-for-id`, `unknown-for-id`, `incompatible-for-item`,
  `conflicting-virtual-sizing`, `missing-virtual-sizing`,
  `unknown-virtual-attribute`, `invalid-virtual-size`, `missing-virtual-key`,
  `invalid-virtual-scroll-root`, `invalid-virtual-anchor`,
  `invalid-virtual-sparse`, `invalid-virtual-grid`, `invalid-virtual-overscan`,
  `invalid-virtual-ssr-count`, `invalid-virtual-nesting`,
  `invalid-virtual-host-container`, `invalid-virtual-sticky`.
- **Conditionals, expressions & lazy (8):** `missing-if-condition`, `invalid-if-condition`,
  `invalid-if-attribute`, `invalid-lazy-attribute`, `unsupported-lazy-plugin`,
  `unsupported-condition-operators`, `invalid-binding-expression`,
  `invalid-boolean-condition`.
- **Localization (5):** `invalid-message-expression`, `unsupported-message-context`,
  `unsupported-message-plugin`, `invalid-i18n-catalog`, `i18n-invalid-manifest`.
- **Components, events, refs & native properties (15):** `unknown-component`,
  `invalid-event-handler`, `scriptless-event-handler`, `invalid-event-modifier`,
  `invalid-global-event`, `invalid-w-ref`, `invalid-root-template-attribute`,
  `unsupported-native-property`, `invalid-native-property`,
  `conflicting-native-property`, `scriptless-client-property`,
  `native-control-attribute`, `invalid-component-render-policy`,
  `missing-render-reservation`, `invalid-render-reservation`.
- **HTML structure & safety (9):** `unclosed-html-tag`, `malformed-html-tag`,
  `unexpected-closing-tag`, `unterminated-html-comment`,
  `unterminated-html-declaration`, `excessive-nesting`, `recursive-template`,
  `dynamic-annotation-xml-noscript`, `inert-template-binding`.
- **DOM mode, Light CSS & tokens (12):** `light-dom-slot`,
  `invalid-shadow-root-mode`, `invalid-shadow-root-option`,
  `reserved-light-dom-marker`, `light-scope-collision`,
  `unsupported-light-css`, `fast-light-dom-unsupported`,
  `dynamic-light-keyframe`, `invalid-css`, `missing-theme-token`,
  `unthemed-token` *(warning)*, `multiple-outlets`.
- **Streaming boundaries (17):** `missing-boundary-name`,
  `invalid-boundary-name`, `duplicate-boundary-name`, `missing-boundary-key`,
  `boundary-in-repeat`, `invalid-boundary-key`, `invalid-boundary-attribute`,
  `invalid-boundary-fallback`, `boundary-not-deferrable`,
  `too-many-boundaries`, `hydration-read-limit`, `nested-boundary`,
  `boundary-crosses-scope`, `boundary-outside-body`,
  `boundary-in-foster-context`, `invalid-route-boundary-placement`,
  `authored-webui-hydrate`.
- **Modules, preloads & component assets (10):** `ambiguous-module-entry`,
  `excessive-module-preloads`, `unsafe-module-preload`,
  `component-assets-with-routes`, `component-assets-with-lazy`,
  `invalid-component-module`, `unknown-component-module`,
  `lazy-component-without-module`, `lazy-static-import-defeat`,
  `unreachable-component-module`.
- **Inline fragments & static slots (7):** `invalid-inline-fragment`,
  `inline-fragment-with-script`, `invalid-light-slot`, `duplicate-light-slot`,
  `unknown-slot-name`, `unslotted-light-content`,
  `ambiguous-fragment-attr-target`.

## Defining sources

- `crates/webui-parser/src/diagnostic.rs`
- `crates/webui-parser/src/lib.rs`
- `crates/webui-parser/src/inline_light_dom/`
- `crates/webui-parser/src/native_property.rs`
