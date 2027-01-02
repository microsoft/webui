// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Centralized, structured diagnostics for build-time template-authoring
//! mistakes.
//!
//! Every "the developer wrote invalid template syntax" problem is described by
//! a [`Diagnostic`] so they share one consistent shape (title + location +
//! offending snippet + actionable `help`). A [`Diagnostic`] is **plain data**:
//! it carries no color and never decides whether output is a terminal.
//!
//! Presentation is the responsibility of the **entry point**, not the library:
//! - `webui-cli` reads the structured fields and colorizes them with
//!   `console::style()` for a friendly terminal report.
//! - `webui-ffi`, `webui-node`, and `webui-wasm` surface the plain
//!   [`fmt::Display`] text through their own error channel
//!   (`webui_last_error`, `napi::Error`, `JsValue`) so the host application can
//!   handle it however it likes.
//!
//! A [`Diagnostic`] reaches those consumers as the payload of
//! [`crate::ParserError::Template`]; its [`fmt::Display`] renders the plain
//! report below:
//!
//! ```text
//! error: invalid @pointerdown handler [invalid-event-handler]
//!   in component <mail-inbox-page> · element <button>
//!     @pointerdown="e.preventDefault()"
//!   help: use @pointerdown="{handler()}" or @pointerdown="{handler(e)}" to pass the event
//! ```

use std::fmt;
use std::fmt::Write as _;

/// Severity of a [`Diagnostic`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// A fatal authoring error — the build cannot continue.
    Error,
    /// A non-fatal warning — the build continues. Surfaced e.g. for CSS tokens
    /// used only with a literal `var()` fallback and absent from every theme.
    Warning,
}

impl Severity {
    /// Human label printed before the title (`error` / `warning`).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

/// Stable, machine-readable diagnostic codes.
///
/// Each constant is a permanent identifier for one class of authoring mistake.
/// The code is rendered alongside every diagnostic and emitted as a structured
/// field by `webui build --format json`, so editors, CI, and AI assistants can
/// map an error to a deterministic fix or docs page regardless of the
/// human-readable wording. Treat these as a stable API surface — rename only
/// with a deliberate, documented migration.
pub mod codes {
    /// `<for>` element is missing its required `each` attribute.
    pub const MISSING_FOR_EACH: &str = "missing-for-each";
    /// `<for each>` value is not of the form `item in collection`.
    pub const INVALID_FOR_EACH: &str = "invalid-for-each";
    /// `<for each>` item or collection name uses disallowed characters.
    pub const INVALID_FOR_IDENTIFIER: &str = "invalid-for-identifier";
    /// An explicit repeat key is malformed or used on an invalid element.
    pub const INVALID_FOR_KEY: &str = "invalid-for-key";
    /// `<for>` has an invalid, conflicting, or unsupported identifier attribute.
    pub const INVALID_FOR_ID: &str = "invalid-for-id";
    /// More than one `<for>` body defines the same identifier in one file.
    pub const DUPLICATE_FOR_ID: &str = "duplicate-for-id";
    /// A named `<for>` reference has no definition in its owning file.
    pub const UNKNOWN_FOR_ID: &str = "unknown-for-id";
    /// A named `<for>` reference uses a different item variable from its body.
    pub const INCOMPATIBLE_FOR_ITEM: &str = "incompatible-for-item";
    /// `<for>` specifies both `virtual-row-size` and `virtual-estimate-size`.
    pub const CONFLICTING_VIRTUAL_SIZING: &str = "conflicting-virtual-sizing";
    /// `<for>` has `virtual-*` or `@virtual-range` without `virtual-row-size` or `virtual-estimate-size`.
    pub const MISSING_VIRTUAL_SIZING: &str = "missing-virtual-sizing";
    /// `<for>` has an unrecognized `virtual-*` or `@virtual-*` attribute.
    pub const UNKNOWN_VIRTUAL_ATTRIBUTE: &str = "unknown-virtual-attribute";
    /// A `virtual-*-size` attribute is not a positive finite CSS length literal.
    pub const INVALID_VIRTUAL_SIZE: &str = "invalid-virtual-size";
    /// A virtualized `<for>` lacks a compiler-only `key` attribute on its row element.
    pub const MISSING_VIRTUAL_KEY: &str = "missing-virtual-key";
    /// `virtual-scroll-root` is malformed or does not match a static ancestor element.
    pub const INVALID_VIRTUAL_SCROLL_ROOT: &str = "invalid-virtual-scroll-root";
    /// `virtual-anchor` is not `start` or `end`, or `end` is combined with a 2D grid.
    pub const INVALID_VIRTUAL_ANCHOR: &str = "invalid-virtual-anchor";
    /// Sparse virtualization attributes (`virtual-count`, `virtual-start`, `@virtual-range`) are incomplete or invalid.
    pub const INVALID_VIRTUAL_SPARSE: &str = "invalid-virtual-sparse";
    /// 2D grid attributes (`virtual-column-size`, `virtual-columns`) are incomplete or invalid.
    pub const INVALID_VIRTUAL_GRID: &str = "invalid-virtual-grid";
    /// `virtual-overscan` is not an integer in `0..=64`.
    pub const INVALID_VIRTUAL_OVERSCAN: &str = "invalid-virtual-overscan";
    /// `virtual-ssr-count` is not an integer in `0..=1000`.
    pub const INVALID_VIRTUAL_SSR_COUNT: &str = "invalid-virtual-ssr-count";
    /// A virtualized `<for>` is nested inside another `<for>`, recursive, or contains a `<boundary>`.
    pub const INVALID_VIRTUAL_NESTING: &str = "invalid-virtual-nesting";
    /// A virtualized `<for>` sits inside a container that cannot hold host-valid inert spacers.
    pub const INVALID_VIRTUAL_HOST_CONTAINER: &str = "invalid-virtual-host-container";
    /// `virtual-sticky` is placed outside a valid 1D block/list virtualized `<for>`.
    pub const INVALID_VIRTUAL_STICKY: &str = "invalid-virtual-sticky";
    /// `<if>` element is missing its required `condition` attribute.
    pub const MISSING_IF_CONDITION: &str = "missing-if-condition";
    /// `<if condition>` value is not a parseable expression.
    pub const INVALID_IF_CONDITION: &str = "invalid-if-condition";
    /// The if directive has an unsupported attribute.
    pub const INVALID_IF_ATTRIBUTE: &str = "invalid-if-attribute";
    /// `lazy` names an unknown prefetch trigger.
    pub const INVALID_LAZY_ATTRIBUTE: &str = "invalid-lazy-attribute";
    /// The selected client plugin does not support deferred component metadata.
    pub const UNSUPPORTED_LAZY_PLUGIN: &str = "unsupported-lazy-plugin";
    /// A component tag has no matching registered component.
    pub const UNKNOWN_COMPONENT: &str = "unknown-component";
    /// An `@event` handler value is not a valid `{handler()}` expression.
    pub const INVALID_EVENT_HANDLER: &str = "invalid-event-handler";
    /// A scriptless HTML component contains event bindings and needs authored JS.
    pub const SCRIPTLESS_EVENT_HANDLER: &str = "scriptless-event-handler";
    /// A `w-ref` binding is missing its required `{braces}`.
    pub const INVALID_W_REF: &str = "invalid-w-ref";
    /// An HTML element is missing its closing tag.
    pub const UNCLOSED_HTML_TAG: &str = "unclosed-html-tag";
    /// An HTML tag could not be parsed (missing `>`, stray `<`, …).
    pub const MALFORMED_HTML_TAG: &str = "malformed-html-tag";
    /// A closing tag has no matching opening tag.
    pub const UNEXPECTED_CLOSING_TAG: &str = "unexpected-closing-tag";
    /// An unwrapped Light DOM component contains a native `<slot>`.
    pub const LIGHT_DOM_SLOT: &str = "light-dom-slot";
    /// A declarative Shadow DOM wrapper has an unsupported mode or placement.
    pub const INVALID_SHADOW_ROOT_MODE: &str = "invalid-shadow-root-mode";
    /// A declarative Shadow DOM option (`shadowrootdelegatesfocus`,
    /// `shadowrootclonable`, `shadowrootserializable`, or
    /// `shadowrootreferencetarget`) has an invalid value, dynamic binding,
    /// duplicate declaration, or placement.
    pub const INVALID_SHADOW_ROOT_OPTION: &str = "invalid-shadow-root-option";
    /// Legacy code for the removed compiler-owned Light DOM marker diagnostic.
    #[deprecated(note = "Light DOM no longer generates compiler-owned markers")]
    pub const RESERVED_LIGHT_DOM_MARKER: &str = "reserved-light-dom-marker";
    /// Legacy code for the removed Light DOM scope-collision diagnostic.
    #[deprecated(note = "Light DOM no longer generates compiler-owned markers")]
    pub const LIGHT_SCOPE_COLLISION: &str = "light-scope-collision";
    /// Light component CSS contains a Shadow-only selector.
    pub const UNSUPPORTED_LIGHT_CSS: &str = "unsupported-light-css";
    /// Compatibility alias for the FAST-owned Light DOM diagnostic code.
    pub const FAST_LIGHT_DOM_UNSUPPORTED: &str =
        crate::plugin::fast::diagnostic::FAST_LIGHT_DOM_UNSUPPORTED;
    /// Legacy code for removed Light-local keyframe namespacing.
    #[deprecated(note = "Light DOM no longer namespaces component-local keyframes")]
    pub const DYNAMIC_LIGHT_KEYFRAME: &str = "dynamic-light-keyframe";
    /// An HTML comment was opened but never closed with `-->`.
    pub const UNTERMINATED_HTML_COMMENT: &str = "unterminated-html-comment";
    /// An HTML declaration was opened but never closed with `>`.
    pub const UNTERMINATED_HTML_DECLARATION: &str = "unterminated-html-declaration";
    /// Template nesting exceeds the parser's depth limit.
    pub const EXCESSIVE_NESTING: &str = "excessive-nesting";
    /// A template references itself (directly or transitively) at build time.
    pub const RECURSIVE_TEMPLATE: &str = "recursive-template";
    /// A `<style>` block contains malformed CSS.
    pub const INVALID_CSS: &str = "invalid-css";
    /// A CSS token required by parser output is missing from the configured theme.
    pub const MISSING_THEME_TOKEN: &str = "missing-theme-token";
    /// A CSS token used only with a literal `var()` fallback and absent from
    /// every theme — non-fatal, but usually a typo. Severity: warning.
    pub const UNTHEMED_TOKEN: &str = "unthemed-token";
    /// `<boundary>` is missing its required, non-empty `name` attribute.
    pub const MISSING_BOUNDARY_NAME: &str = "missing-boundary-name";
    /// `<boundary name>` is not a static string literal (e.g. it
    /// contains a `{{binding}}`).
    pub const INVALID_BOUNDARY_NAME: &str = "invalid-boundary-name";
    /// Two `<boundary>` directives in the same owning template share a `name`.
    pub const DUPLICATE_BOUNDARY_NAME: &str = "duplicate-boundary-name";
    /// A `<boundary>` declaration renders more than once — through repeated
    /// static callsites of its owning component — without a stable occurrence
    /// key.
    pub const MISSING_BOUNDARY_KEY: &str = "missing-boundary-key";
    /// A `<boundary>` is reachable from a `<for>` repeat body, directly or
    /// transitively through `<if>`, routes/outlets, or a reusable component.
    /// A repeat iteration cannot suspend, so the declaration can never be paced
    /// independently.
    pub const BOUNDARY_IN_REPEAT: &str = "boundary-in-repeat";
    /// A `<boundary key>` is empty or has malformed binding delimiters.
    pub const INVALID_BOUNDARY_KEY: &str = "invalid-boundary-key";
    /// A `<boundary>` carries an unsupported attribute or invalid attribute value.
    pub const INVALID_BOUNDARY_ATTRIBUTE: &str = "invalid-boundary-attribute";
    /// A `<fallback>` directive is misplaced, duplicated, carries attributes, or
    /// contains disallowed directives or component hosts.
    pub const INVALID_BOUNDARY_FALLBACK: &str = "invalid-boundary-fallback";
    /// A `<boundary>` configured for out-of-order deferral (`<fallback>` or `defer`)
    /// sits inside a ShadowRoot where document-scope `<template for>` patches in
    /// `<body>` cannot target placeholders across a shadow boundary.
    pub const BOUNDARY_NOT_DEFERRABLE: &str = "boundary-not-deferrable";
    /// The protocol-wide boundary declaration identity space was exhausted.
    pub const TOO_MANY_BOUNDARIES: &str = "too-many-boundaries";
    /// Compiled hydration read graph exceeded its bounded size.
    pub const HYDRATION_READ_LIMIT: &str = "hydration-read-limit";
    /// A `<boundary>` is nested inside another `<boundary>`.
    pub const NESTED_BOUNDARY: &str = "nested-boundary";
    /// A `<boundary>` would cut through component host content or an
    /// inert/raw-text HTML element instead of independently wrapping it.
    pub const BOUNDARY_CROSSES_SCOPE: &str = "boundary-crosses-scope";
    /// A `<boundary>` appears before `<body>` opens or after it closes.
    pub const BOUNDARY_OUTSIDE_BODY: &str = "boundary-outside-body";
    /// A `<boundary>` appears inside an HTML insertion mode that
    /// foster-parents unknown elements (`<table>`, `<tbody>`, `<tr>`,
    /// `<select>`, …), which would separate the generated `<webui-hydrate>`
    /// sentinel from its payload script.
    pub const BOUNDARY_IN_FOSTER_CONTEXT: &str = "boundary-in-foster-context";
    /// A route-local `<boundary>` is nested in ignored route markup instead of
    /// being a direct child of the `<route>`.
    pub const INVALID_ROUTE_BOUNDARY_PLACEMENT: &str = "invalid-route-boundary-placement";
    /// `<webui-hydrate>` was written by an application author. It is reserved
    /// for the compiler/handler-generated runtime hydration sentinel.
    pub const AUTHORED_WEBUI_HYDRATE: &str = "authored-webui-hydrate";
    /// More than one build output shares the file name of an authored
    /// `<script type="module" src>`, so its shared chunks cannot be preloaded
    /// without guessing which output the URL serves.
    /// Severity: warning.
    pub const AMBIGUOUS_MODULE_ENTRY: &str = "ambiguous-module-entry";
    /// A module entry's static import closure exceeded the `modulepreload`
    /// hint cap. Preloads share one connection, so the remainder would delay
    /// the entry they are meant to accelerate.
    /// Severity: warning.
    pub const EXCESSIVE_MODULE_PRELOADS: &str = "excessive-module-preloads";
    /// A resolved `modulepreload` href contains characters that cannot be
    /// written verbatim into an HTML attribute, so the hint was dropped rather
    /// than emitted or escaped.
    /// Severity: warning.
    pub const UNSAFE_MODULE_PRELOAD: &str = "unsafe-module-preload";
    /// More than one `<outlet>` appears in the same parsed route level.
    /// Severity: warning.
    pub const MULTIPLE_OUTLETS: &str = "multiple-outlets";
    /// Static component assets were requested for a graph containing `<route>`.
    pub const COMPONENT_ASSETS_WITH_ROUTES: &str = "component-assets-with-routes";
    /// Deferred protocol-backed bodies cannot be pruned into static-only assets.
    pub const COMPONENT_ASSETS_WITH_LAZY: &str = "component-assets-with-lazy";
    /// A component module mapping (`--component-module`, `componentModules`)
    /// names an invalid custom element tag or an unusable module specifier.
    pub const INVALID_COMPONENT_MODULE: &str = "invalid-component-module";
    /// A component module mapping names a tag that no registered component
    /// uses, so the build never needs it. Severity: warning.
    pub const UNKNOWN_COMPONENT_MODULE: &str = "unknown-component-module";
    /// A lazy region introduces a client-owned component whose module is
    /// unknown, so the generated `lazy.webui.js` cannot load its code with the
    /// region. Severity: warning.
    pub const LAZY_COMPONENT_WITHOUT_MODULE: &str = "lazy-component-without-module";
    /// An eager module statically imports a component that only `<if lazy>`
    /// regions use, silently defeating code-splitting for that component.
    /// Severity: warning.
    pub const LAZY_STATIC_IMPORT_DEFEAT: &str = "lazy-static-import-defeat";
    /// A component's module has no path relative to the generated-modules
    /// directory, for example because it is on another Windows drive.
    pub const UNREACHABLE_COMPONENT_MODULE: &str = "unreachable-component-module";
    /// A component's root rendering or hydration policy is malformed.
    pub const INVALID_COMPONENT_RENDER_POLICY: &str = "invalid-component-render-policy";
    /// Lazy rendering omitted the intrinsic block-size estimate needed to
    /// reserve scroll geometry while the browser skips layout.
    pub const MISSING_RENDER_RESERVATION: &str = "missing-render-reservation";
    /// A lazy-render intrinsic block-size estimate is malformed or misplaced.
    pub const INVALID_RENDER_RESERVATION: &str = "invalid-render-reservation";
    /// A `:prop` binding names a property not supported on that native HTML element.
    pub const UNSUPPORTED_NATIVE_PROPERTY: &str = "unsupported-native-property";
    /// A native `:prop` binding has a missing or non-handlebars value.
    pub const INVALID_NATIVE_PROPERTY: &str = "invalid-native-property";
    /// A native `:prop` binding conflicts with another attribute or `<textarea>` body.
    pub const CONFLICTING_NATIVE_PROPERTY: &str = "conflicting-native-property";
    /// A scriptless component uses a client-only native property (such as `:indeterminate`) that has no SSR attribute.
    pub const SCRIPTLESS_CLIENT_PROPERTY: &str = "scriptless-client-property";
    /// A native HTML form control binds an HTML attribute (`value`, `?checked`,
    /// `?selected`) that only updates the default attribute on dirty live
    /// controls or is not a valid HTML attribute (`<textarea value>`,
    /// `<select value>`). Severity: warning.
    pub const NATIVE_CONTROL_ATTRIBUTE: &str = "native-control-attribute";
    /// `<noscript>` appears inside a MathML `<annotation-xml>` whose `encoding`
    /// attribute is dynamically bound, so its HTML vs MathML namespace cannot be
    /// determined statically at compile time.
    pub const DYNAMIC_ANNOTATION_XML_NOSCRIPT: &str = "dynamic-annotation-xml-noscript";
    /// A dynamic WebUI binding, directive, event, or `w-ref` appears inside a
    /// nested inert HTML `<template>` element whose descendants live in
    /// `HTMLTemplateElement.content` rather than live DOM, or a `<template>`
    /// appears inside a MathML `<annotation-xml>` with a dynamic `encoding`
    /// attribute whose HTML vs. MathML namespace cannot be determined at build time.
    pub const INERT_TEMPLATE_BINDING: &str = "inert-template-binding";
    /// A condition expression mixes `&&` and `||` operators or exceeds the
    /// 5-operator limit, which fails at render/codegen time. Severity: warning.
    pub const UNSUPPORTED_CONDITION_OPERATORS: &str = "unsupported-condition-operators";
    /// An `@event` attribute specifies an unknown, empty, or duplicate listener modifier.
    pub const INVALID_EVENT_MODIFIER: &str = "invalid-event-modifier";
    /// A `@window:*` or `@document:*` global event listener has an empty event name or is used in an unsupported context.
    pub const INVALID_GLOBAL_EVENT: &str = "invalid-global-event";
    /// A component's top-level `<template>` mixes root directives (`@event`, `w-*`) with unsupported HTML attributes.
    pub const INVALID_ROOT_TEMPLATE_ATTRIBUTE: &str = "invalid-root-template-attribute";
    /// A `<template w-inline>` declaration is misplaced, carries a value, or combines incompatible attributes.
    pub const INVALID_INLINE_FRAGMENT: &str = "invalid-inline-fragment";
    /// A `<template w-inline>` hostless fragment component defines an authored client script.
    pub const INLINE_FRAGMENT_WITH_SCRIPT: &str = "inline-fragment-with-script";
    /// A compile-time Light DOM `<slot>` or `slot="..."` attribute is dynamic or placed inside `<for>`.
    pub const INVALID_LIGHT_SLOT: &str = "invalid-light-slot";
    /// Two `<slot>` elements in one Light DOM template declare the same slot name.
    pub const DUPLICATE_LIGHT_SLOT: &str = "duplicate-light-slot";
    /// A child element targets `slot="name"` on a Light DOM component that defines no matching `<slot name>`.
    pub const UNKNOWN_SLOT_NAME: &str = "unknown-slot-name";
    /// A caller passes default child content to a `<template w-inline>` component with no default `<slot>`.
    pub const UNSLOTTED_LIGHT_CONTENT: &str = "unslotted-light-content";
    /// Caller passthrough attributes target a multi-root `<template w-inline>` with no `w-attrs` element (or duplicate `w-attrs`).
    pub const AMBIGUOUS_FRAGMENT_ATTR_TARGET: &str = "ambiguous-fragment-attr-target";
    /// A `{{...}}` or `{{{...}}}` text, attribute, or `:prop` binding contains an invalid or unsupported expression.
    pub const INVALID_BINDING_EXPRESSION: &str = "invalid-binding-expression";
    /// A `?attr="{{...}}"` boolean attribute contains a malformed or unsupported condition expression.
    pub const INVALID_BOOLEAN_CONDITION: &str = "invalid-boolean-condition";
    /// A `{{@...}}` localized message marker has invalid syntax, key, or arguments.
    pub const INVALID_MESSAGE_EXPRESSION: &str = "invalid-message-expression";
    /// A release catalog cannot supply a template's required message contract.
    pub const INVALID_I18N_CATALOG: &str = "invalid-i18n-catalog";
    /// A localization manifest has incompatible slot signatures or scope identities.
    pub const INVALID_I18N_MANIFEST: &str = "i18n-invalid-manifest";
    /// A `{{@...}}` localized message marker appears in a disallowed context (raw HTML, script/style, event, URL, or unsafe attribute).
    pub const UNSUPPORTED_MESSAGE_CONTEXT: &str = "unsupported-message-context";
    /// The selected client plugin does not support localized `{{@...}}` message markers.
    pub const UNSUPPORTED_MESSAGE_PLUGIN: &str = "unsupported-message-plugin";
}

/// A build-time template-authoring diagnostic.
///
/// Construct with [`Diagnostic::error`] / [`Diagnostic::warning`], attach
/// context with the builder methods, then return it inside
/// [`crate::ParserError::Template`]. The library never colors or prints it; the
/// CLI reads the fields via the getters and renders them, while other hosts use
/// the plain [`fmt::Display`] text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    severity: Severity,
    /// Stable, machine-readable code (e.g. `invalid-for-each`); see [`codes`].
    code: Option<&'static str>,
    title: String,
    component: Option<String>,
    element: Option<String>,
    snippet: Option<String>,
    help: Option<String>,
    /// 1-based `(line, column)` of the offending source location, if known.
    position: Option<(usize, usize)>,
}

impl Diagnostic {
    /// Start a fatal error diagnostic. Titles are short and lowercase by
    /// convention (e.g. `invalid @click handler`).
    #[must_use]
    pub fn error(title: impl Into<String>) -> Self {
        Self::new(Severity::Error, title)
    }

    /// Start a non-fatal warning diagnostic.
    ///
    /// Rendered with the same location/snippet/`help:` layout as an error, but
    /// the build continues (e.g. an unthemed literal-fallback CSS token).
    #[must_use]
    pub fn warning(title: impl Into<String>) -> Self {
        Self::new(Severity::Warning, title)
    }

    fn new(severity: Severity, title: impl Into<String>) -> Self {
        Self {
            severity,
            code: None,
            title: title.into(),
            component: None,
            element: None,
            snippet: None,
            help: None,
            position: None,
        }
    }

    /// Attach a stable, machine-readable error [`code`](codes) (e.g.
    /// `invalid-for-each`).
    ///
    /// The code is a constant identifier that does not change with the wording
    /// of the message, so tools and AI assistants can recognize the error class
    /// and apply a deterministic fix. Prefer the constants in [`codes`].
    #[must_use]
    pub fn code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }

    /// Name the owning component template (e.g. `mail-inbox-page`).
    #[must_use]
    pub fn component(mut self, component: impl Into<String>) -> Self {
        self.component = Some(component.into());
        self
    }

    /// Name the offending element tag (e.g. `button`), when known.
    #[must_use]
    pub fn element(mut self, element: impl Into<String>) -> Self {
        self.element = Some(element.into());
        self
    }

    /// Attach the offending source snippet (e.g. `@click="bad()"`).
    #[must_use]
    pub fn snippet(mut self, snippet: impl Into<String>) -> Self {
        self.snippet = Some(snippet.into());
        self
    }

    /// Attach a `help:` hint describing the fix.
    #[must_use]
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Attach the 1-based `(line, column)` of the offending source location.
    #[must_use]
    pub fn position(mut self, line: usize, column: usize) -> Self {
        self.position = Some((line, column));
        self
    }

    /// Attach the source location computed from a byte `offset` into `source`.
    ///
    /// Convenience over [`Diagnostic::position`] for callers that hold the
    /// source text and a byte offset (e.g. an element's start). Computes the
    /// 1-based line and column in a single forward scan.
    #[must_use]
    pub fn at_offset(self, source: &str, offset: usize) -> Self {
        let (line, column) = line_column(source, offset);
        self.position(line, column)
    }

    /// Severity of this diagnostic.
    #[must_use]
    pub fn severity(&self) -> Severity {
        self.severity
    }

    /// The stable, machine-readable error [`code`](codes), if set.
    #[must_use]
    pub fn error_code(&self) -> Option<&'static str> {
        self.code
    }

    /// The short error title (e.g. `invalid @click handler`).
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The owning component tag, if set.
    #[must_use]
    pub fn component_name(&self) -> Option<&str> {
        self.component.as_deref()
    }

    /// The offending element tag, if set.
    #[must_use]
    pub fn element_name(&self) -> Option<&str> {
        self.element.as_deref()
    }

    /// The offending source snippet, if set.
    #[must_use]
    pub fn snippet_text(&self) -> Option<&str> {
        self.snippet.as_deref()
    }

    /// The `help:` hint, if set.
    #[must_use]
    pub fn help_text(&self) -> Option<&str> {
        self.help.as_deref()
    }

    /// The 1-based `(line, column)` of the offending source location, if known.
    #[must_use]
    pub fn position_line_column(&self) -> Option<(usize, usize)> {
        self.position
    }

    /// Render the location line content (already including its leading marker),
    /// if any.
    ///
    /// When a source position is known it is reported rustc-style as
    /// `--> owner:line:column` (the `owner` is the entry file or component
    /// tag), which is compact and recognizable. Without a position it falls
    /// back to a descriptive `in component <c> · element <e>` form. Returned so
    /// callers (e.g. the CLI) can render the location on its own styled line.
    #[must_use]
    pub fn location(&self) -> Option<String> {
        if let Some((line, column)) = self.position {
            return Some(match &self.component {
                Some(c) => format!("--> {c}:{line}:{column}"),
                None => format!("--> {line}:{column}"),
            });
        }
        match (&self.component, &self.element) {
            (Some(c), Some(e)) => Some(format!("in component <{c}> · element <{e}>")),
            (Some(c), None) => Some(format!("in component <{c}>")),
            (None, Some(e)) => Some(format!("in element <{e}>")),
            (None, None) => None,
        }
    }

    /// Render the message body — everything after the severity label: title,
    /// location, offending snippet, and `help:` hint, each on its own line.
    ///
    /// Used by callers that supply their own leading label (e.g. the dev
    /// server prints `build error: {body}`) so the severity word isn't
    /// duplicated. [`fmt::Display`] prepends the severity to this body.
    #[must_use]
    pub fn body(&self) -> String {
        let mut out = String::with_capacity(96);
        out.push_str(&self.title);
        if let Some(code) = self.code {
            let _ = write!(out, " [{code}]");
        }
        if let Some(location) = self.location() {
            let _ = write!(out, "\n  {location}");
        }
        if let Some(snippet) = &self.snippet {
            let _ = write!(out, "\n    {snippet}");
        }
        if let Some(help) = &self.help {
            let _ = write!(out, "\n  help: {help}");
        }
        out
    }
}

/// Compute the 1-based `(line, column)` of a byte `offset` into `source`.
///
/// A single forward scan over the bytes preceding `offset` (no regex, no
/// allocation); the column counts characters within the line so multi-byte
/// UTF-8 is reported correctly.
#[must_use]
pub(crate) fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let mut cursor = LineCursor::new();
    cursor.position(source, offset)
}

/// Incremental forward `(line, column)` cursor for reporting multiple
/// source-located diagnostics in one template without rescanning from byte 0.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineCursor {
    offset: usize,
    line: usize,
    column: usize,
}

impl Default for LineCursor {
    fn default() -> Self {
        Self::new()
    }
}

impl LineCursor {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            offset: 0,
            line: 1,
            column: 1,
        }
    }

    /// Advance to byte `offset` in `source` and return its 1-based `(line, column)`.
    ///
    /// Monotonically increasing offsets scan each byte at most once across both
    /// multi-line and single-line inputs. Passing an earlier offset resets to
    /// `(0, 1, 1)` and scans forward safely.
    #[must_use]
    pub(crate) fn position(&mut self, source: &str, offset: usize) -> (usize, usize) {
        let target = offset.min(source.len());
        if target < self.offset {
            *self = Self::new();
        }
        for &b in &source.as_bytes()[self.offset..target] {
            if b == b'\n' {
                self.line += 1;
                self.column = 1;
            } else if (b & 0b1100_0000) != 0b1000_0000 {
                self.column += 1;
            }
        }
        self.offset = target;
        (self.line, self.column)
    }
}

impl fmt::Display for Diagnostic {
    /// Render the plain, color-free report. Hosts that want color (the CLI)
    /// read the fields via the getters instead.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.severity.label(), self.body())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_full_error_compact() {
        let diag = Diagnostic::error("invalid @pointerdown handler")
            .component("mail-inbox-page")
            .element("button")
            .snippet(r#"@pointerdown="e.preventDefault()""#)
            .help(r#"use @pointerdown="{handler()}" to pass the event"#);

        let expected = "error: invalid @pointerdown handler\n  \
             in component <mail-inbox-page> · element <button>\n    \
             @pointerdown=\"e.preventDefault()\"\n  \
             help: use @pointerdown=\"{handler()}\" to pass the event";

        assert_eq!(diag.to_string(), expected);
    }

    #[test]
    fn omits_optional_sections_when_absent() {
        let diag = Diagnostic::warning("something minor").component("my-card");
        assert_eq!(
            diag.to_string(),
            "warning: something minor\n  in component <my-card>"
        );
    }

    #[test]
    fn element_only_location() {
        let diag = Diagnostic::error("x").element("button");
        assert_eq!(diag.to_string(), "error: x\n  in element <button>");
    }

    #[test]
    fn position_renders_rustc_style_location() {
        let diag = Diagnostic::error("boom")
            .component("index.html")
            .element("for")
            .position(3, 7);
        assert_eq!(diag.position_line_column(), Some((3, 7)));
        // A known position overrides the descriptive form with `--> file:l:c`.
        assert_eq!(diag.location().as_deref(), Some("--> index.html:3:7"));
        assert!(diag.to_string().contains("--> index.html:3:7"));
    }

    #[test]
    fn bare_position_renders_without_component_or_element() {
        let diag = Diagnostic::error("boom").position(5, 1);
        assert_eq!(diag.location().as_deref(), Some("--> 5:1"));
    }

    #[test]
    fn line_column_counts_lines_and_chars() {
        let src = "<div>\n  <for each=\"x\">\n</div>";
        // Offset of the '<' in "<for" — line 2, column 3 (after two spaces).
        let offset = src.find("<for").unwrap();
        assert_eq!(line_column(src, offset), (2, 3));
        // Start of file.
        assert_eq!(line_column(src, 0), (1, 1));
    }

    #[test]
    fn line_column_uses_char_columns_for_multibyte() {
        // "📚x" — the 'x' is one char in, though the emoji is 4 bytes.
        let src = "📚x";
        let offset = src.find('x').unwrap();
        assert_eq!(line_column(src, offset), (1, 2));
    }

    #[test]
    fn line_cursor_matches_line_column_incrementally_and_on_reset() {
        let src = "<a>📚b</a>\n  <span>c</span><span>é</span>";
        let mut cursor = LineCursor::new();
        for (offset, _) in src.char_indices() {
            assert_eq!(cursor.position(src, offset), line_column(src, offset));
        }
        assert_eq!(cursor.position(src, src.len()), line_column(src, src.len()));
        // Rewinding to an earlier offset resets cleanly.
        let first_span = src.find("<span>").unwrap();
        assert_eq!(
            cursor.position(src, first_span),
            line_column(src, first_span)
        );
    }
}
