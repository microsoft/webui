# microsoft-webui-css

Zero-dependency, `wasm32`-clean CSS lexical scanner and minifier built for [WebUI](https://microsoft.github.io/webui).

## Highlights

- **Zero runtime dependencies** (`std`-only, `unsafe_code = "deny"`, no regex, no recursion).
- **Modern CSS safe:** handles Shadow DOM (`:host`, `::slotted`, `::part`, `:state`), `@layer`, `@scope`, `@supports`, `@container`, `@starting-style`, `@position-try`, `@property`, CSS Nesting (`&`), custom property space toggles (`--empty: ;`, `var(--x, )`), math functions (`calc()`, `min()`, `max()`, `clamp()`), CSS escapes, and unquoted `url(...)`.
- **Extensible comment hook:** preserves legal comments (`/*! ... */`, `@license`, `@preserve`) by default, with optional line-comment support and a zero-allocation `classify_comment` predicate for template engines.

## Usage

```rust
use webui_css::{minify_css, minify_css_into, CssMinifyOptions};

let css = r#"
/* comment */
:host([size="small"]) {
    padding: 0px 0.5rem;
    color: #aabbcc;
}
"#;

let minified = minify_css(css, CssMinifyOptions::default());
assert_eq!(minified, ":host([size=small]){padding:0 .5rem;color:#abc}");

// Reuse an existing buffer to avoid per-stylesheet allocations.
let mut out = String::with_capacity(css.len());
minify_css_into(css, CssMinifyOptions::default(), &mut out);
```
