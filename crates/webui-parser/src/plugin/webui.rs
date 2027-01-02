// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WebUI Framework parser plugin.
//!
//! # Overview
//!
//! Compiles HTML templates into structured metadata objects stored as JSON
//! data including compiled condition plans in the protocol.
//! During SSR the handler emits metadata in an `application/json` data block
//! and only emits the closures as JavaScript. During SPA navigation the
//! router registers the JSON data directly and evaluates only the closures.
//! Each metadata object contains
//! **marker-free static HTML** plus locator arrays for client-created DOM
//! (`tx`, `ag`, `c`/`r` slots) and semantic arrays (`a`, `c`, `r`, `eg`,
//! `re`, `b`). The client runtime resolves those locators once and then
//! patches direct node references — **no template string parsing, no regex,
//! no DOM scanning** on the client-created path.
//!
//! # Metadata object format (v8)
//!
//! ```json
//! {
//!   "v": 8,
//!   "h": "<button class=\"item\"><span></span></button>",
//!   "tx": [[[2, 0], [0]]],
//!   "a": [["title", 0, 0]],
//!   "ag": [[1, 0, 1]],
//!   "c": [[[[0], [1]], 0, [1, 1]]],
//!   "dp": { "title": [0, 1], "state": [2] },
//!   "p": ["title", "state"],
//!   "eg": [["click", [["onClick", [], 1]]]],
//!   "b": [{ "h": "<span class=\"check\">✓</span>" }],
//!   "re": [["submit", "onSubmit", [["e"]]]]
//! }
//! ```
//!
//! # Plugin data protocol
//!
//! Each element with attribute bindings or events produces a 12-byte
//! `Plugin` fragment via [`finish_element`](ParserPlugin::finish_element):
//!
//! | Bytes  | Field              | Description                               |
//! |--------|--------------------|-------------------------------------------|
//! | 0–3    | `binding_count`    | Number of dynamic attribute bindings      |
//! | 4–7    | `event_start_idx`  | Starting index in the global event list   |
//! | 8–11   | `event_count`      | Number of `@event` attrs on this element  |
//!
//! The handler plugin decodes this to emit `data-w-*` binding markers
//! and single `data-ev="COUNT"` event markers on **SSR HTML only**. Compiled templates
//! keep the same binding/event indices but encode client targets via locator
//! arrays instead of embedding client-only marker attrs/comments in `h`.
//!
//! # Lifecycle
//!
//! 1. **`classify_attribute`** — intercepts `@event` attributes,
//!    counts them per-element, and keeps them out of the parsed protocol.
//! 2. **`finish_element`** — encodes the accumulated event count
//!    plus attribute binding count into 12 bytes.
//! 3. **`register_component_template`** — caches the component's plugin-facing
//!    template HTML for later compilation (deduplicates by tag name).
//! 4. **`take_component_templates`** — called after parsing is complete;
//!    compiles each tracked component into JSON metadata with condition plans.

use super::{
    AttributeAction, AttributeContext, ComponentBuildContext, ComponentTemplateArtifact,
    ElementStartContext, FragmentContext, ParserPlugin, ParserPluginArtifacts, StateSurface,
};
use crate::comment_policy;
use crate::component_policy::{parse_component_render_policy, ComponentRenderPolicy};
use crate::component_registry::Component;
use crate::diagnostic::{codes, Diagnostic};
use crate::html_parser::{
    find_comment_close, find_declaration_close, find_element_end_in_namespace,
    find_matching_end_in_html, find_matching_end_in_namespace, find_tag_close, is_void_element,
    leading_content, parse_tag, style_element_bounds,
};
use crate::{ConditionParser, Result};
use std::borrow::Cow;
use std::cell::Cell;
use std::fmt::Write;
use std::ops::Range;
use webui_protocol::i18n::{MessageUse, MessageValue};
use webui_protocol::ConditionExpr;

mod blueprint_plan;
mod condition_plan;
mod hydration_reads;
mod lazy_templates;
mod named_repeats;
mod reactive_plan;
mod reactive_reads;
mod ssr_layout;
mod template_dependencies;
mod virtual_plan;
use named_repeats::CompileBlocks;
use ssr_layout::{SsrChildren, SsrLayout};
use virtual_plan::{
    emit_virtual_plans_json, finalize_virtual_plans, CompiledVirtualPlan, InheritedVirtualContext,
};

pub use hydration_reads::ReactiveReadTriggers;
pub use reactive_reads::finalize_hydration_reads;
pub use template_dependencies::finalize_descendant_state;

/// A component whose plugin-facing template HTML has been captured for compilation.
/// Repeated tracking for the same tag updates the stored template so the plugin
/// can prefer processed HTML over raw component source.
struct TrackedComponent {
    tag_name: String,
    template_html: String,
    root_event_source: String,
    client_module: ClientModule,
    uses_shadow_dom: bool,
    render_policy: ComponentRenderPolicy,
}

struct TrackedClientContext {
    client_module: ClientModule,
    uses_shadow_dom: bool,
    render_policy: ComponentRenderPolicy,
}

/// Authored client-module ownership.
///
/// The parser never analyzes JavaScript/TypeScript, so it only needs to know
/// *whether* a component has a client module — a sibling script or an
/// externally client-owned package without scannable source — not its
/// content. Build finalization can narrow authored state using source or
/// managed-bundle evidence.
enum ClientModule {
    None,
    Authored,
}

impl ClientModule {
    fn from_component(component: &Component) -> Self {
        if component.is_client_owned {
            Self::Authored
        } else {
            Self::None
        }
    }

    fn is_authored(&self) -> bool {
        matches!(self, Self::Authored)
    }
}

/// WebUI Framework parser plugin.
///
/// Intercepts `@event` attributes and component registrations during parsing,
/// then compiles each component's HTML template into JSON metadata and JS closures.
///
/// # Event tracking
///
/// Event indices are assigned **globally** across all elements in a component.
/// `element_events` counts events on the current element (reset per element),
/// while `next_event_idx` is a monotonically increasing global counter.
/// This preserves event order in the emitted metadata while letting SSR HTML
/// mark one element with a single `data-ev="COUNT"` attribute.
pub struct WebUIParserPlugin {
    components: Vec<TrackedComponent>,
    /// Per-element event count, reset on each `finish_element` call.
    element_events: Cell<u32>,
    /// Global event index, incremented across all elements in a component.
    next_event_idx: Cell<u32>,
}

impl WebUIParserPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            components: Vec::new(),
            element_events: Cell::new(0),
            next_event_idx: Cell::new(0),
        }
    }

    /// Compile component templates and return split browser payloads.
    ///
    /// Authored (scripted) components default to an unknown (`All`) hydration
    /// and navigation surface, since this plugin never analyzes JavaScript or
    /// TypeScript. Build finalization narrows authored state when it can prove
    /// the keys. Scriptless components keep an empty hydration surface, but
    /// retain template roots for client-created soft-navigation rendering
    /// through a compiler-owned dormant host. Each returned payload contains
    /// JSON-safe metadata plus a component-local closure array for condition
    /// evaluation. Call this after all HTML parsing is complete.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ParserError::Template`] if any tracked component
    /// contains an invalid `@event` handler or a non-braced `w-ref` binding.
    fn take_component_templates(&self) -> Result<Vec<ComponentTemplateArtifact>> {
        let mut out = Vec::with_capacity(self.components.len());
        let has_authored_components = self
            .components
            .iter()
            .any(|c| c.client_module.is_authored());
        for c in &self.components {
            let is_authored = c.client_module.is_authored();
            let options = TemplatePayloadOptions {
                owner: &c.tag_name,
                shadow_dom: c.uses_shadow_dom,
                emit_static_host: !is_authored,
                compile_hydration_reads: has_authored_components,
            };
            let mut payload = match generate_compiled_template_with_root_source(
                &c.template_html,
                &c.root_event_source,
                options,
            ) {
                Ok(payload) => payload,
                Err(err) => {
                    // Cold path: if inlining expanded `template_html`, re-compile
                    // against the original authored source so diagnostics keep
                    // exact authored lines, columns, and snippets. Keep the
                    // processed error if the authored source triggers a
                    // different code (e.g., an unexpanded `<template slot>`).
                    if c.template_html != c.root_event_source {
                        if let Err(authored_err) = generate_compiled_template_with_root_source(
                            &c.root_event_source,
                            &c.root_event_source,
                            TemplatePayloadOptions {
                                owner: &c.tag_name,
                                shadow_dom: c.uses_shadow_dom,
                                emit_static_host: !is_authored,
                                compile_hydration_reads: has_authored_components,
                            },
                        ) {
                            let same_code = match (&err, &authored_err) {
                                (
                                    crate::ParserError::Template(a),
                                    crate::ParserError::Template(b),
                                ) => a.error_code() == b.error_code(),
                                _ => false,
                            };
                            if same_code {
                                return Err(authored_err);
                            }
                        }
                    }
                    return Err(err);
                }
            };
            append_render_policy(&mut payload.template_json, &c.render_policy);
            // The parser plugin performs no JavaScript/TypeScript analysis: it
            // cannot prove an authored component's exact reactive key set.
            // Scripted components default to `All` (unknown surface, full
            // state preserved) for both hydration and partial navigation.
            // Finalization can narrow authored state using build-time proof.
            // Scriptless components already have an exact template surface.
            let hydration = if is_authored {
                StateSurface::All
            } else {
                StateSurface::None
            };
            let navigation = navigation_surface(&payload.navigation_roots, &hydration);
            let mut artifact = ComponentTemplateArtifact::webui(
                c.tag_name.clone(),
                payload.template_json,
                c.uses_shadow_dom,
            )
            .with_hydration(hydration)
            .with_navigation(navigation)
            .with_template_roots(payload.navigation_roots)
            .scripted(is_authored);
            artifact.lazy_templates = payload.lazy_templates;
            artifact.hydration_reads = payload.hydration_reads;
            artifact.reactive_read_triggers = payload.reactive_read_triggers;
            out.push(artifact);
        }
        Ok(out)
    }

    fn store_component_template(
        &mut self,
        tag_name: &str,
        template_html: &str,
        root_event_source: &str,
        client: TrackedClientContext,
    ) {
        let template_html = Self::strip_boundary_directive_tags(template_html);
        if let Some(component) = self.components.iter_mut().find(|c| c.tag_name == tag_name) {
            component.template_html.clear();
            component.template_html.push_str(&template_html);
            component.root_event_source.clear();
            component.root_event_source.push_str(root_event_source);
            component.client_module = client.client_module;
            component.uses_shadow_dom = client.uses_shadow_dom;
            component.render_policy = client.render_policy;
            return;
        }
        self.components.push(TrackedComponent {
            tag_name: tag_name.to_string(),
            template_html: template_html.into_owned(),
            root_event_source: root_event_source.to_string(),
            client_module: client.client_module,
            uses_shadow_dom: client.uses_shadow_dom,
            render_policy: client.render_policy,
        });
    }

    #[cfg(test)]
    fn register_component_template(
        &mut self,
        _tag_name: &str,
        component: &Component,
        processed_template: &str,
    ) -> Result<()> {
        <Self as ParserPlugin>::component_built(
            self,
            ComponentBuildContext {
                component,
                template: processed_template,
                uses_shadow_dom: false,
                style: None,
            },
        )
    }

    #[cfg(test)]
    fn classify_attribute(&mut self, name: &str) -> AttributeAction {
        <Self as ParserPlugin>::process_attribute(self, AttributeContext { name })
    }

    #[cfg(test)]
    fn finish_element(&mut self, binding_count: u32) -> Option<Vec<u8>> {
        <Self as ParserPlugin>::finish_opening_tag(
            self,
            ElementStartContext {
                tag_name: "test-element",
                binding_count,
            },
        )
    }

    fn strip_boundary_directive_tags(template: &str) -> Cow<'_, str> {
        if !template.contains("<boundary") && !template.contains("</boundary") {
            return Cow::Borrowed(template);
        }

        let mut output: Option<String> = None;
        let mut copied_until = 0usize;
        let mut index = 0usize;
        let mut boundary_depth = 0usize;
        let mut fallback_depth = 0usize;
        let mut namespaces = ForeignNamespaceStack::new(MarkupNamespace::Html);
        while index < template.len() {
            let Some(relative) = template[index..].find('<') else {
                break;
            };
            index += relative;
            let remaining = &template[index..];

            if remaining.starts_with("<!--") {
                index += find_comment_close(remaining).unwrap_or(remaining.len());
                continue;
            }
            if remaining.starts_with("<!") {
                index += find_declaration_close(remaining).unwrap_or(remaining.len());
                continue;
            }

            let Some(tag) = parse_tag(remaining) else {
                let Some(close) = find_tag_close(remaining) else {
                    break;
                };
                index += close + 1;
                continue;
            };
            let tag_end = index + tag.close + 1;

            if fallback_depth > 0 {
                if tag.name.eq_ignore_ascii_case("fallback") {
                    if tag.closing {
                        fallback_depth -= 1;
                        if fallback_depth == 0 {
                            copied_until = tag_end;
                        }
                    } else if !tag.self_closing {
                        fallback_depth += 1;
                    }
                    index = tag_end;
                    continue;
                }
                index = Self::advance_stripped_tag(template, &tag, tag_end, &mut namespaces);
                continue;
            }

            let is_boundary = if tag.closing {
                remaining.starts_with("</boundary")
            } else {
                remaining.starts_with("<boundary")
            };
            if is_boundary && tag.name == "boundary" {
                let output = output.get_or_insert_with(|| String::with_capacity(template.len()));
                output.push_str(&template[copied_until..index]);
                copied_until = tag_end;
                if tag.closing {
                    boundary_depth = boundary_depth.saturating_sub(1);
                } else if !tag.self_closing {
                    boundary_depth += 1;
                }
                index = tag_end;
                continue;
            }

            if boundary_depth > 0
                && !tag.closing
                && remaining.starts_with("<fallback")
                && tag.name == "fallback"
            {
                let output = output.get_or_insert_with(|| String::with_capacity(template.len()));
                output.push_str(&template[copied_until..index]);
                copied_until = tag_end;
                if !tag.self_closing {
                    fallback_depth = 1;
                }
                index = tag_end;
                continue;
            }

            index = Self::advance_stripped_tag(template, &tag, tag_end, &mut namespaces);
        }

        let Some(mut output) = output else {
            return Cow::Borrowed(template);
        };
        if fallback_depth == 0 {
            output.push_str(&template[copied_until..]);
        }
        Cow::Owned(output)
    }

    fn advance_stripped_tag<'a>(
        template: &str,
        tag: &crate::html_parser::Tag<'a>,
        tag_end: usize,
        namespaces: &mut ForeignNamespaceStack<'a>,
    ) -> usize {
        if tag.closing {
            namespaces.exit_tag(tag.name);
            return tag_end;
        }
        if namespaces.is_html_context() && webui_protocol::html_scan::is_raw_text_element(tag.name)
        {
            webui_protocol::html_scan::find_raw_text_close(template.as_bytes(), tag_end, tag.name)
        } else {
            namespaces.enter_tag(tag);
            tag_end
        }
    }
}

impl Default for WebUIParserPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ParserPlugin for WebUIParserPlugin {
    fn supports_lazy_fragments(&self) -> bool {
        true
    }

    fn supports_messages(&self) -> bool {
        true
    }

    fn supports_global_events(&self) -> bool {
        true
    }

    fn outlet_markers(&self) -> Option<(&'static str, &'static str)> {
        Some(("<!--wo-->", "<!--/wo-->"))
    }

    fn begin_fragment(&mut self, _context: FragmentContext<'_>) {
        self.element_events.set(0);
        self.next_event_idx.set(0);
    }

    fn process_attribute(&mut self, context: AttributeContext<'_>) -> AttributeAction {
        let attr_name = context.name;
        if attr_name.starts_with('@') {
            self.element_events.set(self.element_events.get() + 1);
            return AttributeAction::Skip;
        }
        if attr_name == "key" || attr_name == "w-ref" {
            return AttributeAction::Skip;
        }
        AttributeAction::Keep
    }

    fn component_built(&mut self, context: ComponentBuildContext<'_>) -> Result<()> {
        let component = context.component;
        let tag_name = component.tag_name.as_str();
        self.store_component_template(
            tag_name,
            context.template,
            &component.html_content,
            TrackedClientContext {
                client_module: ClientModule::from_component(component),
                uses_shadow_dom: context.uses_shadow_dom,
                render_policy: parse_component_render_policy(tag_name, &component.html_content)?,
            },
        );
        Ok(())
    }

    fn finish_opening_tag(&mut self, _context: ElementStartContext<'_>) -> Option<Vec<u8>> {
        // Reset per-element event counter; WebUIHydrationPlugin::on_element_data
        // is a no-op so emitting `Fragment::Plugin(WebUIElementData)` would only
        // serialize dead ops into `protocol.bin`.
        let ev_count = self.element_events.get();
        self.next_event_idx
            .set(self.next_event_idx.get() + ev_count);
        self.element_events.set(0);
        None
    }

    fn finish(self: Box<Self>) -> Result<ParserPluginArtifacts> {
        Ok(ParserPluginArtifacts::ComponentTemplates(
            self.take_component_templates()?,
        ))
    }

    fn finish_with_fragments(
        self: Box<Self>,
        fragments: &webui_protocol::WebUIFragmentRecords,
    ) -> Result<ParserPluginArtifacts> {
        let mut templates = self.take_component_templates()?;
        template_dependencies::attach(&mut templates, fragments)?;
        Ok(ParserPluginArtifacts::ComponentTemplates(templates))
    }
}

fn append_render_policy(template_json: &mut String, policy: &ComponentRenderPolicy) {
    let Some(code) = policy.metadata_code() else {
        return;
    };
    if !template_json.ends_with('}') {
        return;
    }
    template_json.truncate(template_json.len() - 1);
    template_json.push_str(",\"wp\":");
    template_json.push(char::from(b'0' + code));
    template_json.push('}');
}

// ── Compiled template generation ───────────────────────────────────

const TEMPLATE_META_VERSION_FIELD: &str = ",\"v\":8";
const TEXT_MARKER_PREFIX: &str = "<!--t:";
const TEXT_MARKER_SUFFIX: &str = "-->";
const MIN_TEXT_MARKER_DIGITS: usize = 1;
const MIN_TEXT_MARKER_LEN: usize =
    TEXT_MARKER_PREFIX.len() + MIN_TEXT_MARKER_DIGITS + TEXT_MARKER_SUFFIX.len();
const TEXT_MARKER_INDEX_RADIX: usize = 10;

const MARKUP_NAMESPACE_COUNT: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MarkupNamespace {
    #[default]
    Html,
    Svg,
    MathMl,
    MathMlTextIntegration,
    /// Direct child context of a MathML `<annotation-xml>` whose `encoding`
    /// attribute is dynamic (`{{...}}`). A direct `<svg>` child always enters
    /// SVG for either encoding per HTML5 §13.2.6.5, whereas `<noscript>` and
    /// `<template>` have no single static client topology and fail at build time.
    MathMlDynamicAnnotationXml,
    /// Non-direct descendant inside a dynamically-encoded `<annotation-xml>`
    /// (e.g., `<annotation-xml encoding="{{enc}}"><span>...`), where even
    /// nested `<svg>` depends on whether the runtime encoding is HTML or MathML.
    MathMlDynamicAnnotationXmlNested,
}

impl MarkupNamespace {
    pub(crate) const ALL: [Self; MARKUP_NAMESPACE_COUNT] = [
        Self::Html,
        Self::Svg,
        Self::MathMl,
        Self::MathMlTextIntegration,
        Self::MathMlDynamicAnnotationXml,
        Self::MathMlDynamicAnnotationXmlNested,
    ];

    #[inline]
    pub(crate) fn is_html_context(self) -> bool {
        matches!(self, Self::Html | Self::MathMlTextIntegration)
    }

    #[inline]
    pub(crate) fn is_dynamic_annotation_xml(self) -> bool {
        matches!(
            self,
            Self::MathMlDynamicAnnotationXml | Self::MathMlDynamicAnnotationXmlNested
        )
    }

    #[inline]
    pub(crate) fn index(self) -> usize {
        match self {
            Self::Html => 0,
            Self::Svg => 1,
            Self::MathMl => 2,
            Self::MathMlTextIntegration => 3,
            Self::MathMlDynamicAnnotationXml => 4,
            Self::MathMlDynamicAnnotationXmlNested => 5,
        }
    }

    /// Single-bit key for an exact `(namespace, preserve_whitespace)` context pair.
    #[inline]
    pub(crate) fn context_bit(self, preserve_whitespace: bool) -> u16 {
        1u16 << (self.index() * 2 + usize::from(preserve_whitespace))
    }

    /// Compute the child markup namespace for `tag_name` with `attrs`.
    pub(crate) fn child_for_element<'a>(
        self,
        tag_name: &str,
        attrs: impl Iterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        child_namespace_for_tag(self, tag_name, || classify_annotation_encoding(attrs))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnnotationEncoding {
    Html,
    Foreign,
    Dynamic,
}

#[inline]
fn has_dynamic_binding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i + 2 < len {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            let brace_count = if bytes[i + 2] == b'{' { 3 } else { 2 };
            if find_brace_end(value, i + brace_count, brace_count).is_some() {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn is_html_annotation_encoding_decoded(encoding: &str) -> bool {
    encoding.eq_ignore_ascii_case("text/html")
        || encoding.eq_ignore_ascii_case("application/xhtml+xml")
}

#[cold]
#[inline(never)]
fn is_html_annotation_encoding_entities(encoding: &str) -> bool {
    const MAX_LEN: usize = "application/xhtml+xml".len();
    let bytes = encoding.as_bytes();
    let mut decoded = [0u8; MAX_LEN];
    let mut out_len = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if out_len >= MAX_LEN {
            return false;
        }
        let byte = if bytes[i] == b'&' {
            let Some((ch, next)) = decode_ascii_char_ref(encoding, i) else {
                return false;
            };
            i = next;
            ch
        } else {
            let b = bytes[i];
            if !b.is_ascii() {
                return false;
            }
            i += 1;
            b
        };
        decoded[out_len] = byte.to_ascii_lowercase();
        out_len += 1;
    }

    let value = &decoded[..out_len];
    value == b"text/html" || value == b"application/xhtml+xml"
}

fn decode_ascii_char_ref(input: &str, start: usize) -> Option<(u8, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(start + 1) == Some(&b'#') {
        return decode_ascii_numeric_ref(bytes, start + 2);
    }
    let mut end = start + 1;
    while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if end == start + 1 || bytes.get(end) != Some(&b';') {
        return None;
    }
    let decoded = html_escape::decode_html_entities(&input[start..=end]);
    let decoded_bytes = decoded.as_bytes();
    if decoded_bytes.len() == 1 && decoded_bytes[0].is_ascii() && decoded_bytes[0] != b'&' {
        Some((decoded_bytes[0], end + 1))
    } else {
        None
    }
}

fn decode_ascii_numeric_ref(bytes: &[u8], start: usize) -> Option<(u8, usize)> {
    let (radix, mut cursor) = match bytes.get(start) {
        Some(b'x' | b'X') => (16u32, start + 1),
        _ => (10u32, start),
    };
    let digit_start = cursor;
    let mut code = 0u32;
    while let Some(&b) = bytes.get(cursor) {
        let digit = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'a'..=b'f' if radix == 16 => u32::from(b - b'a' + 10),
            b'A'..=b'F' if radix == 16 => u32::from(b - b'A' + 10),
            _ => break,
        };
        code = code.saturating_mul(radix).saturating_add(digit);
        cursor += 1;
    }
    if cursor == digit_start {
        return None;
    }
    if bytes.get(cursor) == Some(&b';') {
        cursor += 1;
    }
    if code == 0 || code > 0x7F {
        return None;
    }
    let ascii = u8::try_from(code).ok()?;
    Some((ascii, cursor))
}

#[inline]
fn is_html_annotation_encoding(encoding: &str) -> bool {
    if !encoding.as_bytes().contains(&b'&') {
        return is_html_annotation_encoding_decoded(encoding);
    }
    is_html_annotation_encoding_entities(encoding)
}

fn classify_annotation_encoding<'a>(
    attrs: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> AnnotationEncoding {
    let mut first_static: Option<&str> = None;
    for (name, value) in attrs {
        if !name.eq_ignore_ascii_case("encoding") {
            continue;
        }
        if let Some(value) = value {
            if has_dynamic_binding(value) {
                return AnnotationEncoding::Dynamic;
            }
            if first_static.is_none() {
                first_static = Some(value);
            }
        } else if first_static.is_none() {
            first_static = Some("");
        }
    }
    match first_static {
        Some(value) if is_html_annotation_encoding(value) => AnnotationEncoding::Html,
        _ => AnnotationEncoding::Foreign,
    }
}

fn child_namespace_for_tag(
    parent: MarkupNamespace,
    tag_name: &str,
    encoding_attr: impl FnOnce() -> AnnotationEncoding,
) -> MarkupNamespace {
    match parent {
        MarkupNamespace::Html => {
            if tag_name.eq_ignore_ascii_case("svg") {
                MarkupNamespace::Svg
            } else if tag_name.eq_ignore_ascii_case("math") {
                MarkupNamespace::MathMl
            } else {
                MarkupNamespace::Html
            }
        }
        MarkupNamespace::MathMlTextIntegration => {
            if tag_name.eq_ignore_ascii_case("mglyph")
                || tag_name.eq_ignore_ascii_case("malignmark")
            {
                MarkupNamespace::MathMl
            } else if tag_name.eq_ignore_ascii_case("svg") {
                MarkupNamespace::Svg
            } else if tag_name.eq_ignore_ascii_case("math") {
                MarkupNamespace::MathMl
            } else {
                MarkupNamespace::Html
            }
        }
        MarkupNamespace::Svg => {
            if tag_name.eq_ignore_ascii_case("foreignobject")
                || tag_name.eq_ignore_ascii_case("desc")
                || tag_name.eq_ignore_ascii_case("title")
            {
                MarkupNamespace::Html
            } else {
                MarkupNamespace::Svg
            }
        }
        MarkupNamespace::MathMl => {
            if tag_name.eq_ignore_ascii_case("mi")
                || tag_name.eq_ignore_ascii_case("mo")
                || tag_name.eq_ignore_ascii_case("mn")
                || tag_name.eq_ignore_ascii_case("ms")
                || tag_name.eq_ignore_ascii_case("mtext")
            {
                MarkupNamespace::MathMlTextIntegration
            } else if tag_name.eq_ignore_ascii_case("annotation-xml") {
                match encoding_attr() {
                    AnnotationEncoding::Html => MarkupNamespace::Html,
                    AnnotationEncoding::Foreign => MarkupNamespace::MathMl,
                    AnnotationEncoding::Dynamic => MarkupNamespace::MathMlDynamicAnnotationXml,
                }
            } else {
                MarkupNamespace::MathMl
            }
        }
        MarkupNamespace::MathMlDynamicAnnotationXml => {
            if tag_name.eq_ignore_ascii_case("svg") {
                MarkupNamespace::Svg
            } else if tag_name.eq_ignore_ascii_case("math") {
                MarkupNamespace::MathMl
            } else if tag_name.eq_ignore_ascii_case("annotation-xml")
                && encoding_attr() == AnnotationEncoding::Html
            {
                MarkupNamespace::Html
            } else {
                MarkupNamespace::MathMlDynamicAnnotationXmlNested
            }
        }
        MarkupNamespace::MathMlDynamicAnnotationXmlNested => {
            if tag_name.eq_ignore_ascii_case("math") {
                MarkupNamespace::MathMl
            } else if tag_name.eq_ignore_ascii_case("annotation-xml")
                && encoding_attr() == AnnotationEncoding::Html
            {
                MarkupNamespace::Html
            } else {
                MarkupNamespace::MathMlDynamicAnnotationXmlNested
            }
        }
    }
}

pub(crate) struct ForeignNamespaceStack<'a> {
    initial: MarkupNamespace,
    frames: Vec<(&'a str, MarkupNamespace)>,
}

impl<'a> ForeignNamespaceStack<'a> {
    pub(crate) fn new(initial: MarkupNamespace) -> Self {
        Self {
            initial,
            frames: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn current(&self) -> MarkupNamespace {
        self.frames
            .last()
            .map_or(self.initial, |&(_, namespace)| namespace)
    }

    #[inline]
    pub(crate) fn is_html_context(&self) -> bool {
        self.current().is_html_context()
    }

    pub(crate) fn enter_tag(&mut self, tag: &crate::html_parser::Tag<'a>) {
        let current = self.current();
        if tag.self_closing || (current.is_html_context() && is_void_element(tag.name)) {
            return;
        }
        let next = child_namespace_for_tag(current, tag.name, || {
            classify_annotation_encoding(tag.attrs().map(|attr| (attr.name, attr.value)))
        });
        if self.frames.is_empty()
            && self.initial == MarkupNamespace::Html
            && next == MarkupNamespace::Html
        {
            return;
        }
        self.frames.push((tag.name, next));
    }

    pub(crate) fn exit_tag(&mut self, tag_name: &str) {
        if let Some(pos) = self
            .frames
            .iter()
            .rposition(|&(open, _)| open.eq_ignore_ascii_case(tag_name))
        {
            self.frames.truncate(pos);
        }
    }
}

struct PreserveWhitespaceStack<'a> {
    initial: bool,
    /// `(tag_name, preserves_whitespace)` — tracks active preserving tags plus
    /// nested `<template shadowrootmode=...>` while already active so closing
    /// the shadow template pops itself rather than an enclosing inert `<template>`.
    frames: Vec<(&'a str, bool)>,
    preserving_depth: usize,
}

impl<'a> PreserveWhitespaceStack<'a> {
    #[inline]
    fn new(initial: bool) -> Self {
        Self {
            initial,
            frames: Vec::new(),
            preserving_depth: 0,
        }
    }

    #[inline]
    fn active(&self) -> bool {
        self.initial || self.preserving_depth > 0
    }

    #[inline]
    fn enter_tag(&mut self, tag: &crate::html_parser::Tag<'a>) {
        if tag.self_closing || is_void_element(tag.name) {
            return;
        }
        let is_shadow_template = tag.name.eq_ignore_ascii_case("template")
            && tag
                .attrs()
                .any(|attr| attr.name.eq_ignore_ascii_case("shadowrootmode"));
        if crate::preserves_whitespace_tag(tag.name) && !is_shadow_template {
            self.frames.push((tag.name, true));
            self.preserving_depth += 1;
        } else if is_shadow_template && !self.frames.is_empty() {
            self.frames.push((tag.name, false));
        }
    }

    #[inline]
    fn exit_tag(&mut self, tag_name: &str) {
        if !self.frames.is_empty() {
            if let Some(pos) = self
                .frames
                .iter()
                .rposition(|&(open, _)| open.eq_ignore_ascii_case(tag_name))
            {
                for &(_, preserves) in &self.frames[pos..] {
                    if preserves {
                        self.preserving_depth -= 1;
                    }
                }
                self.frames.truncate(pos);
            }
        }
    }
}

struct InertTemplateStack<'a> {
    /// `(tag_name, is_html_inert_template)` — stays empty (zero allocation)
    /// until an HTML-namespace `<template>` opens; tracks nested elements while
    /// active so closing a foreign `<svg><template>` or enclosing `</svg>` never
    /// mis-decrements an outer HTML `<template>` depth.
    frames: Vec<(&'a str, bool)>,
    inert_depth: usize,
}

impl Default for InertTemplateStack<'_> {
    #[inline]
    fn default() -> Self {
        Self {
            frames: Vec::new(),
            inert_depth: 0,
        }
    }
}

impl<'a> InertTemplateStack<'a> {
    #[inline]
    fn active(&self) -> bool {
        self.inert_depth > 0
    }

    #[inline]
    fn enter_tag(&mut self, tag: &crate::html_parser::Tag<'a>, is_html_context: bool) {
        if tag.self_closing || (is_html_context && is_void_element(tag.name)) {
            return;
        }
        if is_html_context && tag.name.eq_ignore_ascii_case("template") {
            self.frames.push((tag.name, true));
            self.inert_depth += 1;
        } else if !self.frames.is_empty() {
            self.frames.push((tag.name, false));
        }
    }

    #[inline]
    fn exit_tag(&mut self, tag_name: &str) {
        if self.frames.is_empty() {
            return;
        }
        // Per WHATWG HTML5 §13.2.6.4.18 ("in template" mode), a non-`template`
        // end tag cannot close an ancestor outside an open HTML `<template>`.
        let is_template_close = tag_name.eq_ignore_ascii_case("template");
        let mut pos = None;
        for idx in (0..self.frames.len()).rev() {
            let (open, is_inert_tpl) = self.frames[idx];
            if open.eq_ignore_ascii_case(tag_name) {
                pos = Some(idx);
                break;
            }
            if !is_template_close && is_inert_tpl {
                break;
            }
        }
        if let Some(pos) = pos {
            for &(_, is_inert_tpl) in &self.frames[pos..] {
                if is_inert_tpl {
                    self.inert_depth -= 1;
                }
            }
            self.frames.truncate(pos);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SectionCompileContext {
    initial_namespace: MarkupNamespace,
    preserve_whitespace: bool,
}

#[derive(Clone, Copy, Default)]
struct FragmentTextMode {
    namespace: MarkupNamespace,
    ignore_initial_lf: bool,
    preserve_whitespace: bool,
}

/// Fast ASCII case-insensitive check for whether template markup contains any
/// `<noscript` opening tag.
fn contains_noscript_tag(html: &str) -> bool {
    contains_opening_tag_ascii(html, b"noscript")
}

/// Fast ASCII case-insensitive check for whether template markup contains a
/// `<pre>`, `<textarea>`, or `<listing>` opening tag whose initial-LF parsing
/// depends on whether the enclosing namespace is HTML or foreign (SVG/MathML).
fn contains_initial_lf_tag(html: &str) -> bool {
    contains_opening_tag_ascii(html, b"pre")
        || contains_opening_tag_ascii(html, b"textarea")
        || contains_opening_tag_ascii(html, b"listing")
}

/// Returns true when a named `<for>` body can compile differently across HTML
/// and foreign (SVG/MathML) namespaces (`<noscript>` fallback stripping,
/// HTML-only initial-LF handling on `<pre>`/`<textarea>`/`<listing>`,
/// `<template>` inert vs. foreign live-child semantics, or HTML-only rawtext /
/// RCDATA parsing on `<xmp>`, `<title>`, `<script>`, `<iframe>`, `<noembed>`,
/// `<noframes>`, and `<plaintext>`).
pub(crate) fn is_namespace_sensitive_markup(html: &str) -> bool {
    contains_noscript_tag(html)
        || contains_initial_lf_tag(html)
        || contains_opening_tag_ascii(html, b"template")
        || contains_opening_tag_ascii(html, b"xmp")
        || contains_opening_tag_ascii(html, b"title")
        || contains_opening_tag_ascii(html, b"script")
        || contains_opening_tag_ascii(html, b"iframe")
        || contains_opening_tag_ascii(html, b"noembed")
        || contains_opening_tag_ascii(html, b"noframes")
        || contains_opening_tag_ascii(html, b"plaintext")
}

fn contains_opening_tag_ascii(html: &str, needle: &[u8]) -> bool {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i + 1 + needle.len() <= bytes.len() {
        let Some(offset) = html[i..].find('<') else {
            return false;
        };
        i += offset + 1;
        let end = i + needle.len();
        if end > bytes.len() {
            return false;
        }
        if bytes[i..end].eq_ignore_ascii_case(needle)
            && bytes
                .get(end)
                .is_none_or(|&b| b.is_ascii_whitespace() || b == b'/' || b == b'>')
        {
            return true;
        }
    }
    false
}

/// A compiled template section.
///
/// Used for the root template and for nested block-table entries.
/// `conditionals` and `repeats` point at block-table indices instead of
/// inlining raw body HTML so the client never reparses nested template syntax.
/// The final `html` payload is marker-free; client-created DOM uses the
/// locator tables to connect bindings without scanning comments or attrs.
#[derive(Default)]
struct TemplateSectionMeta {
    /// Marker-free static HTML for client-created DOM.
    html: String,
    /// Authoring markup namespace inherited from the enclosing section.
    initial_namespace: MarkupNamespace,
    /// True when extracted inside a whitespace-preserving element.
    initial_preserve_whitespace: bool,
    /// Intermediate text bindings collected during compilation.
    /// These are resolved into `text_runs` or `i18n_inits` during finalization.
    text_bindings: Vec<TextBinding>,
    /// Intermediate static-only localized attributes collected during tag compilation.
    /// Resolved into `i18n_inits` with final pre-order element indices during finalization.
    static_i18n_attrs: Vec<(String, Vec<CompiledAttrPart>)>,
    /// Byte offsets in `html` where compiler-generated text markers start.
    /// Authored CSS may contain marker-like text; only these offsets are metadata.
    text_marker_offsets: Vec<usize>,
    /// Client text-run metadata: `(slot, parts, raw)`.
    /// `raw` is true when the binding uses triple-brace `{{{...}}}` syntax.
    text_runs: Vec<(SlotLocator, Vec<CompiledAttrPart>, bool)>,
    /// Static-only localized text/attribute initializers emitted as `"il"`.
    i18n_inits: Vec<StaticI18nInit>,
    /// Attribute bindings in source order, shared by SSR markers and client `ag[]` locators.
    attr_bindings: Vec<CompiledAttrBinding>,
    /// Client attribute groups: `(element_index, start, count)`.
    attr_groups: Vec<(usize, usize, usize)>,
    /// Conditional blocks: `(condition_expression_ast, block_index)`.
    conditionals: Vec<(ConditionExpr, usize)>,
    /// Client conditional anchor slots aligned to `conditionals`.
    condition_slots: Vec<SlotLocator>,
    /// Lazy conditional positions paired with their client prefetch trigger codes.
    lazy_conditions: Vec<(usize, u8)>,
    /// For-loop blocks and their optional first-child key paths.
    repeats: Vec<CompiledRepeat>,
    /// Client repeat anchor slots aligned to `repeats`.
    repeat_slots: Vec<SlotLocator>,
    /// Additive compile-time virtualization plans (empty for ordinary templates).
    virtual_plans: Vec<CompiledVirtualPlan>,
    /// Body-level events: `(event_name, handler_method, argument_specs, flags)`.
    events: Vec<EventBinding>,
    /// Pre-finalization event targets aligned to `events` (`None` = local element
    /// resolved from `data-ev`, `Some(-2)` = `document`, `Some(-3)` = `window`).
    pending_event_targets: Vec<Option<isize>>,
    /// Client event target indices aligned to `events` (`>= 0` element, `-2` document, `-3` window).
    event_targets: Vec<isize>,
    refs: Vec<(String, usize)>,
    child_uses: Vec<ChildElementUse>,
    ssr_layout: SsrLayout,
    /// True when this section (or a nested conditional/repeat block) contains
    /// a live form control or a binding on a form-control property.
    has_form_controls: bool,
    /// Minimal DOM topology for build-time fast-row blueprint generation.
    blueprint_dom: Option<Box<blueprint_plan::BlueprintDom>>,
}

/// Build-time record of a custom-element instantiation inside one template
/// section, including its explicitly bound props and dynamic binding indices.
struct ChildElementUse {
    tag_name: String,
    bound_props: Vec<String>,
    dynamic_props: Vec<(String, bool, usize)>,
}

impl TemplateSectionMeta {
    /// Client prefetch trigger for a lazy conditional at `position`.
    fn lazy_trigger(&self, position: usize) -> Option<u8> {
        self.lazy_conditions
            .iter()
            .find_map(|&(index, trigger)| (index == position).then_some(trigger))
    }

    fn is_lazy_condition(&self, position: usize) -> bool {
        self.lazy_trigger(position).is_some()
    }

    fn is_empty_global_event_block(&self) -> bool {
        is_only_i18n_placeholders(&self.html)
            && self.conditionals.is_empty()
            && self.repeats.is_empty()
            && self.event_targets.iter().any(|&t| t < 0)
            && self.i18n_inits.iter().all(|init| {
                matches!(init.target, StaticI18nTarget::Text(_))
                    && init
                        .parts
                        .iter()
                        .all(|p| !matches!(p, CompiledAttrPart::Static(s) if !s.is_empty()))
            })
            && self.text_runs.iter().all(|(_, parts, raw)| {
                !*raw
                    && parts
                        .iter()
                        .all(|p| !matches!(p, CompiledAttrPart::Static(s) if !s.is_empty()))
            })
    }
}

fn is_only_i18n_placeholders(mut html: &str) -> bool {
    while !html.is_empty() {
        if let Some(rest) = html
            .strip_prefix("&#x200b;")
            .or_else(|| html.strip_prefix('\u{200b}'))
            .or_else(|| html.strip_prefix("<!---->"))
        {
            html = rest;
        } else {
            return false;
        }
    }
    true
}

#[derive(Clone)]
struct SlotLocator {
    /// Pre-order index of the parent element: 0 is the section root, elements
    /// are numbered 1..N in the order a depth-first walk of `html` meets them.
    parent_index: usize,
    before_index: usize,
    order: usize,
}

struct CompiledRepeat {
    collection: String,
    item_var: String,
    block_index: usize,
    key_path: Option<String>,
    named_id: Option<usize>,
    callsite_namespace: MarkupNamespace,
    callsite_preserve_whitespace: bool,
}

/// Borrowed authoring text; skipping a structural key never shifts source offsets.
#[derive(Clone)]
struct TemplateSource<'a> {
    source: &'a str,
    range: Range<usize>,
    repeat_keys: Vec<usize>,
    sticky_offsets: Vec<usize>,
    in_for: bool,
    trim_boundary_formatting: bool,
}

impl<'a> From<&'a str> for TemplateSource<'a> {
    fn from(source: &'a str) -> Self {
        Self {
            source,
            range: 0..source.len(),
            repeat_keys: Vec::new(),
            sticky_offsets: Vec::new(),
            in_for: false,
            trim_boundary_formatting: false,
        }
    }
}

impl<'a> TemplateSource<'a> {
    fn html(&self) -> &'a str {
        &self.source[self.range.clone()]
    }

    fn slice(&self, range: Range<usize>) -> Self {
        Self {
            source: self.source,
            range: self.range.start + range.start..self.range.start + range.end,
            repeat_keys: self.repeat_keys.clone(),
            sticky_offsets: self.sticky_offsets.clone(),
            in_for: self.in_for,
            trim_boundary_formatting: false,
        }
    }

    /// Mark this block or component body for edge formatting trimming unless
    /// compiled inside a whitespace-preserving context.
    fn trim_boundary_formatting(mut self) -> Self {
        self.trim_boundary_formatting = true;
        self
    }

    fn with_trimmed_leading_boundary(mut self) -> Self {
        let html = self.html();
        let trimmed = html.trim_start_matches(crate::is_html_ascii_whitespace);
        let leading = html.len() - trimmed.len();
        if (trimmed.is_empty() || trimmed.starts_with('<'))
            && crate::is_formatting_whitespace(&html[..leading])
        {
            self.range.start += leading;
        }
        self
    }

    #[cold]
    #[inline(never)]
    fn locate_error(&self, error: crate::ParserError) -> crate::ParserError {
        match error {
            crate::ParserError::Template(diagnostic) => (*diagnostic)
                .at_offset(self.source, self.range.start)
                .into(),
            other => other,
        }
    }
}

struct ParsedForBlock<'a> {
    collection: String,
    item_var: String,
    key_path: Option<String>,
    id: Option<String>,
    definition: bool,
    body: TemplateSource<'a>,
    virtual_plan: Option<CompiledVirtualPlan>,
    offset: usize,
    consumed: usize,
}

struct ParsedRepeatKey {
    path: String,
    attr_range: Range<usize>,
}

/// Collected metadata produced by [`compile_to_metadata`].
///
/// The root template emits directly into the top-level metadata object.
/// Nested blocks live in `blocks` and are referenced by index from `c` / `r`.
struct TemplateMeta {
    root: TemplateSectionMeta,
    blocks: Vec<TemplateSectionMeta>,
    has_named_repeats: bool,
    /// Root-level events from the `<template>` wrapper tag.
    /// Attached to the host element (shadow root host) by the client.
    root_events: Vec<EventBinding>,
    lazy: Vec<LazyDefinition>,
}

struct LazyDefinition {
    block_index: usize,
    id: String,
}

/// Listener option bitflags emitted on `eg` groups and `re` root events.
const EVENT_FLAG_CAPTURE: u8 = 1;
const EVENT_FLAG_PASSIVE: u8 = 2;

/// Target sentinel for `@document:<event>` (`host.ownerDocument`).
const EVENT_TARGET_DOCUMENT: isize = -2;
/// Target sentinel for `@window:<event>` (`host.ownerDocument.defaultView`).
const EVENT_TARGET_WINDOW: isize = -3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventTargetKind {
    Local,
    Document,
    Window,
}

impl EventTargetKind {
    #[inline]
    fn sentinel(self) -> Option<isize> {
        match self {
            Self::Local => None,
            Self::Document => Some(EVENT_TARGET_DOCUMENT),
            Self::Window => Some(EVENT_TARGET_WINDOW),
        }
    }
}

#[derive(Default)]
struct RootEvents {
    host: Vec<EventBinding>,
    global: Vec<(EventBinding, isize)>,
}

type EventBinding = (String, String, Vec<EventArg>, u8);

/// Result of parsing one `@event` attribute: the target kind, event binding
/// (`event_name`, `handler_name`, `args`, `flags`), plus the number of bytes consumed.
type ParsedEventAttr = (EventTargetKind, String, String, Vec<EventArg>, u8, usize);

#[derive(Clone, Debug, PartialEq)]
enum EventArg {
    Event,
    Path(String),
    String(String),
    Number(String),
    Bool(bool),
    Null,
}

enum CompiledAttrBinding {
    Simple {
        name: String,
        value: String,
    },
    Complex {
        name: String,
        value: String,
    },
    Boolean {
        name: String,
        condition: ConditionExpr,
    },
    Template {
        name: String,
        parts: Vec<CompiledAttrPart>,
    },
    NativeStringProp {
        name: &'static str,
        value: String,
    },
    NativeBoolProp {
        name: &'static str,
        condition: ConditionExpr,
        prime: bool,
    },
}

#[derive(Clone)]
enum TextBinding {
    Path { path: String, raw: bool },
    Message(MessageUse),
}

#[derive(Clone)]
enum StaticI18nTarget {
    Text(usize),
    Attr(String),
}

#[derive(Clone)]
struct StaticI18nInit {
    element_index: usize,
    target: StaticI18nTarget,
    parts: Vec<CompiledAttrPart>,
}

#[derive(Clone)]
enum CompiledAttrPart {
    Static(String),
    Dynamic(String),
    Message(MessageUse),
}

struct CompiledTemplatePayload {
    template_json: String,
    // Render and structural roots retain the established whole-key navigation
    // contract. Event-only roots belong to the read plan, not this allowlist.
    navigation_roots: Vec<String>,
    hydration_reads: Option<webui_protocol::HydrationReadPlan>,
    reactive_read_triggers: Option<ReactiveReadTriggers>,
    lazy_templates: Vec<super::LazyTemplateArtifact>,
}

fn navigation_surface(roots: &[String], hydration: &StateSurface) -> StateSurface {
    match hydration {
        StateSurface::All => StateSurface::All,
        StateSurface::Keys(keys) => StateSurface::keys(union_state_keys(roots, keys)),
        StateSurface::None => StateSurface::keys(roots.to_vec()),
    }
}

/// Union two sorted-or-unsorted key sets into a sorted, deduplicated allowlist.
///
/// Called once per component at build time (a cold path), so clarity wins over
/// micro-optimization; the result feeds the runtime projection allowlist.
fn union_state_keys(roots: &[String], attrs: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(roots.len() + attrs.len());
    keys.extend_from_slice(roots);
    keys.extend_from_slice(attrs);
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[derive(Default)]
struct TemplateBuildMetadata {
    roots: Vec<String>,
    // A lazily extended mask, indexed in browser root order. Rendering or
    // repeating a root anywhere promotes it to the whole navigation surface.
    event_only: Vec<bool>,
    has_events: bool,
    has_virtual_plans: bool,
    has_primed_native_props: bool,
    #[cfg(test)]
    scope_count: usize,
}

impl TemplateBuildMetadata {
    fn record(&mut self, key: &str, event: bool) {
        if let Some(i) = self.roots.iter().position(|root| root == key) {
            if !event {
                if let Some(only) = self.event_only.get_mut(i) {
                    *only = false;
                }
            }
        } else {
            if event {
                self.event_only.resize(self.roots.len(), false);
                self.event_only.push(true);
            }
            self.roots.push(key.to_owned());
        }
    }

    fn into_navigation_roots(mut self) -> Vec<String> {
        if !self.event_only.is_empty() {
            let mut mask = self.event_only.into_iter();
            self.roots.retain(|_| mask.next() != Some(true));
        }
        self.roots
    }
}

struct TemplatePayloadOptions<'a> {
    shadow_dom: bool,
    emit_static_host: bool,
    owner: &'a str,
    compile_hydration_reads: bool,
}

struct ShadowRootEmitOptions<'a> {
    shadow_dom: bool,
    delegates_focus: bool,
    clonable: bool,
    serializable: bool,
    reference_target: Option<Cow<'a, str>>,
}

impl ShadowRootEmitOptions<'_> {
    #[inline]
    fn has_extra_options(&self) -> bool {
        self.delegates_focus
            || self.clonable
            || self.serializable
            || self.reference_target.is_some()
    }
}

struct ShadowTemplateWrapper<'a> {
    body: Range<usize>,
    delegates_focus: bool,
    clonable: bool,
    serializable: bool,
    reference_target: Option<Cow<'a, str>>,
}

struct RootScope<'a> {
    name: &'a str,
    block_index: usize,
    parent: Option<usize>,
}

struct RootVisit<'a> {
    block: &'a TemplateSectionMeta,
    scope: Option<usize>,
}

/// Generate a compiled template as JSON-safe metadata.
///
/// Condition plans are embedded in the returned metadata.
///
/// # Flow
///
/// 1. Extract `@event` bindings from the `<template>` wrapper (→ `root_events`).
/// 2. Strip the open declarative Shadow DOM wrapper if present.
/// 3. Compile the inner body via [`compile_to_metadata`].
/// 4. Serialize into JSON metadata with condition plans.
///
/// # Compilation rules
///
/// | Source syntax                          | Metadata field(s)          | Client `h` result                 |
/// |---------------------------------------|----------------------------|-----------------------------------|
/// | `{{expr}}`, `{{{expr}}}`, mixed text  | `tx[]`                     | dynamic text run removed          |
/// | `href="{{url}}"`, `class="x {{y}}"`   | `a[]` + `ag[]`             | element kept marker-free          |
/// | `?disabled="{{expr}}"`                | `a[]` + `ag[]`             | element kept marker-free          |
/// | `:config="{{settings}}"`              | `a[]` + `ag[]`             | element kept marker-free          |
/// | `<if condition="…">body</if>`         | `c[]` + `cl[]` + `b[]`     | block removed; anchor slot stored |
/// | `<for each="v in coll">body</for>`    | `r[]` + `rl[]` + `b[]`     | block removed; anchor slot stored |
/// | first concrete `key="{{v.id}}"`       | optional fifth `r[]` field | relative repeat key path stored   |
/// | `<link>` / `<style>` child nodes      | `h`                        | preserved in static HTML          |
/// | `@event="{handler(e)}"`               | `eg[]`                     | element kept marker-free          |
/// | `w-ref={name}`                       | *(removed)*               | Compiled owner ref                |
/// | `<outlet />` / `<outlet></outlet>`    | *(stays in HTML)*          | `<outlet></outlet>`               |
///
/// # Errors
///
/// Returns [`crate::ParserError::Template`] if the template contains an invalid
/// `@event` handler, non-braced `w-ref`, invalid concrete-child repeat key,
/// or an invalid, duplicate, unresolved, or item-incompatible named repeat.
pub fn generate_compiled_template(tag_name: &str, html_content: &str) -> Result<String> {
    Ok(generate_compiled_template_with_root_source(
        html_content,
        html_content,
        TemplatePayloadOptions {
            owner: tag_name,
            shadow_dom: false,
            emit_static_host: false,
            compile_hydration_reads: false,
        },
    )?
    .template_json)
}

fn generate_compiled_template_with_root_source(
    html_content: &str,
    root_event_source: &str,
    options: TemplatePayloadOptions<'_>,
) -> Result<CompiledTemplatePayload> {
    let tag_name = options.owner;
    let source = TemplateSource::from(html_content);
    let trimmed = html_content.trim();
    let raw_root = root_event_source.trim();
    let shadow_wrapper = parse_shadow_template_wrapper(trimmed);
    // Only unwrap a Light DOM root `<template>` wrapper when `html_content` is
    // still the unprocessed authored source (`trimmed == raw_root`). Once
    // `HtmlParser` has unwrapped the outer Light DOM root wrapper, any nested
    // `<template>` inside `html_content` is a literal inert `<template>`.
    let light_wrapper = if shadow_wrapper.is_none() && trimmed == raw_root {
        parse_light_root_template_wrapper(trimmed)
    } else {
        None
    };
    let mut root_events = if shadow_wrapper.is_some() || light_wrapper.is_some() {
        extract_root_events(tag_name, trimmed)?
    } else {
        RootEvents::default()
    };
    if root_events.host.is_empty()
        && root_events.global.is_empty()
        && raw_root != trimmed
        && (parse_shadow_template_wrapper(raw_root).is_some()
            || parse_light_root_template_wrapper(raw_root).is_some())
    {
        root_events = extract_root_events(tag_name, raw_root)?;
    }
    let leading = html_content.len() - html_content.trim_start().len();
    let (body, shadow_emit) = match (shadow_wrapper, light_wrapper) {
        (Some(wrapper), _) => (
            source.slice(leading + wrapper.body.start..leading + wrapper.body.end),
            ShadowRootEmitOptions {
                shadow_dom: true,
                delegates_focus: wrapper.delegates_focus,
                clonable: wrapper.clonable,
                serializable: wrapper.serializable,
                reference_target: wrapper.reference_target,
            },
        ),
        (None, Some(body_range)) => (
            source
                .slice(leading + body_range.start..leading + body_range.end)
                .trim_boundary_formatting(),
            ShadowRootEmitOptions {
                shadow_dom: options.shadow_dom,
                delegates_focus: false,
                clonable: false,
                serializable: false,
                reference_target: None,
            },
        ),
        (None, None) => (
            source.clone().trim_boundary_formatting(),
            ShadowRootEmitOptions {
                shadow_dom: options.shadow_dom,
                delegates_focus: false,
                clonable: false,
                serializable: false,
                reference_target: None,
            },
        ),
    };
    let meta = compile_to_metadata_with_dom(tag_name, body, root_events, shadow_emit.shadow_dom)?;
    let mut build_meta = collect_template_build_metadata(&meta);
    if options.emit_static_host
        && (build_meta.has_virtual_plans
            || !meta.root.virtual_plans.is_empty()
            || meta.blocks.iter().any(|b| !b.virtual_plans.is_empty()))
    {
        return Err(crate::virtual_repeat::scriptless_virtual_host_error(tag_name).into());
    }
    if options.emit_static_host && build_meta.has_events {
        return Err(scriptless_component_events(tag_name).into());
    }
    if options.emit_static_host && build_meta.has_primed_native_props {
        return Err(scriptless_client_property(tag_name).into());
    }
    let (read_plan, reactive_triggers) = if options.compile_hydration_reads
        && (!build_meta.roots.is_empty() || meta_has_child_elements(&meta))
    {
        let compiled = hydration_reads::compile(tag_name, &meta)?;
        for root in compiled.plan.roots.iter().filter(|root| root.reaches_event) {
            build_meta.record(&root.key, true);
        }
        let plan = (!compiled.plan.roots.is_empty()).then_some(compiled.plan);
        let triggers = (plan.is_some() || !compiled.triggers.child_uses.is_empty())
            .then_some(compiled.triggers);
        (plan, triggers)
    } else {
        (None, None)
    };
    let (template_json, lazy_templates) = emit_compiled_template_payload(
        html_content,
        &meta,
        &build_meta.roots,
        options,
        &shadow_emit,
    );
    Ok(CompiledTemplatePayload {
        template_json,
        navigation_roots: build_meta.into_navigation_roots(),
        hydration_reads: read_plan,
        reactive_read_triggers: reactive_triggers,
        lazy_templates,
    })
}

fn meta_has_child_elements(meta: &TemplateMeta) -> bool {
    !meta.root.child_uses.is_empty() || meta.blocks.iter().any(|block| !block.child_uses.is_empty())
}

struct SectionEmitCtx<'a> {
    references: Option<&'a lazy_templates::Plan>,
    deps: &'a reactive_plan::SectionDepMap,
    paths: &'a mut reactive_plan::PathTable,
}

fn emit_compiled_template_payload(
    html_content: &str,
    meta: &TemplateMeta,
    browser_roots: &[String],
    options: TemplatePayloadOptions,
    shadow: &ShadowRootEmitOptions<'_>,
) -> (String, Vec<super::LazyTemplateArtifact>) {
    let dep_plan = reactive_plan::DepPlan::build(meta);
    let lazy_plan = lazy_templates::Plan::new(options.owner, meta, &dep_plan);
    let mut path_table = reactive_plan::PathTable::default();
    let mut out = String::with_capacity(512 + html_content.len());
    out.push('{');

    emit_json_template_section(
        &meta.root,
        &mut out,
        SectionEmitCtx {
            references: lazy_plan.as_ref(),
            deps: dep_plan.root(),
            paths: &mut path_table,
        },
    );

    // sd: `1` for a plain open shadow root (zero-alloc shared constant on the
    // client), or a pre-compiled `ShadowRootInit` object ready to pass directly
    // to `attachShadow()` with zero runtime allocation or option decoding.
    if shadow.shadow_dom {
        if !shadow.has_extra_options() {
            out.push_str(",\"sd\":1");
        } else {
            out.push_str(",\"sd\":{\"mode\":\"open\"");
            if shadow.delegates_focus {
                out.push_str(",\"delegatesFocus\":true");
            }
            if shadow.clonable {
                out.push_str(",\"clonable\":true");
            }
            if shadow.serializable {
                out.push_str(",\"serializable\":true");
            }
            if let Some(reference_target) = shadow.reference_target.as_deref() {
                out.push_str(",\"referenceTarget\":");
                emit_js_string(reference_target, &mut out);
            }
            out.push('}');
        }
    }

    if options.emit_static_host {
        out.push_str(",\"th\":1");
    }

    // re: root events
    if !meta.root_events.is_empty() {
        out.push_str(",\"re\":[");
        for (i, (event, handler, args, flags)) in meta.root_events.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            emit_js_string(event, &mut out);
            out.push(',');
            emit_js_string(handler, &mut out);
            out.push(',');
            emit_js_event_args(args, &mut out);
            if *flags != 0 {
                let _ = write!(out, ",{flags}");
            }
            out.push(']');
        }
        out.push(']');
    }

    let derived_attributes = !browser_roots.is_empty()
        && browser_roots.iter().all(|root| {
            root.is_ascii() && webui_protocol::attrs::property_to_attribute(root).is_none()
        });
    if !browser_roots.is_empty() {
        out.push_str(",\"tr\":[");
        for (i, root) in browser_roots.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            emit_js_string(root, &mut out);
        }
        out.push(']');
        if !derived_attributes {
            out.push_str(",\"ta\":[");
            for (i, root) in browser_roots.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let attr = webui_protocol::attrs::camel_to_kebab(root);
                emit_js_string(&attr, &mut out);
            }
            out.push(']');
        }
    }

    // b: nested block table
    if !meta.blocks.is_empty() {
        out.push_str(",\"b\":[");
        let mut wrote = false;
        for (i, block) in meta.blocks.iter().enumerate() {
            if lazy_plan.as_ref().is_some_and(|plan| !plan.is_eager(i)) {
                continue;
            }
            if wrote {
                out.push(',');
            }
            wrote = true;
            out.push('{');
            emit_json_template_section(
                block,
                &mut out,
                SectionEmitCtx {
                    references: lazy_plan.as_ref(),
                    deps: dep_plan.block(i),
                    paths: &mut path_table,
                },
            );
            out.push('}');
        }
        out.push(']');
    }

    path_table.emit(&mut out);
    out.push_str(TEMPLATE_META_VERSION_FIELD);
    out.push('}');
    (
        out,
        lazy_plan.map_or_else(Vec::new, |plan| plan.emit(options.owner, meta, &dep_plan)),
    )
}

fn emit_js_string(s: &str, out: &mut String) {
    out.push('"');
    let mut index = 0usize;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    while index < s.len() {
        let remaining = &s[index..];
        if remaining.as_bytes().starts_with(b"</")
            && remaining
                .as_bytes()
                .get(2..8)
                .map(|bytes| bytes.eq_ignore_ascii_case(b"script"))
                .unwrap_or(false)
        {
            out.push_str("\\u003C");
            index += 1;
            continue;
        }
        let Some(ch) = remaining.chars().next() else {
            break;
        };
        match ch {
            '\0' => out.push_str("\\u0000"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '\u{0001}'..='\u{001f}' => {
                let code = ch as usize;
                out.push_str("\\u00");
                out.push(char::from(HEX[(code >> 4) & 0x0f]));
                out.push(char::from(HEX[code & 0x0f]));
            }
            _ => out.push(ch),
        }
        index += ch.len_utf8();
    }
    out.push('"');
}

fn emit_js_event_args(args: &[EventArg], out: &mut String) {
    out.push('[');
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match arg {
            EventArg::Event => out.push_str(r#"["e"]"#),
            EventArg::Path(path) => {
                out.push_str(r#"["p","#);
                emit_js_string(path, out);
                out.push(']');
            }
            EventArg::String(value) => {
                out.push_str(r#"["s","#);
                emit_js_string(value, out);
                out.push(']');
            }
            EventArg::Number(value) => {
                out.push_str(r#"["n","#);
                out.push_str(value);
                out.push(']');
            }
            EventArg::Bool(value) => out.push_str(if *value { r#"["b",1]"# } else { r#"["b",0]"# }),
            EventArg::Null => out.push_str(r#"["z"]"#),
        }
    }
    out.push(']');
}

fn event_args_use_event(args: &[EventArg]) -> bool {
    for arg in args {
        if matches!(arg, EventArg::Event) {
            return true;
        }
    }
    false
}

struct EventGroup<'a> {
    event: &'a str,
    flags: u8,
    bindings: Vec<usize>,
}

fn emit_js_event_groups(events: &[EventBinding], targets: &[isize], out: &mut String) {
    let groups = collect_event_groups(events, targets);
    out.push_str(",\"eg\":[");
    for (group_index, group) in groups.iter().enumerate() {
        if group_index > 0 {
            out.push(',');
        }
        out.push('[');
        emit_js_string(group.event, out);
        out.push_str(",[");
        for (binding_index, event_index) in group.bindings.iter().enumerate() {
            if binding_index > 0 {
                out.push(',');
            }
            let (_, handler, args, _) = &events[*event_index];
            let target = targets[*event_index];
            out.push('[');
            emit_js_string(handler, out);
            out.push(',');
            emit_js_event_args(args, out);
            out.push(',');
            let _ = write!(out, "{}", target);
            if event_args_use_event(args) {
                out.push_str(",1");
            }
            out.push(']');
        }
        out.push(']');
        if group.flags != 0 {
            let _ = write!(out, ",{}", group.flags);
        }
        out.push(']');
    }
    out.push(']');
}

fn collect_event_groups<'a>(events: &'a [EventBinding], targets: &[isize]) -> Vec<EventGroup<'a>> {
    let mut groups: Vec<EventGroup<'a>> = Vec::with_capacity(events.len());
    let mut group_indices =
        std::collections::HashMap::<(&'a str, u8), usize>::with_capacity(events.len());
    let mut last_group_for_target_event =
        std::collections::HashMap::<(isize, &'a str), usize>::with_capacity(events.len());

    for (index, (event, _, _, flags)) in events.iter().enumerate() {
        let key = (event.as_str(), *flags);
        let order_key = (targets[index], event.as_str());
        let min_group = last_group_for_target_event
            .get(&order_key)
            .copied()
            .unwrap_or(0);
        if let Some(group_index) = group_indices.get(&key).copied() {
            if group_index >= min_group {
                groups[group_index].bindings.push(index);
                last_group_for_target_event.insert(order_key, group_index);
                continue;
            }
        }
        let new_index = groups.len();
        group_indices.insert(key, new_index);
        last_group_for_target_event.insert(order_key, new_index);
        groups.push(EventGroup {
            event: event.as_str(),
            flags: *flags,
            bindings: vec![index],
        });
    }
    groups
}

fn emit_path_ref(path: &str, paths_table: &mut reactive_plan::PathTable, out: &mut String) {
    let idx = paths_table.intern(path);
    let _ = write!(out, "{idx}");
}

fn emit_json_attr_binding(
    binding: &CompiledAttrBinding,
    paths_table: &mut reactive_plan::PathTable,
    out: &mut String,
) {
    out.push('[');
    match binding {
        CompiledAttrBinding::Simple { name, value } => {
            emit_js_string(name, out);
            out.push_str(",0,");
            emit_path_ref(value, paths_table, out);
        }
        CompiledAttrBinding::Complex { name, value } => {
            emit_js_string(name, out);
            out.push_str(",1,");
            emit_path_ref(value, paths_table, out);
        }
        CompiledAttrBinding::Boolean { name, condition } => {
            emit_js_string(name, out);
            out.push_str(",2,");
            condition_plan::emit(condition, paths_table, out);
        }
        CompiledAttrBinding::Template { name, parts } => {
            emit_js_string(name, out);
            out.push_str(",3,");
            emit_js_text_parts(parts, paths_table, out);
        }
        CompiledAttrBinding::NativeStringProp { name, value } => {
            emit_js_string(name, out);
            out.push_str(",4,");
            emit_path_ref(value, paths_table, out);
        }
        CompiledAttrBinding::NativeBoolProp {
            name,
            condition,
            prime,
        } => {
            emit_js_string(name, out);
            out.push_str(if *prime { ",6," } else { ",5," });
            condition_plan::emit(condition, paths_table, out);
        }
    }
    out.push(']');
}

#[inline]
fn collect_template_build_metadata(meta: &TemplateMeta) -> TemplateBuildMetadata {
    let mut result = if meta.has_named_repeats {
        collect_template_roots::<true, false>(
            &meta.root,
            &meta.blocks,
            !meta.root_events.is_empty(),
        )
    } else {
        collect_template_roots::<false, false>(
            &meta.root,
            &meta.blocks,
            !meta.root_events.is_empty(),
        )
    };
    add_event_roots(&mut result, &meta.root_events, &[], None);
    result
}

#[inline(never)]
fn collect_template_roots<const SHARED: bool, const STOP_LAZY: bool>(
    root: &TemplateSectionMeta,
    blocks: &[TemplateSectionMeta],
    root_events: bool,
) -> TemplateBuildMetadata {
    let mut roots = TemplateBuildMetadata {
        has_events: root_events,
        ..Default::default()
    };
    let mut scopes = Vec::<RootScope<'_>>::new();
    let mut stack = Vec::with_capacity(1 + blocks.len());
    let mut visits = SHARED.then(crate::scoped_visits::ScopedVisits::default);
    stack.push(RootVisit {
        block: root,
        scope: None,
    });

    while let Some(visit) = stack.pop() {
        // Deduplicate when popped, not when queued, to retain discovery order.
        if let Some(visits) = &mut visits {
            if !named_repeats::visit_scope(visits, visit.block, &scopes, visit.scope) {
                continue;
            }
        }
        let block = visit.block;
        if !block.events.is_empty() {
            roots.has_events = true;
            if !STOP_LAZY {
                add_event_roots(&mut roots, &block.events, &scopes, visit.scope);
            }
        }

        for (_, parts, _) in &block.text_runs {
            add_part_roots(&mut roots, parts, &scopes, visit.scope);
        }

        for binding in &block.attr_bindings {
            match binding {
                CompiledAttrBinding::Simple { value, .. }
                | CompiledAttrBinding::Complex { value, .. }
                | CompiledAttrBinding::NativeStringProp { value, .. } => {
                    add_root(&mut roots, value, &scopes, visit.scope);
                }
                CompiledAttrBinding::Boolean { condition, .. } => {
                    add_condition_roots(&mut roots, condition, &scopes, visit.scope);
                }
                CompiledAttrBinding::NativeBoolProp {
                    condition, prime, ..
                } => {
                    if *prime {
                        roots.has_primed_native_props = true;
                    }
                    add_condition_roots(&mut roots, condition, &scopes, visit.scope);
                }
                CompiledAttrBinding::Template { parts, .. } => {
                    add_part_roots(&mut roots, parts, &scopes, visit.scope);
                }
            }
        }

        for (position, (condition, block_index)) in block.conditionals.iter().enumerate() {
            add_condition_roots(&mut roots, condition, &scopes, visit.scope);
            if STOP_LAZY && block.is_lazy_condition(position) {
                continue;
            }
            if let Some(child) = blocks.get(*block_index) {
                stack.push(RootVisit {
                    block: child,
                    scope: visit.scope,
                });
            }
        }

        for repeat in &block.repeats {
            add_root(&mut roots, &repeat.collection, &scopes, visit.scope);
            if SHARED && named_repeats::is_ancestor_block(repeat.block_index, &scopes, visit.scope)
            {
                continue;
            }
            if let Some(child) = blocks.get(repeat.block_index) {
                let scope = scopes.len();
                scopes.push(RootScope {
                    name: &repeat.item_var,
                    block_index: repeat.block_index,
                    parent: visit.scope,
                });
                stack.push(RootVisit {
                    block: child,
                    scope: Some(scope),
                });
            }
        }

        for plan in &block.virtual_plans {
            roots.has_virtual_plans = true;
            if let Some(ct) = &plan.count_path {
                add_root(&mut roots, ct, &scopes, visit.scope);
            }
            if let Some(st) = &plan.start_path {
                add_root(&mut roots, st, &scopes, visit.scope);
            }
            if let Some(crate::virtual_repeat::VirtualColumns::Path(cp)) = &plan.columns {
                add_root(&mut roots, cp, &scopes, visit.scope);
            }
            if let Some((_, args)) = &plan.range_handler {
                roots.has_events = true;
                if !STOP_LAZY {
                    for arg in args {
                        if let EventArg::Path(path) = arg {
                            if !path.is_empty() && !is_scoped_path(path, &scopes, visit.scope) {
                                roots.record(path_root(path), true);
                            }
                        }
                    }
                }
            }
            if let Some(sticky) = &plan.sticky_condition {
                if let Some(repeat) = block.repeats.get(plan.repeat_index) {
                    let scope = scopes.len();
                    scopes.push(RootScope {
                        name: &repeat.item_var,
                        block_index: repeat.block_index,
                        parent: visit.scope,
                    });
                    add_condition_roots(&mut roots, sticky, &scopes, Some(scope));
                }
            }
        }
    }

    #[cfg(test)]
    {
        roots.scope_count = scopes.len();
    }
    roots
}

fn add_event_roots(
    roots: &mut TemplateBuildMetadata,
    events: &[EventBinding],
    scopes: &[RootScope<'_>],
    scope: Option<usize>,
) {
    for (_, _, args, _) in events {
        for arg in args {
            if let EventArg::Path(path) = arg {
                if !path.is_empty() && !is_scoped_path(path, scopes, scope) {
                    roots.record(path_root(path), true);
                }
            }
        }
    }
}

fn path_root(path: &str) -> &str {
    match path.find('.') {
        Some(dot) => &path[..dot],
        None => path,
    }
}

fn is_scoped_path(path: &str, scopes: &[RootScope<'_>], scope: Option<usize>) -> bool {
    let root = path_root(path);
    let mut current = scope;
    while let Some(index) = current {
        let Some(frame) = scopes.get(index) else {
            return false;
        };
        if frame.name == root {
            return true;
        }
        current = frame.parent;
    }
    false
}

fn add_root(
    roots: &mut TemplateBuildMetadata,
    path: &str,
    scopes: &[RootScope<'_>],
    scope: Option<usize>,
) {
    if path.is_empty() || is_scoped_path(path, scopes, scope) {
        return;
    }
    roots.record(path_root(path), false);
}

fn add_part_roots(
    roots: &mut TemplateBuildMetadata,
    parts: &[CompiledAttrPart],
    scopes: &[RootScope<'_>],
    scope: Option<usize>,
) {
    for part in parts {
        match part {
            CompiledAttrPart::Dynamic(path) => add_root(roots, path, scopes, scope),
            CompiledAttrPart::Message(msg) => {
                for path in msg.paths() {
                    add_root(roots, path, scopes, scope);
                }
            }
            CompiledAttrPart::Static(_) => {}
        }
    }
}

fn add_condition_roots(
    roots: &mut TemplateBuildMetadata,
    condition: &ConditionExpr,
    scopes: &[RootScope<'_>],
    scope: Option<usize>,
) {
    condition_plan::visit_paths(condition, |path| {
        add_root(roots, path, scopes, scope);
        true
    });
}

fn emit_js_slot(slot: &SlotLocator, out: &mut String) {
    out.push('[');
    let _ = write!(out, "{}", slot.parent_index);
    out.push(',');
    let _ = write!(out, "{}", slot.before_index);
    if slot.order > 0 {
        out.push(',');
        let _ = write!(out, "{}", slot.order);
    }
    out.push(']');
}

fn emit_json_message_use(msg: &MessageUse, out: &mut String) {
    out.push_str("{\"key\":");
    emit_js_string(&msg.key, out);
    out.push_str(",\"args\":[");
    for (i, arg) in msg.args.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        emit_js_string(&arg.name, out);
        out.push_str(",\"value\":{");
        match &arg.value {
            MessageValue::Path(path) => {
                out.push_str("\"Path\":");
                emit_js_string(path, out);
            }
            MessageValue::Text(text) => {
                out.push_str("\"Text\":");
                emit_js_string(text, out);
            }
            MessageValue::Number(num) => {
                out.push_str("\"Number\":");
                emit_js_string(num, out);
            }
        }
        out.push_str("}}");
    }
    let _ = write!(out, "],\"slot\":{}}}", msg.slot);
}

fn emit_js_text_parts(
    parts: &[CompiledAttrPart],
    paths_table: &mut reactive_plan::PathTable,
    out: &mut String,
) {
    out.push('[');
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match part {
            CompiledAttrPart::Static(value) => emit_js_string(value, out),
            CompiledAttrPart::Dynamic(path) => emit_path_ref(path, paths_table, out),
            CompiledAttrPart::Message(msg) => {
                for path in msg.paths() {
                    paths_table.intern(path);
                }
                out.push_str("{\"m\":");
                emit_json_message_use(msg, out);
                out.push('}');
            }
        }
    }
    out.push(']');
}

fn emit_block_reference(index: usize, references: Option<&lazy_templates::Plan>, out: &mut String) {
    match references.map(|plan| &plan.references[index]) {
        Some(lazy_templates::Reference::External(id)) => emit_js_string(id, out),
        Some(lazy_templates::Reference::Inline(index)) => {
            let _ = write!(out, "{index}");
        }
        Some(lazy_templates::Reference::Local(index)) => {
            let _ = write!(out, "-{}", index + 1);
        }
        None => {
            let _ = write!(out, "{index}");
        }
    }
}

/// Parse a lazy region's prefetch trigger, reporting unknown values (cold path on error).
fn lazy_trigger(
    component: &str,
    tag: &crate::html_parser::Tag<'_>,
    source: &TemplateSource<'_>,
) -> Result<u8> {
    let value = tag.attr("lazy");
    crate::lazy::Trigger::parse(value)
        .map(crate::lazy::Trigger::code)
        .ok_or_else(|| invalid_lazy_trigger(component, value.unwrap_or_default(), source))
}

#[cold]
#[inline(never)]
fn invalid_lazy_trigger(
    component: &str,
    value: &str,
    source: &TemplateSource<'_>,
) -> crate::ParserError {
    source.locate_error(
        crate::lazy::invalid_trigger(value)
            .component(component)
            .into(),
    )
}

fn emit_json_template_section(
    meta: &TemplateSectionMeta,
    out: &mut String,
    ctx: SectionEmitCtx<'_>,
) {
    out.push_str("\"h\":");
    emit_js_string(&meta.html, out);
    if !meta.refs.is_empty() {
        out.push_str(",\"rf\":[");
        for (index, (name, target)) in meta.refs.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            out.push('[');
            emit_js_string(name, out);
            let _ = write!(out, ",{target}]");
        }
        out.push(']');
    }
    meta.ssr_layout.emit(out);

    if !meta.i18n_inits.is_empty() {
        out.push_str(",\"il\":[");
        for (i, init) in meta.i18n_inits.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            let _ = write!(out, "{},", init.element_index);
            match &init.target {
                StaticI18nTarget::Text(child_index) => {
                    let _ = write!(out, "{child_index}");
                }
                StaticI18nTarget::Attr(attr_name) => {
                    emit_js_string(attr_name, out);
                }
            }
            out.push(',');
            emit_js_text_parts(&init.parts, ctx.paths, out);
            out.push(']');
        }
        out.push(']');
    }

    if !meta.text_runs.is_empty() {
        out.push_str(",\"tx\":[");
        for (i, (slot, parts, raw)) in meta.text_runs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            emit_js_slot(slot, out);
            out.push(',');
            emit_js_text_parts(parts, ctx.paths, out);
            let successor = meta.ssr_layout.text_successor(i);
            if *raw {
                out.push_str(",1");
            } else if successor != 0 {
                out.push_str(",0");
            }
            if successor != 0 {
                let _ = write!(out, ",{successor}");
            }
            out.push(']');
        }
        out.push(']');
    }

    if !meta.attr_bindings.is_empty() {
        out.push_str(",\"a\":[");
        for (i, binding) in meta.attr_bindings.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            emit_json_attr_binding(binding, ctx.paths, out);
        }
        out.push(']');
    }

    if !meta.attr_groups.is_empty() {
        out.push_str(",\"ag\":[");
        for (i, (element_index, start, count)) in meta.attr_groups.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            let _ = write!(out, "{}", element_index);
            out.push(',');
            let _ = write!(out, "{}", start);
            out.push(',');
            let _ = write!(out, "{}", count);
            out.push(']');
        }
        out.push(']');
    }

    if !meta.conditionals.is_empty() {
        out.push_str(",\"c\":[");
        for (i, ((cond, block_index), slot)) in meta
            .conditionals
            .iter()
            .zip(meta.condition_slots.iter())
            .enumerate()
        {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            condition_plan::emit(cond, ctx.paths, out);
            out.push(',');
            emit_block_reference(*block_index, ctx.references, out);
            out.push(',');
            emit_js_slot(slot, out);
            if let Some(trigger) = meta.lazy_trigger(i) {
                let _ = write!(out, ",{trigger}");
            }
            out.push(']');
        }
        out.push(']');
    }

    if !meta.repeats.is_empty() {
        out.push_str(",\"r\":[");
        for (i, (repeat, slot)) in meta
            .repeats
            .iter()
            .zip(meta.repeat_slots.iter())
            .enumerate()
        {
            if i > 0 {
                out.push(',');
            }
            out.push('[');
            emit_path_ref(&repeat.collection, ctx.paths, out);
            out.push(',');
            emit_js_string(&repeat.item_var, out);
            out.push(',');
            emit_block_reference(repeat.block_index, ctx.references, out);
            out.push(',');
            emit_js_slot(slot, out);
            if let Some(key_path) = &repeat.key_path {
                out.push(',');
                emit_path_ref(key_path, ctx.paths, out);
            }
            out.push(']');
        }
        out.push(']');
    }

    emit_virtual_plans_json(&meta.virtual_plans, ctx.paths, out);

    if !meta.events.is_empty() {
        emit_js_event_groups(&meta.events, &meta.event_targets, out);
    }

    ctx.deps.emit(out);
    if meta.has_form_controls {
        out.push_str(",\"fc\":1");
    }
}

/// Compile a template body into a [`TemplateMeta`] struct.
///
/// Performs a single forward pass over the input bytes to build an intermediate
/// section, then finalizes that section into marker-free client HTML plus
/// locator metadata. During the forward pass:
///
/// - **Multi-byte char boundary check** — ensures we don't split UTF-8 (e.g. emoji).
/// - **`{{{expr}}}`** — triple-brace raw binding → text run metadata.
/// - **`{{expr}}`** — double-brace escaped binding → text run metadata.
/// - **regular start tags** — attrs are compiled into explicit `a[]` metadata plus
///   SSR binding markers that are later stripped from client `h`.
/// - **`<if condition="…">`** — parsed via [`parse_if_block`] → conditional slot.
/// - **`<for each="v in coll">`** — parsed via [`parse_for_block`] → repeat slot.
/// - **`<outlet …>`** — normalized to `<outlet></outlet>`.
/// - **`@event="…"`** (inside a tag) — parsed into grouped `eg[]` entries plus
///   SSR `data-ev="COUNT"` markers that are later replaced by client locators.
/// - **Everything else** — copied verbatim to the intermediate static HTML.
///
#[cfg(test)]
fn compile_to_metadata(
    component: &str,
    input: TemplateSource<'_>,
    root_events: Vec<EventBinding>,
) -> Result<TemplateMeta> {
    compile_to_metadata_with_dom(
        component,
        input,
        RootEvents {
            host: root_events,
            global: Vec::new(),
        },
        false,
    )
}

fn compile_to_metadata_with_dom(
    component: &str,
    input: TemplateSource<'_>,
    root_events: RootEvents,
    is_shadow_root: bool,
) -> Result<TemplateMeta> {
    let mut blocks = CompileBlocks::default();
    let source = input.source;
    let mut root = TemplateSectionMeta::default();
    for (binding, target) in root_events.global {
        root.events.push(binding);
        root.pending_event_targets.push(Some(target));
    }
    compile_section(
        component,
        input,
        &mut blocks,
        SectionCompileContext::default(),
        &mut root,
    )?;
    blocks.resolve(component, source, &mut root)?;
    propagate_form_controls(&mut root, &mut blocks.blocks);
    let has_any_virtual =
        !root.virtual_plans.is_empty() || blocks.blocks.iter().any(|b| !b.virtual_plans.is_empty());
    let root_ctx = InheritedVirtualContext {
        ancestors: Vec::new(),
        is_shadow_root,
    };
    let root_cond_contexts =
        finalize_template_section(component, &mut root, &root_ctx, has_any_virtual)?;
    if has_any_virtual {
        let mut finalized = vec![false; blocks.blocks.len()];
        let mut worklist: Vec<(usize, InheritedVirtualContext)> = root_cond_contexts
            .into_iter()
            .filter_map(|(cond_idx, ctx)| {
                root.conditionals
                    .get(cond_idx)
                    .map(|&(_, block_idx)| (block_idx, ctx))
            })
            .collect();
        while let Some((block_idx, ctx)) = worklist.pop() {
            if block_idx >= blocks.blocks.len() || finalized[block_idx] {
                continue;
            }
            finalized[block_idx] = true;
            let block = &mut blocks.blocks[block_idx];
            let child_conds = finalize_template_section(component, block, &ctx, true)?;
            for (cond_idx, child_ctx) in child_conds {
                if let Some(&(_, child_block_idx)) = block.conditionals.get(cond_idx) {
                    worklist.push((child_block_idx, child_ctx));
                }
            }
        }
        let empty_ctx = InheritedVirtualContext::default();
        for (block_idx, block) in blocks.blocks.iter_mut().enumerate() {
            if !finalized[block_idx] {
                finalize_template_section(component, block, &empty_ctx, false)?;
            }
        }
    } else {
        let empty_ctx = InheritedVirtualContext::default();
        for block in &mut blocks.blocks {
            finalize_template_section(component, block, &empty_ctx, false)?;
        }
    }
    Ok(TemplateMeta {
        root,
        has_named_repeats: blocks.has_named_repeats(),
        blocks: blocks.blocks,
        root_events: root_events.host,
        lazy: blocks.lazy,
    })
}

#[inline]
fn strip_pending_formatting(
    input: &str,
    last_markup_end: usize,
    i: usize,
    preserve_ws: bool,
    out: &mut String,
) {
    if !preserve_ws
        && i > last_markup_end
        && crate::is_formatting_whitespace(&input[last_markup_end..i])
    {
        let len = i - last_markup_end;
        if out.len() >= len {
            out.truncate(out.len() - len);
        }
    }
}

fn compile_section<'a>(
    component: &str,
    source: TemplateSource<'a>,
    blocks: &mut CompileBlocks<'a>,
    context: SectionCompileContext,
    meta: &mut TemplateSectionMeta,
) -> Result<()> {
    let source = if source.trim_boundary_formatting && !context.preserve_whitespace {
        source.with_trimmed_leading_boundary()
    } else {
        source
    };
    let input = source.html();
    meta.html.reserve(input.len());
    meta.initial_namespace = context.initial_namespace;
    meta.initial_preserve_whitespace = context.preserve_whitespace;

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut last_markup_end = 0;
    let mut namespaces = ForeignNamespaceStack::new(context.initial_namespace);
    let mut preserve_ws = PreserveWhitespaceStack::new(context.preserve_whitespace);
    let mut inert_templates = InertTemplateStack::default();
    // Active HTML rawtext/RCDATA element `(tag_name, close_start, close_end)`.
    let mut text_only_close: Option<(&str, usize, usize)> = None;

    while i < len {
        if !input.is_char_boundary(i) {
            meta.html.push(bytes[i] as char);
            i += 1;
            continue;
        }

        if let Some((raw_tag, close_start, close_end)) = text_only_close {
            if i >= close_start {
                meta.html.push_str(&input[close_start..close_end]);
                inert_templates.exit_tag(raw_tag);
                namespaces.exit_tag(raw_tag);
                preserve_ws.exit_tag(raw_tag);
                text_only_close = None;
                i = close_end;
                last_markup_end = i;
                continue;
            }
        }

        let is_inert = inert_templates.active();
        let allow_i18n = text_only_close.is_none_or(|(raw_tag, _, _)| is_rcdata_tag(raw_tag));
        if let Some(next) = compile_text_binding_at(
            component,
            &source,
            i,
            TextBindingMode {
                allow_i18n,
                inert: is_inert,
                element: text_only_close.map(|(raw_tag, _, _)| raw_tag),
            },
            meta,
        )? {
            i = next;
            continue;
        }

        // <if condition="...">...</if> → marker + conditional
        if bytes[i] == b'<' {
            if text_only_close.is_some() {
                meta.html.push('<');
                i += 1;
                continue;
            }
            let remaining = &input[i..];
            if remaining.starts_with("<!--") {
                if let Some(close) = remaining.find("-->") {
                    strip_pending_formatting(
                        input,
                        last_markup_end,
                        i,
                        preserve_ws.active(),
                        &mut meta.html,
                    );
                    i += close + 3;
                    last_markup_end = i;
                    continue;
                }
            }

            if !namespaces.is_html_context() && remaining.starts_with("<![CDATA[") {
                let close = webui_protocol::html_scan::find_cdata_end(remaining.as_bytes(), 9);
                meta.html.push_str(&remaining[..close]);
                i += close;
                last_markup_end = i;
                continue;
            }

            if remaining.starts_with("<!") {
                if let Some(close) = crate::html_parser::find_declaration_close(remaining) {
                    meta.html.push_str(&remaining[..close]);
                    i += close;
                    last_markup_end = i;
                    continue;
                }
            }

            let tag = parse_tag(remaining);
            let opening_tag = tag.as_ref().filter(|tag| !tag.closing);
            let opening_name = opening_tag.map(|tag| tag.name);
            if opening_name == Some("if") {
                if is_inert {
                    return Err(inert_template_directive_error(
                        component,
                        &source,
                        i,
                        opening_tag,
                        remaining,
                    ));
                }
                if let Some(error) = opening_tag.and_then(crate::lazy::if_attribute_error) {
                    return Err(source
                        .slice(i..len)
                        .locate_error(error.component(component).into()));
                }
                let parsed_if =
                    match parse_if_block(component, source.slice(i..len), namespaces.current()) {
                        Ok(v) => v,
                        Err(diag) => return Err(crate::ParserError::Template(diag)),
                    };
                if let Some((cond, body, consumed)) = parsed_if {
                    strip_pending_formatting(
                        input,
                        last_markup_end,
                        i,
                        preserve_ws.active(),
                        &mut meta.html,
                    );
                    let trigger = match opening_tag.filter(|tag| tag.has_attr("lazy")) {
                        Some(tag) => Some(lazy_trigger(component, tag, &source.slice(i..len))?),
                        None => None,
                    };
                    let block_index = blocks.reserve();
                    if trigger.is_some() {
                        blocks.lazy.push(LazyDefinition {
                            block_index,
                            id: crate::lazy::fragment_id(component, blocks.lazy.len()),
                        });
                    }
                    let mut block = TemplateSectionMeta::default();
                    if let Some(if_tag) = opening_tag {
                        extract_if_global_events(component, if_tag, is_inert, &mut block)
                            .map_err(|err| source.slice(i..len).locate_error(err))?;
                    }
                    compile_section(
                        component,
                        body,
                        blocks,
                        SectionCompileContext {
                            initial_namespace: namespaces.current(),
                            preserve_whitespace: preserve_ws.active(),
                        },
                        &mut block,
                    )?;
                    blocks.blocks[block_index] = block;
                    let idx = meta.conditionals.len();
                    if let Some(trigger) = trigger {
                        meta.lazy_conditions.push((idx, trigger));
                    }
                    meta.conditionals.push((cond, block_index));
                    meta.html.push_str(&format!("<!--c:{idx}-->"));
                    i += consumed;
                    last_markup_end = i;
                    continue;
                }
            }

            // <for each="item in collection">...</for> → marker + repeat
            if opening_name == Some("for") {
                if is_inert {
                    return Err(inert_template_for_error(
                        component,
                        &source,
                        i,
                        opening_tag,
                        remaining,
                    ));
                }
                let tag_source = source.slice(i..len);
                if let Some(repeat) =
                    parse_for_block(component, tag_source.clone(), namespaces.current())
                        .map_err(|error| tag_source.locate_error(error))?
                {
                    strip_pending_formatting(
                        input,
                        last_markup_end,
                        i,
                        preserve_ws.active(),
                        &mut meta.html,
                    );
                    let callsite_namespace = namespaces.current();
                    let callsite_preserve_whitespace = preserve_ws.active();
                    let callsite_context = SectionCompileContext {
                        initial_namespace: callsite_namespace,
                        preserve_whitespace: callsite_preserve_whitespace,
                    };
                    let site = blocks.repeat_site(component, &repeat, callsite_context)?;
                    if site.compile_body {
                        let mut block = TemplateSectionMeta::default();
                        compile_section(
                            component,
                            repeat.body,
                            blocks,
                            callsite_context,
                            &mut block,
                        )?;
                        blocks.blocks[site.block_index] = block;
                    }
                    let idx = meta.repeats.len();
                    meta.repeats.push(CompiledRepeat {
                        collection: repeat.collection,
                        item_var: repeat.item_var,
                        block_index: site.block_index,
                        key_path: repeat.key_path,
                        named_id: site.named_id,
                        callsite_namespace,
                        callsite_preserve_whitespace,
                    });
                    if let Some(mut vplan) = repeat.virtual_plan {
                        vplan.repeat_index = idx;
                        meta.virtual_plans.push(vplan);
                    }
                    meta.html.push_str(&format!("<!--r:{idx}-->"));
                    i += repeat.consumed;
                    last_markup_end = i;
                    continue;
                }
            }

            if let Some((open_end, close_start, close_end)) = find_style_element_bounds(input, i) {
                if is_inert {
                    parse_regular_tag(
                        component,
                        &input[i..open_end],
                        meta,
                        RegularTagSite {
                            source: &source,
                            abs_start: source.range.start + i,
                            is_inert: true,
                        },
                    )?;
                }
                strip_pending_formatting(
                    input,
                    last_markup_end,
                    i,
                    preserve_ws.active(),
                    &mut meta.html,
                );
                meta.html.push_str(&input[i..open_end]);
                compile_style_content(
                    component,
                    &source.slice(open_end..close_start),
                    is_inert,
                    meta,
                )?;
                meta.html.push_str(&input[close_start..close_end]);
                i = close_end;
                last_markup_end = i;
                continue;
            }

            // Normalize the complete outlet element so a paired closing tag
            // cannot be mistaken for an ancestor close during finalization.
            if remaining.starts_with("<outlet") {
                if let Some(consumed) =
                    find_element_end_in_namespace(remaining, "outlet", namespaces.current())
                {
                    strip_pending_formatting(
                        input,
                        last_markup_end,
                        i,
                        preserve_ws.active(),
                        &mut meta.html,
                    );
                    meta.html.push_str("<outlet></outlet>");
                    i += consumed;
                    last_markup_end = i;
                    continue;
                }
            }

            // An end tag (`</` + ASCII letter) also ends markup, so the boundary
            // trim below sees any formatting after the last one.
            if let Some(end_tag) = tag.as_ref().filter(|tag| tag.closing) {
                if remaining
                    .as_bytes()
                    .get(2)
                    .is_some_and(u8::is_ascii_alphabetic)
                {
                    strip_pending_formatting(
                        input,
                        last_markup_end,
                        i,
                        preserve_ws.active(),
                        &mut meta.html,
                    );
                    inert_templates.exit_tag(end_tag.name);
                    namespaces.exit_tag(end_tag.name);
                    preserve_ws.exit_tag(end_tag.name);
                    meta.html.push_str(&remaining[..=end_tag.close]);
                    i += end_tag.close + 1;
                    last_markup_end = i;
                    continue;
                }
            }

            validate_opening_tag_namespace(component, &source, i, opening_tag, &namespaces)?;
            let tag_abs_start = source.range.start + i;
            let binding_start = meta.attr_bindings.len();
            if let Some((tag_html, consumed)) = parse_regular_tag(
                component,
                remaining,
                meta,
                RegularTagSite {
                    source: &source,
                    abs_start: tag_abs_start,
                    is_inert,
                },
            )? {
                strip_pending_formatting(
                    input,
                    last_markup_end,
                    i,
                    preserve_ws.active(),
                    &mut meta.html,
                );
                let is_html_ctx = namespaces.is_html_context();
                record_live_form_control(
                    meta,
                    opening_tag,
                    !is_inert && is_html_ctx,
                    !is_inert,
                    binding_start,
                );
                if let Some(tag) = opening_tag {
                    inert_templates.enter_tag(tag, is_html_ctx);
                    preserve_ws.enter_tag(tag);
                    if !tag.self_closing && is_html_ctx && crate::is_html_text_only_tag(tag.name) {
                        let (rel_start, rel_end) =
                            raw_text_element_bounds(remaining, consumed, tag.name);
                        text_only_close = Some((tag.name, i + rel_start, i + rel_end));
                    }
                }
                meta.html.push_str(&tag_html);
                let end = advance_compiled_tag(
                    remaining,
                    consumed,
                    opening_tag,
                    &mut namespaces,
                    &mut meta.html,
                );
                i += end;
                last_markup_end = i;
                continue;
            }
        }

        // @event attributes → replace with a per-element event-count marker
        if text_only_close.is_none() && bytes[i] == b'@' && is_inside_tag(input, i) {
            if let Some((kind, event_name, handler, args, flags, consumed)) =
                parse_event_attr(component, input, i)?
            {
                if is_inert {
                    return Err(inert_template_binding_error_at(InertBindingSite {
                        source: &source,
                        abs_offset: source.range.start + i,
                        component,
                        element: None,
                        snippet: &input[i..i + consumed],
                        kind: "event binding",
                    }));
                }
                meta.events.push((event_name, handler, args, flags));
                meta.pending_event_targets.push(kind.sentinel());
                if kind == EventTargetKind::Local {
                    meta.html.push_str("data-ev=\"1\"");
                }
                i += consumed;
                continue;
            }
        }

        // Copy character
        let ch = &input[i..];
        if let Some(c) = ch.chars().next() {
            meta.html.push(c);
            i += c.len_utf8();
        } else {
            i += 1;
        }
    }

    if source.trim_boundary_formatting
        && !context.preserve_whitespace
        && crate::is_formatting_whitespace(&input[last_markup_end..])
    {
        let trailing = len - last_markup_end;
        meta.html.truncate(meta.html.len() - trailing);
    }
    Ok(())
}

#[inline]
fn is_live_form_control_tag(tag_name: &str) -> bool {
    match tag_name.len() {
        5 => tag_name.eq_ignore_ascii_case("input"),
        6 => tag_name.eq_ignore_ascii_case("select") || tag_name.eq_ignore_ascii_case("option"),
        8 => tag_name.eq_ignore_ascii_case("textarea"),
        _ => false,
    }
}

#[inline]
fn is_form_control_property(name: &str) -> bool {
    match name.len() {
        5 => name.eq_ignore_ascii_case("value"),
        7 => name.eq_ignore_ascii_case("checked"),
        8 => name.eq_ignore_ascii_case("selected"),
        13 => name.eq_ignore_ascii_case("indeterminate"),
        _ => false,
    }
}

#[inline]
fn has_form_control_prop_binding(bindings: &[CompiledAttrBinding]) -> bool {
    bindings.iter().any(|binding| match binding {
        CompiledAttrBinding::NativeStringProp { name, .. }
        | CompiledAttrBinding::NativeBoolProp { name, .. } => is_form_control_property(name),
        CompiledAttrBinding::Complex { name, .. } => is_form_control_property(name),
        CompiledAttrBinding::Simple { .. }
        | CompiledAttrBinding::Boolean { .. }
        | CompiledAttrBinding::Template { .. } => false,
    })
}

#[inline]
fn record_live_form_control(
    meta: &mut TemplateSectionMeta,
    opening_tag: Option<&crate::html_parser::Tag<'_>>,
    live_html: bool,
    live_element: bool,
    binding_start: usize,
) {
    let Some(tag) = opening_tag else {
        return;
    };
    if live_element
        && !meta.has_form_controls
        && ((live_html && is_live_form_control_tag(tag.name))
            || has_form_control_prop_binding(&meta.attr_bindings[binding_start..]))
    {
        meta.has_form_controls = true;
    }
}

fn visit_live_child_blocks(section: &TemplateSectionMeta, mut visit: impl FnMut(usize)) {
    for &(_, idx) in &section.conditionals {
        visit(idx);
    }
    for repeat in &section.repeats {
        visit(repeat.block_index);
    }
}

/// Propagate `has_form_controls` bottom-up across live conditional and repeat
/// edges in O(V + E) time using an explicit worklist, excluding blocks that are
/// only reachable inside inert `<template>` elements.
fn propagate_form_controls(root: &mut TemplateSectionMeta, blocks: &mut [TemplateSectionMeta]) {
    if !blocks.iter().any(|block| block.has_form_controls) {
        return;
    }

    let len = blocks.len();
    let mut live = vec![false; len];
    let mut parents: Vec<Vec<usize>> = vec![Vec::new(); len];
    let mut stack = Vec::with_capacity(len);

    visit_live_child_blocks(root, |child| {
        if child < len {
            parents[child].push(0);
            if !live[child] {
                live[child] = true;
                stack.push(child);
            }
        }
    });

    while let Some(idx) = stack.pop() {
        let parent_id = idx + 1;
        visit_live_child_blocks(&blocks[idx], |child| {
            if child < len {
                parents[child].push(parent_id);
                if !live[child] {
                    live[child] = true;
                    stack.push(child);
                }
            }
        });
    }

    let mut worklist = Vec::new();
    for (idx, block) in blocks.iter_mut().enumerate() {
        if !live[idx] {
            block.has_form_controls = false;
        } else if block.has_form_controls {
            worklist.push(idx);
        }
    }

    while let Some(child) = worklist.pop() {
        for &parent_id in &parents[child] {
            if parent_id == 0 {
                root.has_form_controls = true;
            } else {
                let p = parent_id - 1;
                if !blocks[p].has_form_controls {
                    blocks[p].has_form_controls = true;
                    worklist.push(p);
                }
            }
        }
    }
}

#[inline]
fn is_rcdata_tag(tag_name: &str) -> bool {
    match tag_name.len() {
        5 => tag_name.eq_ignore_ascii_case("title"),
        8 => tag_name.eq_ignore_ascii_case("textarea"),
        _ => false,
    }
}

/// Return `(close_start, close_end)` relative to `remaining` for an HTML
/// rawtext/RCDATA element whose opening tag ends at `content_offset`.
///
/// Per HTML5 §13.2.5.7, `<plaintext>` consumes the remainder of the input
/// through EOF without any closing tag.
#[inline]
fn raw_text_element_bounds(
    remaining: &str,
    content_offset: usize,
    tag_name: &str,
) -> (usize, usize) {
    webui_protocol::html_scan::find_raw_text_close_bounds(
        remaining.as_bytes(),
        content_offset,
        tag_name,
    )
    .unwrap_or((remaining.len(), remaining.len()))
}

#[inline]
fn validate_opening_tag_namespace(
    component: &str,
    source: &TemplateSource<'_>,
    offset: usize,
    opening_tag: Option<&crate::html_parser::Tag<'_>>,
    namespaces: &ForeignNamespaceStack<'_>,
) -> Result<()> {
    let Some(tag) = opening_tag else {
        return Ok(());
    };
    if tag.self_closing && namespaces.is_html_context() && tag.name.eq_ignore_ascii_case("template")
    {
        return Err(self_closing_html_template_error(
            component,
            source,
            offset,
            tag,
            &source.html()[offset..],
        ));
    }
    if namespaces.current().is_dynamic_annotation_xml() {
        if tag.name.eq_ignore_ascii_case("noscript") {
            return Err(dynamic_annotation_xml_noscript(
                component, tag.name, source, offset,
            ));
        }
        if tag.name.eq_ignore_ascii_case("template") {
            return Err(dynamic_annotation_xml_template(
                component, tag.name, source, offset,
            ));
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn self_closing_html_template_error(
    component: &str,
    source: &TemplateSource<'_>,
    offset: usize,
    tag: &crate::html_parser::Tag<'_>,
    remaining: &str,
) -> crate::ParserError {
    source
        .slice(offset..source.html().len())
        .locate_error(
            Diagnostic::error("<template> cannot be self-closing in HTML")
                .code(codes::UNCLOSED_HTML_TAG)
                .component(component)
                .element(tag.name)
                .snippet(&remaining[..=tag.close])
                .help("use a paired <template></template> tag; HTML ignores `/` on non-void elements, so <template /> opens an unclosed inert template that swallows following markup")
                .into(),
        )
}

#[cold]
#[inline(never)]
fn dynamic_annotation_xml_template(
    component: &str,
    tag_name: &str,
    source: &TemplateSource<'_>,
    offset: usize,
) -> crate::ParserError {
    source
        .slice(offset..source.html().len())
        .locate_error(
            Diagnostic::error(
                "<template> cannot appear inside <annotation-xml> with a dynamic encoding binding",
            )
            .code(codes::INERT_TEMPLATE_BINDING)
            .component(component)
            .element(tag_name)
            .snippet(format!("<{tag_name}>"))
            .help(
                "use a static encoding attribute on <annotation-xml> (for example separate <if> branches for encoding=\"text/html\" and non-HTML encodings), or move <template> outside the dynamically encoded <annotation-xml>",
            )
            .into(),
        )
}

#[cold]
#[inline(never)]
fn dynamic_annotation_xml_noscript(
    component: &str,
    tag_name: &str,
    source: &TemplateSource<'_>,
    offset: usize,
) -> crate::ParserError {
    source
        .slice(offset..source.html().len())
        .locate_error(
            Diagnostic::error(
                "<noscript> cannot appear inside <annotation-xml> with a dynamic encoding binding",
            )
            .code(codes::DYNAMIC_ANNOTATION_XML_NOSCRIPT)
            .component(component)
            .element(tag_name)
            .snippet(format!("<{tag_name}>"))
            .help(
                "use a static encoding attribute on <annotation-xml> (for example separate <if> branches for encoding=\"text/html\" and non-HTML encodings), or move <noscript> outside the dynamically encoded <annotation-xml>",
            )
            .into(),
        )
}

fn advance_compiled_tag<'a>(
    remaining: &'a str,
    consumed: usize,
    opening_tag: Option<&crate::html_parser::Tag<'a>>,
    namespaces: &mut ForeignNamespaceStack<'a>,
    html: &mut String,
) -> usize {
    let Some(tag) = opening_tag else {
        return consumed;
    };
    if namespaces.is_html_context() && tag.name.eq_ignore_ascii_case("noscript") {
        // HTML ignores `/` on non-void `<noscript>` start tags, so normalize
        // self-closing syntax before emitting the empty `</noscript>` pair and
        // skipping fallback raw text through `</noscript>` (or EOF).
        if tag.self_closing && html.ends_with(" />") {
            html.truncate(html.len() - 3);
            html.push('>');
        }
        let end = webui_protocol::html_scan::find_raw_text_close(
            remaining.as_bytes(),
            consumed,
            tag.name,
        );
        html.push_str("</");
        html.push_str(tag.name);
        html.push('>');
        return end;
    }
    namespaces.enter_tag(tag);
    consumed
}

struct InertBindingSite<'a> {
    source: &'a TemplateSource<'a>,
    abs_offset: usize,
    component: &'a str,
    element: Option<&'a str>,
    snippet: &'a str,
    kind: &'a str,
}

#[cold]
#[inline(never)]
fn inert_template_binding_error_at(site: InertBindingSite<'_>) -> crate::ParserError {
    let mut diag = Diagnostic::error(format!(
        "{} is not supported inside an inert <template>",
        site.kind
    ))
    .code(codes::INERT_TEMPLATE_BINDING)
    .component(site.component)
    .snippet(site.snippet)
    .at_offset(site.source.source, site.abs_offset)
    .help(
        "nested HTML <template> descendants live in HTMLTemplateElement.content rather than live DOM, so client hydration and reactive updates cannot bind them; remove the nested <template>, use <if>/<for> for dynamic UI, use <template shadowrootmode=\"open\"> at the component root for Shadow DOM or <template w-inline> for a compile-time fragment, or keep nested <template> content static",
    );
    if let Some(tag) = site.element {
        diag = diag.element(tag);
    }
    diag.into()
}

#[cold]
#[inline(never)]
fn inert_template_directive_error(
    component: &str,
    source: &TemplateSource<'_>,
    offset: usize,
    opening_tag: Option<&crate::html_parser::Tag<'_>>,
    remaining: &str,
) -> crate::ParserError {
    let snippet = opening_tag.map_or("<if>", |tag| &remaining[..=tag.close]);
    inert_template_binding_error_at(InertBindingSite {
        source,
        abs_offset: source.range.start + offset,
        component,
        element: Some("if"),
        snippet,
        kind: "<if> directive",
    })
}

#[cold]
#[inline(never)]
fn inert_template_for_error(
    component: &str,
    source: &TemplateSource<'_>,
    offset: usize,
    opening_tag: Option<&crate::html_parser::Tag<'_>>,
    remaining: &str,
) -> crate::ParserError {
    if let Some(tag) = opening_tag {
        match crate::virtual_repeat::parse_virtual_for_attrs(component, tag) {
            Ok(Some(_)) => {
                return source.slice(offset..source.html().len()).locate_error(
                    crate::virtual_repeat::invalid_host_container_error(component, "template")
                        .into(),
                );
            }
            Err(err) => {
                return source.slice(offset..source.html().len()).locate_error(err);
            }
            Ok(None) => {}
        }
    }
    let snippet = opening_tag.map_or("<for>", |tag| &remaining[..=tag.close]);
    inert_template_binding_error_at(InertBindingSite {
        source,
        abs_offset: source.range.start + offset,
        component,
        element: Some("for"),
        snippet,
        kind: "<for> directive",
    })
}

#[derive(Clone, Copy)]
struct TextBindingMode<'a> {
    allow_i18n: bool,
    inert: bool,
    element: Option<&'a str>,
}

fn compile_text_binding_at(
    component: &str,
    source: &TemplateSource<'_>,
    index: usize,
    mode: TextBindingMode<'_>,
    meta: &mut TemplateSectionMeta,
) -> Result<Option<usize>> {
    let input = source.html();
    let bytes = input.as_bytes();

    if index + 4 < bytes.len()
        && bytes[index] == b'{'
        && bytes[index + 1] == b'{'
        && bytes[index + 2] == b'{'
    {
        if let Some(end) = find_brace_end(input, index + 3, 3) {
            if mode.inert {
                return Err(inert_template_binding_error_at(InertBindingSite {
                    source,
                    abs_offset: source.range.start + index,
                    component,
                    element: mode.element,
                    snippet: &input[index..end + 3],
                    kind: if mode.element == Some("style") {
                        "dynamic style binding"
                    } else {
                        "raw HTML binding"
                    },
                }));
            }
            let expr = input[index + 3..end].trim();
            if expr.starts_with('@') {
                return Err(disallowed_i18n_raw_error(component, None, None, expr).into());
            }
            if !crate::is_valid_binding_path(expr) {
                return Err(
                    invalid_compiled_binding_error(component, None, None, expr, true).into(),
                );
            }
            let idx = meta.text_bindings.len();
            meta.text_bindings.push(TextBinding::Path {
                path: expr.to_string(),
                raw: true,
            });
            emit_text_marker(meta, idx);
            return Ok(Some(end + 3));
        }
    }

    if index + 3 < bytes.len() && bytes[index] == b'{' && bytes[index + 1] == b'{' {
        if let Some(end) = crate::i18n::binding_end(input, index + 2) {
            if mode.inert {
                return Err(inert_template_binding_error_at(InertBindingSite {
                    source,
                    abs_offset: source.range.start + index,
                    component,
                    element: mode.element,
                    snippet: &input[index..end + 2],
                    kind: if mode.element == Some("style") {
                        "dynamic style binding"
                    } else {
                        "dynamic text binding"
                    },
                }));
            }
            let expr = input[index + 2..end].trim();
            if expr.starts_with('@') {
                if !mode.allow_i18n {
                    return Err(disallowed_i18n_raw_text_error(
                        component,
                        mode.element.unwrap_or("style"),
                        expr,
                    )
                    .into());
                }
                let msg = crate::i18n::parse_marker(expr)
                    .map_err(|err| enrich_i18n_error(err, component, None))?;
                let idx = meta.text_bindings.len();
                meta.text_bindings.push(TextBinding::Message(msg));
                emit_text_marker(meta, idx);
                return Ok(Some(end + 2));
            }
            if !crate::is_valid_binding_path(expr) {
                return Err(
                    invalid_compiled_binding_error(component, None, None, expr, false).into(),
                );
            }
            let idx = meta.text_bindings.len();
            meta.text_bindings.push(TextBinding::Path {
                path: expr.to_string(),
                raw: false,
            });
            emit_text_marker(meta, idx);
            return Ok(Some(end + 2));
        }
    }

    Ok(None)
}

fn emit_text_marker(meta: &mut TemplateSectionMeta, index: usize) {
    meta.text_marker_offsets.push(meta.html.len());
    meta.html.push_str(TEXT_MARKER_PREFIX);
    let _ = write!(meta.html, "{index}");
    meta.html.push_str(TEXT_MARKER_SUFFIX);
}

fn compile_style_content(
    component: &str,
    source: &TemplateSource<'_>,
    is_inert: bool,
    meta: &mut TemplateSectionMeta,
) -> Result<()> {
    let input = source.html();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut index = 0usize;

    while index < len {
        if index + 1 < len && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            if let Some(close) = input[index + 2..].find("*/") {
                let end = index + 2 + close + 2;
                let comment = &input[index..end];
                if let Some(signal) = comment_policy::parse_css_signal_comment(comment) {
                    if is_inert {
                        return Err(inert_template_binding_error_at(InertBindingSite {
                            source,
                            abs_offset: source.range.start + index,
                            component,
                            element: Some("style"),
                            snippet: comment,
                            kind: "dynamic style binding",
                        }));
                    }
                    let idx = meta.text_bindings.len();
                    meta.text_bindings.push(TextBinding::Path {
                        path: signal.path,
                        raw: false,
                    });
                    emit_text_marker(meta, idx);
                    index = end;
                    continue;
                }
                if comment_policy::is_legal_css_comment(comment) {
                    meta.html.push_str(comment);
                }
                index = end;
                continue;
            }
        }

        if comment_policy::is_css_line_comment_start(input, index) {
            let end = comment_policy::find_css_line_comment_end(input, index + 2);
            let comment = &input[index..end];
            if comment_policy::is_legal_css_comment(comment) {
                meta.html.push_str(comment);
            }
            index = end;
            continue;
        }

        if let Some(next) = compile_text_binding_at(
            component,
            source,
            index,
            TextBindingMode {
                allow_i18n: false,
                inert: is_inert,
                element: Some("style"),
            },
            meta,
        )? {
            index = next;
            continue;
        }

        let Some(ch) = input[index..].chars().next() else {
            break;
        };
        meta.html.push(ch);
        index += ch.len_utf8();
    }
    Ok(())
}

fn find_style_element_bounds(input: &str, index: usize) -> Option<(usize, usize, usize)> {
    let (content_start, close_start, close_end) = style_element_bounds(&input[index..])?;
    Some((
        index + content_start,
        index + close_start,
        index + close_end,
    ))
}

#[derive(Clone)]
enum FragmentNode {
    Element(FragmentElement),
    Text(String),
    TextMarker(usize),
    Comment(String),
}

#[derive(Clone)]
struct FragmentElement {
    tag_name: String,
    attrs: Vec<FragmentAttr>,
    children: Vec<FragmentNode>,
    self_closing: bool,
    child_namespace: MarkupNamespace,
}

#[derive(Clone)]
struct FragmentAttr {
    name: String,
    value: Option<String>,
}

fn finalize_template_section(
    component: &str,
    meta: &mut TemplateSectionMeta,
    inherited_virtual: &InheritedVirtualContext,
    capture_cond_contexts: bool,
) -> Result<Vec<(usize, InheritedVirtualContext)>> {
    let raw_html = std::mem::take(&mut meta.html);
    let text_marker_offsets = std::mem::take(&mut meta.text_marker_offsets);
    let mut nodes = parse_fragment_nodes_in_namespace(
        &raw_html,
        &text_marker_offsets,
        meta.initial_namespace,
        &meta.attr_bindings,
        &meta.static_i18n_attrs,
    );
    insert_implied_table_containers(&mut nodes);
    let cond_contexts = finalize_virtual_plans(
        component,
        (&nodes, meta.initial_namespace),
        &mut meta.virtual_plans,
        inherited_virtual,
        capture_cond_contexts,
    )?;
    if raw_html.contains("w-ref") {
        let mut pending: Vec<(&FragmentNode, MarkupNamespace)> = nodes
            .iter()
            .rev()
            .map(|node| (node, meta.initial_namespace))
            .collect();
        let mut index = 0usize;
        while let Some((node, ns)) = pending.pop() {
            let FragmentNode::Element(element) = node else {
                continue;
            };
            index += 1;
            for attr in &element.attrs {
                if attr.name == "w-ref" {
                    if let Some(name) = attr
                        .value
                        .as_deref()
                        .and_then(|value| value.strip_prefix('{'))
                        .and_then(|value| value.strip_suffix('}'))
                        .filter(|name| !name.is_empty())
                    {
                        meta.refs.push((name.to_owned(), index));
                    }
                }
            }
            let is_inert_html_template =
                ns.is_html_context() && element.tag_name.eq_ignore_ascii_case("template");
            if !is_inert_html_template {
                pending.extend(
                    element
                        .children
                        .iter()
                        .rev()
                        .map(|child| (child, element.child_namespace)),
                );
            }
        }
    }
    let text_bindings = std::mem::take(&mut meta.text_bindings);
    let static_i18n_attrs = std::mem::take(&mut meta.static_i18n_attrs);
    let mut finalized_html = String::with_capacity(raw_html.len());
    let mut text_runs = Vec::new();
    let mut i18n_inits = Vec::new();
    let mut attr_groups = Vec::new();
    let mut condition_slots = vec![None; meta.conditionals.len()];
    let mut repeat_slots = vec![None; meta.repeats.len()];
    let mut event_targets = std::mem::take(&mut meta.pending_event_targets);
    event_targets.resize(meta.events.len(), None);
    let mut event_cursor = 0usize;

    let mut element_cursor = 0usize;
    let mut ssr_layout = SsrLayout::new();
    process_fragment_children(
        &nodes,
        0,
        FragmentTextMode {
            namespace: meta.initial_namespace,
            ignore_initial_lf: false,
            preserve_whitespace: meta.initial_preserve_whitespace,
        },
        &text_bindings,
        &static_i18n_attrs,
        &mut finalized_html,
        &mut text_runs,
        &mut i18n_inits,
        &mut attr_groups,
        &mut condition_slots,
        &mut repeat_slots,
        &mut event_targets,
        &mut event_cursor,
        &mut element_cursor,
        &mut ssr_layout,
    );
    debug_assert!(event_targets.iter().all(Option::is_some));

    meta.html = finalized_html;
    meta.text_runs = text_runs;
    meta.i18n_inits = i18n_inits;
    meta.attr_groups = attr_groups;
    meta.condition_slots = condition_slots.into_iter().flatten().collect();
    meta.repeat_slots = repeat_slots.into_iter().flatten().collect();
    meta.event_targets = event_targets.into_iter().flatten().collect();
    meta.ssr_layout = ssr_layout;
    meta.blueprint_dom =
        blueprint_plan::BlueprintDom::capture(&nodes, meta.initial_namespace).map(Box::new);
    Ok(cond_contexts)
}

/// Returns true when HTML5 parsing removes this leading text node completely
/// (a lone initial line break immediately after `<pre>`, `<textarea>`, or `<listing>`).
///
/// Numeric CR (`&#13;`) decodes after HTML5 source-newline preprocessing and
/// therefore stays a real Text node rather than an ignored initial LF.
#[inline]
fn is_ignored_initial_lf(text: &str, text_mode: FragmentTextMode, index: usize) -> bool {
    if index != 0 || !text_mode.ignore_initial_lf {
        return false;
    }
    if matches!(text, "\n" | "\r\n" | "\r") {
        return true;
    }
    text.contains('&') && html_escape::decode_html_entities(text).as_ref() == "\n"
}

/// Returns true when HTML5 parsing would strip the first character of `text` if
/// it became the very first serialized bytes after `<pre>`, `<textarea>`, or `<listing>`.
#[inline]
fn starts_with_html5_initial_lf(text: &str) -> bool {
    if text.starts_with(['\n', '\r']) {
        return true;
    }
    text.starts_with('&') && html_escape::decode_html_entities(text).starts_with('\n')
}

#[allow(clippy::too_many_arguments)]
fn process_fragment_children(
    nodes: &[FragmentNode],
    parent_index: usize,
    text_mode: FragmentTextMode,
    text_bindings: &[TextBinding],
    static_i18n_attrs: &[(String, Vec<CompiledAttrPart>)],
    out: &mut String,
    text_runs: &mut Vec<(SlotLocator, Vec<CompiledAttrPart>, bool)>,
    i18n_inits: &mut Vec<StaticI18nInit>,
    attr_groups: &mut Vec<(usize, usize, usize)>,
    condition_slots: &mut [Option<SlotLocator>],
    repeat_slots: &mut [Option<SlotLocator>],
    event_targets: &mut [Option<isize>],
    event_cursor: &mut usize,
    element_cursor: &mut usize,
    ssr_layout: &mut SsrLayout,
) {
    let mut child_index = 0usize;
    let mut index = 0usize;
    // Browser HTML parsing merges adjacent emitted text into a single Text node.
    // Track that here so marker-free locator paths match the real client DOM.
    let mut previous_emitted_text = false;
    // True when a stripped `<if>`/`<for>` directive marker appeared after the
    // most recent emitted static text node. Any subsequent static text run is
    // routed to `text_runs` so browser parsing does not merge the two runs across
    // the stripped directive boundary.
    let mut directive_since_last_text = false;
    // True once any bytes have been written to `out` for this parent's children.
    // Used to protect a newline that becomes newly leading in `meta.h` after
    // stripped directives inside HTML `<pre>`/`<textarea>`/`<listing>`.
    let mut emitted_any_html = false;
    let mut slot_orders = std::collections::BTreeMap::<usize, usize>::new();
    let mut ssr_children = SsrChildren::default();

    while index < nodes.len() {
        if let Some(run) = collect_text_run(&nodes[index..], text_bindings) {
            let adjacent_to_raw = !run.has_reactive
                && ((index > 0 && is_raw_text_marker(&nodes[index - 1], text_bindings))
                    || (index + run.consumed < nodes.len()
                        && is_raw_text_marker(&nodes[index + run.consumed], text_bindings)));
            let is_static_localized = !run.has_reactive && run.has_message;
            let static_text = if run.has_reactive || adjacent_to_raw || is_static_localized {
                String::new()
            } else {
                collect_static_text(&run.parts)
            };
            let should_emit_static = !run.has_reactive
                && !adjacent_to_raw
                && !is_static_localized
                && !static_text.is_empty()
                && (text_mode.preserve_whitespace
                    || !crate::is_formatting_whitespace(&static_text));
            let split_plain_static =
                should_emit_static && previous_emitted_text && directive_since_last_text;
            let split_static_localized =
                is_static_localized && previous_emitted_text && directive_since_last_text;
            if run.has_reactive || adjacent_to_raw || split_plain_static {
                // Decode HTML entities in static parts so that runtime
                // textContent assignment renders decoded characters
                // (e.g. `&gt;` → `>`).  Static-only text runs are
                // baked into `meta.h` and parsed via innerHTML which
                // handles entity decoding natively.
                let decoded_parts =
                    decode_text_parts(run.parts, text_mode.ignore_initial_lf && index == 0);
                let order = slot_orders.get(&child_index).copied().unwrap_or(0);
                slot_orders.insert(child_index, order + 1);
                text_runs.push((
                    SlotLocator {
                        parent_index,
                        before_index: child_index,
                        order,
                    },
                    decoded_parts,
                    run.is_raw,
                ));
                ssr_children.text(ssr_layout, text_runs.len() - 1);
            } else if is_static_localized {
                let mut decoded_parts =
                    decode_text_parts(run.parts, text_mode.ignore_initial_lf && index == 0);
                decoded_parts
                    .retain(|part| !matches!(part, CompiledAttrPart::Static(s) if s.is_empty()));
                if split_static_localized {
                    out.push_str("<!---->");
                } else {
                    out.push_str("&#x200b;");
                }
                emitted_any_html = true;
                i18n_inits.push(StaticI18nInit {
                    element_index: parent_index,
                    target: StaticI18nTarget::Text(child_index),
                    parts: decoded_parts,
                });
                child_index += 1;
                ssr_children.node(ssr_layout, 3);
                previous_emitted_text = true;
                directive_since_last_text = false;
            } else if should_emit_static {
                if text_mode.ignore_initial_lf
                    && !emitted_any_html
                    && index > 0
                    && starts_with_html5_initial_lf(&static_text)
                {
                    out.push('\n');
                }
                out.push_str(&static_text);
                emitted_any_html = true;
                if !is_ignored_initial_lf(&static_text, text_mode, index) && !previous_emitted_text
                {
                    child_index += 1;
                    ssr_children.node(ssr_layout, 3);
                    previous_emitted_text = true;
                    directive_since_last_text = false;
                }
            }
            index += run.consumed;
            continue;
        }

        match &nodes[index] {
            FragmentNode::TextMarker(_) => {}
            FragmentNode::Comment(data) => {
                if let Some(idx) = parse_marker_index(data, "c:") {
                    if let Some(slot) = condition_slots.get_mut(idx) {
                        ssr_children.dynamic();
                        let order = slot_orders.get(&child_index).copied().unwrap_or(0);
                        slot_orders.insert(child_index, order + 1);
                        *slot = Some(SlotLocator {
                            parent_index,
                            before_index: child_index,
                            order,
                        });
                        directive_since_last_text = true;
                    }
                } else if let Some(idx) = parse_marker_index(data, "r:") {
                    if let Some(slot) = repeat_slots.get_mut(idx) {
                        ssr_children.dynamic();
                        let order = slot_orders.get(&child_index).copied().unwrap_or(0);
                        slot_orders.insert(child_index, order + 1);
                        *slot = Some(SlotLocator {
                            parent_index,
                            before_index: child_index,
                            order,
                        });
                        directive_since_last_text = true;
                    }
                } else {
                    out.push_str("<!--");
                    out.push_str(data);
                    out.push_str("-->");
                    emitted_any_html = true;
                    child_index += 1;
                    ssr_children.node(ssr_layout, 8);
                    previous_emitted_text = false;
                    directive_since_last_text = false;
                }
            }
            FragmentNode::Text(text) => {
                if !text.is_empty()
                    && (text_mode.preserve_whitespace || !crate::is_formatting_whitespace(text))
                {
                    if text_mode.ignore_initial_lf
                        && !emitted_any_html
                        && index > 0
                        && starts_with_html5_initial_lf(text)
                    {
                        out.push('\n');
                    }
                    out.push_str(text);
                    emitted_any_html = true;
                    if !is_ignored_initial_lf(text, text_mode, index) && !previous_emitted_text {
                        child_index += 1;
                        ssr_children.node(ssr_layout, 3);
                        previous_emitted_text = true;
                        directive_since_last_text = false;
                    }
                }
            }
            FragmentNode::Element(element) => {
                *element_cursor += 1;
                let element_index = *element_cursor;
                ssr_children.node(ssr_layout, 1);
                ssr_layout.push_element(parent_index, &element.tag_name);
                serialize_fragment_element(
                    element,
                    element_index,
                    text_mode,
                    text_bindings,
                    static_i18n_attrs,
                    out,
                    text_runs,
                    i18n_inits,
                    attr_groups,
                    condition_slots,
                    repeat_slots,
                    event_targets,
                    event_cursor,
                    element_cursor,
                    ssr_layout,
                );
                emitted_any_html = true;
                child_index += 1;
                previous_emitted_text = false;
                directive_since_last_text = false;
            }
        }

        index += 1;
    }
    ssr_layout.finish_children(parent_index, &ssr_children, text_runs.len());
}

fn decode_text_parts(
    mut parts: Vec<CompiledAttrPart>,
    ignore_initial_lf: bool,
) -> Vec<CompiledAttrPart> {
    for part in &mut parts {
        if let CompiledAttrPart::Static(text) = part {
            normalize_text_newlines(text);
            if let Cow::Owned(decoded) = html_escape::decode_html_entities(text.as_str()) {
                *text = decoded;
            }
        }
    }
    // HTML parsing ignores the first LF after pre/textarea/listing. Client
    // binding assignment bypasses HTML parsing, so mirror it in static parts.
    if ignore_initial_lf {
        if let Some(CompiledAttrPart::Static(text)) = parts.first_mut() {
            if text.starts_with('\n') {
                text.remove(0);
            }
        }
    }
    parts
}

fn normalize_text_newlines(text: &mut String) {
    let Some(mut carriage_return) = text.find('\r') else {
        return;
    };
    let first_is_crlf = text[carriage_return..].starts_with("\r\n");
    let mut normalized = String::with_capacity(text.len() - usize::from(first_is_crlf));
    let mut remaining = text.as_str();
    loop {
        normalized.push_str(&remaining[..carriage_return]);
        normalized.push('\n');
        remaining = &remaining[carriage_return + 1..];
        if let Some(after_lf) = remaining.strip_prefix('\n') {
            remaining = after_lf;
        }
        let Some(next) = remaining.find('\r') else {
            break;
        };
        carriage_return = next;
    }
    normalized.push_str(remaining);
    *text = normalized;
}

#[allow(clippy::too_many_arguments)]
fn serialize_fragment_element(
    element: &FragmentElement,
    element_index: usize,
    parent_text_mode: FragmentTextMode,
    text_bindings: &[TextBinding],
    static_i18n_attrs: &[(String, Vec<CompiledAttrPart>)],
    out: &mut String,
    text_runs: &mut Vec<(SlotLocator, Vec<CompiledAttrPart>, bool)>,
    i18n_inits: &mut Vec<StaticI18nInit>,
    attr_groups: &mut Vec<(usize, usize, usize)>,
    condition_slots: &mut [Option<SlotLocator>],
    repeat_slots: &mut [Option<SlotLocator>],
    event_targets: &mut [Option<isize>],
    event_cursor: &mut usize,
    element_cursor: &mut usize,
    ssr_layout: &mut SsrLayout,
) {
    out.push('<');
    out.push_str(&element.tag_name);

    for attr in &element.attrs {
        if attr.name == "w-ref" {
            continue;
        }
        if let Some((start, count)) = parse_attr_group_marker(&attr.name) {
            attr_groups.push((element_index, start, count));
            continue;
        }
        if let Some(entries) = parse_static_i18n_attr_marker(&attr.name)
            .and_then(|(start, count)| static_i18n_attrs.get(start..start.checked_add(count)?))
        {
            for (attr_name, parts) in entries {
                i18n_inits.push(StaticI18nInit {
                    element_index,
                    target: StaticI18nTarget::Attr(attr_name.clone()),
                    parts: parts.clone(),
                });
            }
            continue;
        }

        if attr.name == "data-ev" {
            if let Some(count) = attr.value.as_deref().and_then(parse_event_marker_count) {
                let target = isize::try_from(element_index).unwrap_or(0);
                let mut assigned = 0usize;
                while assigned < count && *event_cursor < event_targets.len() {
                    if event_targets[*event_cursor].is_none() {
                        event_targets[*event_cursor] = Some(target);
                        assigned += 1;
                    }
                    *event_cursor += 1;
                }
            }
            continue;
        }

        out.push(' ');
        out.push_str(&attr.name);
        if let Some(value) = &attr.value {
            out.push_str("=\"");
            emit_html_attr_value(value, out);
            out.push('"');
        }
    }

    if element.self_closing {
        out.push_str(" />");
        return;
    }

    out.push('>');
    // HTML-namespace `<template>` content is parked in `HTMLTemplateElement.content`,
    // so the browser never walks it as light DOM and neither runtime numbers it.
    // Foreign-namespace `<template>` (e.g. inside `<svg>`/`<math>`) is an ordinary
    // foreign element whose children remain live DOM `childNodes` per HTML5 §13.2.6.5.
    let is_inert_template = parent_text_mode.namespace.is_html_context()
        && element.tag_name.eq_ignore_ascii_case("template");
    let mut interior = *element_cursor;
    let counter = if is_inert_template {
        &mut interior
    } else {
        &mut *element_cursor
    };
    let mut inert_layout = SsrLayout::default();
    let layout = if is_inert_template {
        &mut inert_layout
    } else {
        ssr_layout
    };
    let mut inert_text_runs = Vec::new();
    let child_text_runs = if is_inert_template {
        &mut inert_text_runs
    } else {
        text_runs
    };
    let mut inert_i18n = Vec::new();
    let child_i18n_inits = if is_inert_template {
        &mut inert_i18n
    } else {
        i18n_inits
    };
    let mut inert_attr_groups = Vec::new();
    let child_attr_groups = if is_inert_template {
        &mut inert_attr_groups
    } else {
        attr_groups
    };
    let mut inert_event_cursor = 0usize;
    let (child_cond_slots, child_repeat_slots, child_event_targets, child_event_cursor) =
        if is_inert_template {
            (
                &mut [][..],
                &mut [][..],
                &mut [][..],
                &mut inert_event_cursor,
            )
        } else {
            (condition_slots, repeat_slots, event_targets, event_cursor)
        };
    let child_namespace = element.child_namespace;
    let is_shadow_template = is_inert_template
        && element
            .attrs
            .iter()
            .any(|attr| attr.name.eq_ignore_ascii_case("shadowrootmode"));
    let child_text_mode = FragmentTextMode {
        namespace: child_namespace,
        ignore_initial_lf: parent_text_mode.namespace.is_html_context()
            && crate::ignores_initial_lf_tag(&element.tag_name),
        preserve_whitespace: parent_text_mode.preserve_whitespace
            || (crate::preserves_whitespace_tag(&element.tag_name) && !is_shadow_template),
    };
    process_fragment_children(
        &element.children,
        element_index,
        child_text_mode,
        text_bindings,
        static_i18n_attrs,
        out,
        child_text_runs,
        child_i18n_inits,
        child_attr_groups,
        child_cond_slots,
        child_repeat_slots,
        child_event_targets,
        child_event_cursor,
        counter,
        layout,
    );
    // HTML5 `<plaintext>` consumes the remainder of the document without a
    // closing tag; any authored `</plaintext>` bytes are already in `children`.
    if !(parent_text_mode.namespace.is_html_context()
        && element.tag_name.eq_ignore_ascii_case("plaintext"))
    {
        out.push_str("</");
        out.push_str(&element.tag_name);
        out.push('>');
    }
}

struct CollectedTextRun {
    parts: Vec<CompiledAttrPart>,
    consumed: usize,
    has_reactive: bool,
    has_message: bool,
    is_raw: bool,
}

fn collect_text_run(
    nodes: &[FragmentNode],
    text_bindings: &[TextBinding],
) -> Option<CollectedTextRun> {
    let mut parts = Vec::new();
    let mut consumed = 0usize;
    let mut has_reactive = false;
    let mut has_message = false;
    let mut is_raw = false;

    for node in nodes {
        match node {
            FragmentNode::Text(text) => {
                if !text.is_empty() {
                    parts.push(CompiledAttrPart::Static(text.clone()));
                }
                consumed += 1;
            }
            FragmentNode::Comment(_) => break,
            FragmentNode::TextMarker(index) => match text_bindings.get(*index) {
                Some(TextBinding::Path { path, raw }) => {
                    if *raw && consumed != 0 {
                        break;
                    }
                    parts.push(CompiledAttrPart::Dynamic(path.clone()));
                    has_reactive = true;
                    if *raw {
                        is_raw = true;
                        consumed += 1;
                        break;
                    }
                    consumed += 1;
                }
                Some(TextBinding::Message(msg)) => {
                    if !msg.is_static() {
                        has_reactive = true;
                    }
                    has_message = true;
                    parts.push(CompiledAttrPart::Message(msg.clone()));
                    consumed += 1;
                }
                None => break,
            },
            FragmentNode::Element(_) => break,
        }
    }

    if consumed == 0 {
        return None;
    }

    Some(CollectedTextRun {
        parts,
        consumed,
        has_reactive,
        has_message,
        is_raw,
    })
}

fn is_raw_text_marker(node: &FragmentNode, text_bindings: &[TextBinding]) -> bool {
    let FragmentNode::TextMarker(index) = node else {
        return false;
    };
    matches!(
        text_bindings.get(*index),
        Some(TextBinding::Path { raw: true, .. })
    )
}

fn parse_static_i18n_attr_marker(name: &str) -> Option<(usize, usize)> {
    let rest = name.strip_prefix("data-w-il-")?;
    if let Some((start, count)) = rest.split_once('-') {
        let start = start.parse::<usize>().ok()?;
        let count = count.parse::<usize>().ok()?;
        return Some((start, count));
    }
    rest.parse::<usize>().ok().map(|index| (index, 1))
}

fn collect_static_text(parts: &[CompiledAttrPart]) -> String {
    let mut text = String::new();
    for part in parts {
        if let CompiledAttrPart::Static(value) = part {
            text.push_str(value);
        }
    }
    text
}

fn parse_marker_index(data: &str, prefix: &str) -> Option<usize> {
    data.strip_prefix(prefix)?.parse().ok()
}

fn parse_attr_group_marker(name: &str) -> Option<(usize, usize)> {
    if let Some(start) = name.strip_prefix("data-w-b-") {
        return start.parse::<usize>().ok().map(|index| (index, 1));
    }

    let rest = name.strip_prefix("data-w-c-")?;
    let mut parts = rest.split('-');
    let start = parts.next()?.parse::<usize>().ok()?;
    let count = parts.next()?.parse::<usize>().ok()?;
    Some((start, count))
}

fn parse_event_marker_count(value: &str) -> Option<usize> {
    let count = value.parse::<usize>().ok()?;
    (count > 0).then_some(count)
}

fn emit_html_attr_value(value: &str, out: &mut String) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

/// Insert the containers the HTML parser implies around bare table children.
///
/// Compiled locators are pre-order element indices, and the browser resolves
/// them against its own parse of `h`. Bare `<col>` and `<tr>` elements written
/// directly inside `<table>` gain implied `<colgroup>` and `<tbody>` parents,
/// which insert elements the compiler must count. Comments and whitespace
/// after the first item remain in that implied parent in the browser.
///
/// This pass is intentionally limited to the table containers browsers insert
/// for otherwise valid table markup. Other HTML recovery rules can also change
/// hierarchy or element count, so templates must still use browser-valid
/// nesting.
///
/// Iterative, and addressed by path so the borrow checker can see that only one
/// child list is held at a time.  This runs once per component at build time.
fn insert_implied_table_containers(nodes: &mut Vec<FragmentNode>) {
    let mut stack: Vec<Vec<usize>> = vec![Vec::new()];

    while let Some(path) = stack.pop() {
        let Some(list) = child_list_at(nodes, &path) else {
            continue;
        };

        for index in 0..list.len() {
            if let Some(FragmentNode::Element(element)) = list.get_mut(index) {
                if element.tag_name.eq_ignore_ascii_case("table") {
                    wrap_table_run(element, "col", "colgroup", false);
                    wrap_table_run(element, "tr", "tbody", true);
                }
            }
        }

        // Re-resolve: wrapping rows above changes this level's length.
        let Some(list) = child_list_at(nodes, &path) else {
            continue;
        };
        for index in 0..list.len() {
            if matches!(list.get(index), Some(FragmentNode::Element(_))) {
                let mut child = path.clone();
                child.push(index);
                stack.push(child);
            }
        }
    }
}

/// Resolve the child list an element path points at.
fn child_list_at<'a>(
    roots: &'a mut Vec<FragmentNode>,
    path: &[usize],
) -> Option<&'a mut Vec<FragmentNode>> {
    let mut list = roots;
    for &index in path {
        match list.get_mut(index) {
            Some(FragmentNode::Element(element)) => list = &mut element.children,
            _ => return None,
        }
    }
    Some(list)
}

/// Group each run of direct table children into its browser-implied parent.
fn wrap_table_run(
    table: &mut FragmentElement,
    item_tag: &str,
    parent_tag: &str,
    include_structural_markers: bool,
) {
    if !table
        .children
        .iter()
        .any(|node| is_direct_element_named(node, item_tag))
    {
        return;
    }

    let mut rewritten = Vec::with_capacity(table.children.len());
    let mut run: Vec<FragmentNode> = Vec::new();

    for node in std::mem::take(&mut table.children) {
        if is_direct_element_named(&node, item_tag) {
            run.push(node);
            continue;
        }
        if !run.is_empty() && is_table_run_trivia(&node, include_structural_markers) {
            run.push(node);
            continue;
        }
        flush_table_run(&mut run, &mut rewritten, parent_tag);
        rewritten.push(node);
    }
    flush_table_run(&mut run, &mut rewritten, parent_tag);

    table.children = rewritten;
}

fn flush_table_run(run: &mut Vec<FragmentNode>, out: &mut Vec<FragmentNode>, parent_tag: &str) {
    if run.is_empty() {
        return;
    }
    out.push(FragmentNode::Element(FragmentElement {
        tag_name: parent_tag.to_string(),
        attrs: Vec::new(),
        children: std::mem::take(run),
        self_closing: false,
        child_namespace: MarkupNamespace::Html,
    }));
}

fn is_direct_element_named(node: &FragmentNode, tag_name: &str) -> bool {
    matches!(node, FragmentNode::Element(element) if element.tag_name.eq_ignore_ascii_case(tag_name))
}

fn is_table_run_trivia(node: &FragmentNode, include_structural_markers: bool) -> bool {
    matches!(node, FragmentNode::Comment(data) if include_structural_markers
        || (parse_marker_index(data, "c:").is_none() && parse_marker_index(data, "r:").is_none()))
        || matches!(node, FragmentNode::Text(text) if text.bytes().all(
            |byte| matches!(byte, b'\t' | b'\n' | 0x0C | b'\r' | b' ')
        ))
}

#[cfg(test)]
fn parse_fragment_nodes(input: &str, text_marker_offsets: &[usize]) -> Vec<FragmentNode> {
    parse_fragment_nodes_in_namespace(input, text_marker_offsets, MarkupNamespace::Html, &[], &[])
}

fn binding_attr_name(binding: &CompiledAttrBinding) -> &str {
    match binding {
        CompiledAttrBinding::Simple { name, .. }
        | CompiledAttrBinding::Complex { name, .. }
        | CompiledAttrBinding::Boolean { name, .. }
        | CompiledAttrBinding::Template { name, .. } => name.as_str(),
        CompiledAttrBinding::NativeStringProp { name, .. }
        | CompiledAttrBinding::NativeBoolProp { name, .. } => name,
    }
}

fn element_has_dynamic_encoding_attr(
    element: &FragmentElement,
    attr_bindings: &[CompiledAttrBinding],
    static_i18n_attrs: &[(String, Vec<CompiledAttrPart>)],
) -> bool {
    for attr in &element.attrs {
        if let Some((start, count)) = parse_attr_group_marker(&attr.name) {
            if let Some(slice) = start
                .checked_add(count)
                .and_then(|end| attr_bindings.get(start..end))
            {
                if slice
                    .iter()
                    .any(|binding| binding_attr_name(binding).eq_ignore_ascii_case("encoding"))
                {
                    return true;
                }
            }
        } else if let Some((start, count)) = parse_static_i18n_attr_marker(&attr.name) {
            if let Some(slice) = start
                .checked_add(count)
                .and_then(|end| static_i18n_attrs.get(start..end))
            {
                if slice
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("encoding"))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn fragment_child_namespace(
    parent: MarkupNamespace,
    element: &FragmentElement,
    attr_bindings: &[CompiledAttrBinding],
    static_i18n_attrs: &[(String, Vec<CompiledAttrPart>)],
) -> MarkupNamespace {
    child_namespace_for_tag(parent, &element.tag_name, || {
        if element_has_dynamic_encoding_attr(element, attr_bindings, static_i18n_attrs) {
            AnnotationEncoding::Dynamic
        } else {
            classify_annotation_encoding(
                element
                    .attrs
                    .iter()
                    .map(|attr| (attr.name.as_str(), attr.value.as_deref())),
            )
        }
    })
}

fn parse_fragment_nodes_in_namespace(
    input: &str,
    text_marker_offsets: &[usize],
    initial_namespace: MarkupNamespace,
    attr_bindings: &[CompiledAttrBinding],
    static_i18n_attrs: &[(String, Vec<CompiledAttrPart>)],
) -> Vec<FragmentNode> {
    let mut roots = Vec::new();
    let mut stack: Vec<FragmentElement> = Vec::new();
    let mut namespaces: Vec<MarkupNamespace> = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut index = 0usize;

    while index < len {
        let remaining = &input[index..];
        if let Some((marker_index, marker_end)) =
            find_text_marker_comment(input, index, 0, text_marker_offsets)
        {
            push_fragment_node(
                &mut roots,
                &mut stack,
                FragmentNode::TextMarker(marker_index),
            );
            index = marker_end;
            continue;
        }

        if remaining.starts_with("<!--") {
            if let Some(close) = remaining.find("-->") {
                push_fragment_node(
                    &mut roots,
                    &mut stack,
                    FragmentNode::Comment(remaining[4..close].to_string()),
                );
                index += close + 3;
                continue;
            }
        }

        let current_namespace = namespaces.last().copied().unwrap_or(initial_namespace);
        if !current_namespace.is_html_context() && remaining.starts_with("<![CDATA[") {
            let close = webui_protocol::html_scan::find_cdata_end(remaining.as_bytes(), 9);
            push_fragment_node(
                &mut roots,
                &mut stack,
                FragmentNode::Text(remaining[..close].to_string()),
            );
            index += close;
            continue;
        }

        if remaining.starts_with("<!") {
            if let Some(close) = crate::html_parser::find_declaration_close(remaining) {
                push_fragment_node(
                    &mut roots,
                    &mut stack,
                    FragmentNode::Text(remaining[..close].to_string()),
                );
                index += close;
                continue;
            }
        }

        if remaining.starts_with("</") {
            if let Some(close) = find_tag_close(remaining) {
                if let Some(element) = stack.pop() {
                    namespaces.pop();
                    push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
                }
                index += close + 1;
                continue;
            }
        }

        if remaining.starts_with('<') {
            if let Some((mut element, consumed)) =
                parse_fragment_start_tag(remaining, current_namespace.is_html_context())
            {
                let child_namespace = fragment_child_namespace(
                    current_namespace,
                    &element,
                    attr_bindings,
                    static_i18n_attrs,
                );
                element.child_namespace = child_namespace;
                if current_namespace.is_html_context()
                    && element.tag_name.eq_ignore_ascii_case("noscript")
                {
                    // Compiled client templates omit HTML-namespace `<noscript>` bodies and
                    // keep an empty element placeholder: SSR retains fallback markup for no-JS
                    // documents, while client templates avoid parsing fallback HTML or shipping
                    // dead bytes. HTML ignores `/` on non-void `<noscript>` start tags, so
                    // normalize self-closing syntax to an empty paired element and skip
                    // fallback raw text through `</noscript>` (or EOF). Foreign-namespace
                    // `<noscript>` (e.g. SVG/MathML) keeps its ordinary semantics.
                    element.self_closing = false;
                    let close_end = webui_protocol::html_scan::find_raw_text_close(
                        remaining.as_bytes(),
                        consumed,
                        &element.tag_name,
                    );
                    push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
                    index += close_end;
                    continue;
                } else if element.self_closing {
                    push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
                } else if element.tag_name.eq_ignore_ascii_case("style") {
                    if let Some((content_offset, close_offset, close_end)) =
                        style_element_bounds(remaining)
                    {
                        let content_start = index + content_offset;
                        let close_start = index + close_offset;
                        push_style_raw_text_nodes(
                            &mut element.children,
                            &input[content_start..close_start],
                            content_start,
                            text_marker_offsets,
                        );
                        push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
                        index += close_end;
                        continue;
                    }

                    let content_start = index + consumed;
                    push_style_raw_text_nodes(
                        &mut element.children,
                        &input[content_start..],
                        content_start,
                        text_marker_offsets,
                    );
                    push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
                    index = len;
                    continue;
                } else if current_namespace.is_html_context()
                    && crate::is_html_text_only_tag(&element.tag_name)
                {
                    let (rel_close_start, rel_close_end) =
                        raw_text_element_bounds(remaining, consumed, &element.tag_name);
                    let content_start = index + consumed;
                    let close_start = index + rel_close_start;
                    push_style_raw_text_nodes(
                        &mut element.children,
                        &input[content_start..close_start],
                        content_start,
                        text_marker_offsets,
                    );
                    push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
                    index += rel_close_end;
                    continue;
                } else {
                    stack.push(element);
                    namespaces.push(child_namespace);
                }
                index += consumed;
                continue;
            }
        }

        let next = remaining.find('<').unwrap_or(remaining.len());
        let text = &remaining[..next];
        if !text.is_empty() {
            push_fragment_node(&mut roots, &mut stack, FragmentNode::Text(text.to_string()));
        }
        index += next.max(1);
    }

    while let Some(element) = stack.pop() {
        namespaces.pop();
        push_fragment_node(&mut roots, &mut stack, FragmentNode::Element(element));
    }

    roots
}

fn push_style_raw_text_nodes(
    children: &mut Vec<FragmentNode>,
    input: &str,
    base_offset: usize,
    text_marker_offsets: &[usize],
) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut index = 0usize;
    let mut text_start = 0usize;

    while index + MIN_TEXT_MARKER_LEN <= len {
        if let Some((marker_index, marker_end)) =
            find_text_marker_comment(input, index, base_offset, text_marker_offsets)
        {
            if text_start < index {
                children.push(FragmentNode::Text(input[text_start..index].to_string()));
            }
            children.push(FragmentNode::TextMarker(marker_index));
            index = marker_end;
            text_start = marker_end;
            continue;
        }
        index += 1;
    }

    if text_start < len {
        children.push(FragmentNode::Text(input[text_start..].to_string()));
    }
}

fn find_text_marker_comment(
    input: &str,
    index: usize,
    base_offset: usize,
    text_marker_offsets: &[usize],
) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(index..index + TEXT_MARKER_PREFIX.len()) != Some(TEXT_MARKER_PREFIX.as_bytes()) {
        return None;
    }
    if text_marker_offsets
        .binary_search(&(base_offset + index))
        .is_err()
    {
        return None;
    }

    let mut cursor = index + TEXT_MARKER_PREFIX.len();
    let digit_start = cursor;
    let mut marker_index = 0usize;
    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        marker_index = marker_index
            .checked_mul(TEXT_MARKER_INDEX_RADIX)?
            .checked_add((bytes[cursor] - b'0') as usize)?;
        cursor += 1;
    }
    if cursor == digit_start
        || bytes.get(cursor..cursor + TEXT_MARKER_SUFFIX.len())
            != Some(TEXT_MARKER_SUFFIX.as_bytes())
    {
        return None;
    }

    Some((marker_index, cursor + TEXT_MARKER_SUFFIX.len()))
}

fn push_fragment_node(
    roots: &mut Vec<FragmentNode>,
    stack: &mut [FragmentElement],
    node: FragmentNode,
) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else {
        roots.push(node);
    }
}

fn parse_fragment_start_tag(
    input: &str,
    is_html_context: bool,
) -> Option<(FragmentElement, usize)> {
    if !input.starts_with('<') || input.starts_with("</") || input.starts_with("<!--") {
        return None;
    }

    let end = find_tag_close(input)?;
    let tag_content = &input[1..end];
    let tag_body = tag_content.trim_end();
    let self_closing = tag_body.ends_with('/');
    let tag_body = if self_closing {
        tag_body[..tag_body.len().saturating_sub(1)].trim_end()
    } else {
        tag_body
    };

    let body_bytes = tag_body.as_bytes();
    let mut cursor = 0usize;
    while cursor < body_bytes.len() && !body_bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }

    let tag_name = &tag_body[..cursor];
    if tag_name.is_empty() {
        return None;
    }

    let mut attrs = Vec::new();
    while cursor < body_bytes.len() {
        while cursor < body_bytes.len() && body_bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= body_bytes.len() {
            break;
        }

        let attr_start = cursor;
        while cursor < body_bytes.len()
            && !body_bytes[cursor].is_ascii_whitespace()
            && body_bytes[cursor] != b'='
        {
            cursor += 1;
        }
        if attr_start == cursor {
            cursor += 1;
            continue;
        }

        let name = tag_body[attr_start..cursor].to_string();
        while cursor < body_bytes.len() && body_bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }

        let mut value: Option<String> = None;
        if cursor < body_bytes.len() && body_bytes[cursor] == b'=' {
            cursor += 1;
            while cursor < body_bytes.len() && body_bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }

            if cursor < body_bytes.len()
                && (body_bytes[cursor] == b'"' || body_bytes[cursor] == b'\'')
            {
                let quote = body_bytes[cursor];
                cursor += 1;
                let value_start = cursor;
                while cursor < body_bytes.len() && body_bytes[cursor] != quote {
                    cursor += 1;
                }
                value = Some(tag_body[value_start..cursor].to_string());
                if cursor < body_bytes.len() {
                    cursor += 1;
                }
            } else {
                let value_start = cursor;
                while cursor < body_bytes.len() && !body_bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                value = Some(tag_body[value_start..cursor].to_string());
            }
        }

        attrs.push(FragmentAttr { name, value });
    }

    Some((
        FragmentElement {
            tag_name: tag_name.to_string(),
            attrs,
            children: Vec::new(),
            self_closing: self_closing || (is_html_context && is_void_element(tag_name)),
            child_namespace: MarkupNamespace::Html,
        },
        end + 1,
    ))
}

// ── Parsing helpers ────────────────────────────────────────────────

/// Find the position of `count` consecutive closing braces (`}`).
/// Returns `Some(start_of_closing_braces)` or `None` if not found.
fn find_brace_end(input: &str, start: usize, count: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = start;
    while i + count - 1 < bytes.len() {
        let all_close = (0..count).all(|j| bytes[i + j] == b'}');
        if all_close {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Check whether byte position `pos` is inside an HTML tag (between `<` and `>`).
/// Scans backward from `pos` — returns `true` if we hit `<` before `>`.
fn is_inside_tag(input: &str, pos: usize) -> bool {
    let bytes = input.as_bytes();
    let mut i = pos;
    while i > 0 {
        i -= 1;
        if bytes[i] == b'>' {
            return false;
        }
        if bytes[i] == b'<' {
            return true;
        }
    }
    false
}

/// Return the body and ShadowRoot options of a complete open declarative Shadow DOM template.
fn parse_shadow_template_wrapper(html: &str) -> Option<ShadowTemplateWrapper<'_>> {
    let (html, offset) = leading_content(html);
    let tag = parse_tag(html)?;
    if tag.closing || !tag.name.eq_ignore_ascii_case("template") {
        return None;
    }
    let mut is_open = false;
    let mut delegates_focus = false;
    let mut clonable = false;
    let mut serializable = false;
    let mut reference_target = None;
    for attr in tag.attrs() {
        match attr.name.len() {
            14 if attr.name.eq_ignore_ascii_case("shadowrootmode")
                && attr
                    .value
                    .is_some_and(|value| value.eq_ignore_ascii_case("open")) =>
            {
                is_open = true;
            }
            18 if attr.name.eq_ignore_ascii_case("shadowrootclonable") => {
                clonable = true;
            }
            22 if attr.name.eq_ignore_ascii_case("shadowrootserializable") => {
                serializable = true;
            }
            24 if attr.name.eq_ignore_ascii_case("shadowrootdelegatesfocus") => {
                delegates_focus = true;
            }
            25 if attr.name.eq_ignore_ascii_case("shadowrootreferencetarget") => {
                if let Some(value) = attr.value {
                    let decoded = html_escape::decode_html_entities(value);
                    if !decoded.is_empty() && !decoded.bytes().any(|b| b.is_ascii_whitespace()) {
                        reference_target = Some(decoded);
                    }
                }
            }
            _ => {}
        }
    }
    if !is_open {
        return None;
    }
    let inner_start = tag.close + 1;
    let (inner_end, close_end) = find_matching_end_in_html(html, tag.name, inner_start)?;
    (close_end == html.len()).then_some(ShadowTemplateWrapper {
        body: offset + inner_start..offset + inner_end,
        delegates_focus,
        clonable,
        serializable,
        reference_target,
    })
}

/// Return the body byte range of a sole top-level Light DOM `<template>`
/// wrapper carrying only component-root directives (`@event*`, `w-render`,
/// `w-hydrate`, `w-reserve-block-size`) or no attributes.
fn parse_light_root_template_wrapper(html: &str) -> Option<Range<usize>> {
    let (trimmed, offset) = leading_content(html);
    let tag = parse_tag(trimmed)?;
    if tag.closing || tag.self_closing || !tag.name.eq_ignore_ascii_case("template") {
        return None;
    }
    for attr in tag.attrs() {
        if attr.name.eq_ignore_ascii_case("shadowrootmode")
            || attr.name.eq_ignore_ascii_case("w-inline")
        {
            return None;
        }
        if !crate::is_component_root_directive_attr(attr.name) {
            return None;
        }
    }
    let inner_start = tag.close + 1;
    let (inner_end, close_end) = find_matching_end_in_html(trimmed, tag.name, inner_start)?;
    let (tail_after_comments, _) = leading_content(&trimmed[close_end..]);
    tail_after_comments
        .is_empty()
        .then_some(offset + inner_start..offset + inner_end)
}

/// Parse `<if condition="EXPR">BODY</if>` → `(condition, body, bytes_consumed)`.
///
/// Nested blocks are compiled separately into their owning metadata sections.
fn parse_if_block<'a>(
    component: &str,
    source: TemplateSource<'a>,
    namespace: MarkupNamespace,
) -> std::result::Result<Option<(ConditionExpr, TemplateSource<'a>, usize)>, Box<Diagnostic>> {
    let input = source.html();
    let Some(tag) = parse_tag(input) else {
        return Ok(None);
    };
    let Some(raw_cond) = tag.attr("condition") else {
        return Ok(None);
    };
    let condition = compile_condition_expr_diag(component, Some("if"), "condition", raw_cond)?;
    let body_start = tag.close + 1;
    let Some((body_end, close_end)) =
        find_matching_end_in_namespace(input, tag.name, body_start, namespace)
    else {
        return Ok(None);
    };
    Ok(Some((
        condition,
        source
            .slice(body_start..body_end)
            .trim_boundary_formatting(),
        close_end,
    )))
}

fn compile_condition_expr_diag(
    component: &str,
    element: Option<&str>,
    attr_name: &str,
    input: &str,
) -> std::result::Result<ConditionExpr, Box<Diagnostic>> {
    let stripped = crate::strip_condition_braces(input);
    let parser = ConditionParser::new();
    parser.parse(stripped).map_err(|err| {
        Box::new(invalid_compiled_condition_error(
            component, element, attr_name, input, &err,
        ))
    })
}

fn compile_condition_expr(
    component: &str,
    element: Option<&str>,
    attr_name: &str,
    input: &str,
) -> Result<ConditionExpr> {
    compile_condition_expr_diag(component, element, attr_name, input)
        .map_err(crate::ParserError::Template)
}

#[cold]
#[inline(never)]
fn invalid_compiled_condition_error(
    component: &str,
    element: Option<&str>,
    attr_name: &str,
    raw_input: &str,
    err: &crate::ParserError,
) -> Diagnostic {
    let (code, title) = if attr_name == "condition" && element == Some("if") {
        (
            codes::INVALID_IF_CONDITION,
            "invalid <if> condition expression".to_string(),
        )
    } else if attr_name.starts_with(':') {
        (
            codes::INVALID_NATIVE_PROPERTY,
            format!("invalid condition expression in {attr_name} binding"),
        )
    } else {
        (
            codes::INVALID_BOOLEAN_CONDITION,
            format!("invalid condition expression in `{attr_name}` attribute"),
        )
    };
    let mut diag = Diagnostic::error(title)
        .code(code)
        .component(component)
        .snippet(format!("{attr_name}=\"{raw_input}\""))
        .help(format!(
            "{err}; use a valid WebUI condition such as `isActive`, `!hidden`, or `status == 'ready'`"
        ));
    if let Some(tag) = element {
        diag = diag.element(tag);
    }
    diag
}

#[cold]
#[inline(never)]
fn invalid_compiled_binding_error(
    component: &str,
    element: Option<&str>,
    attr_name: Option<&str>,
    expr: &str,
    raw: bool,
) -> Diagnostic {
    let snippet = if let Some(name) = attr_name {
        if raw {
            format!("{name}=\"{{{{{{{expr}}}}}}}\"")
        } else {
            format!("{name}=\"{{{{{expr}}}}}\"")
        }
    } else if raw {
        format!("{{{{{{{expr}}}}}}}")
    } else {
        format!("{{{{{expr}}}}}")
    };
    let title = match attr_name {
        Some(name) => format!("invalid binding expression in `{name}` attribute"),
        None => "invalid binding expression".to_string(),
    };
    let mut diag = Diagnostic::error(title)
        .code(codes::INVALID_BINDING_EXPRESSION)
        .component(component)
        .snippet(snippet)
        .help(crate::binding_expression_help(expr));
    if let Some(tag) = element {
        diag = diag.element(tag);
    }
    diag
}

/// Parse a `<for>` block and the optional key on its first child.
///
/// The `each` attribute must follow the `"item in collection"` pattern.
/// The body template retains `{{expr}}` mustaches — they are resolved by the
/// client runtime during reconciliation.
fn parse_for_block<'a>(
    component: &str,
    source: TemplateSource<'a>,
    namespace: MarkupNamespace,
) -> Result<Option<ParsedForBlock<'a>>> {
    let input = source.html();
    let Some(tag) = parse_tag(input) else {
        return Ok(None);
    };
    let mut each = None;
    let mut has_id = false;
    for attr in tag.attrs() {
        match attr.name {
            "each" if each.is_none() => each = Some(attr.value),
            "id" => has_id = true,
            "template" => return Err(crate::unsupported_for_template(component)),
            other if crate::lazy::is_global_event_attr(other) => {
                return Err(invalid_for_global_event(component, other).into());
            }
            _ => {}
        }
    }
    let id = if has_id {
        crate::validate_for_id(component, &tag)?.map(str::to_owned)
    } else {
        None
    };
    let is_reference = tag.self_closing && id.is_some();
    let (body_end, close_end) = if is_reference {
        (tag.close + 1, tag.close + 1)
    } else {
        let Some(bounds) =
            find_matching_end_in_namespace(input, tag.name, tag.close + 1, namespace)
        else {
            return Ok(None);
        };
        bounds
    };
    let Some(Some(each_val)) = each else {
        return Ok(None);
    };

    let (item_var, collection) = crate::parse_for_each(component, each_val)?;
    let for_key = crate::parse_for_tag_key(component, item_var, &tag, is_reference)?;
    let mut body = source
        .slice(tag.close + 1..body_end)
        .trim_boundary_formatting();
    body.in_for = true;

    let virtual_attrs = crate::virtual_repeat::parse_virtual_for_attrs(component, &tag)?;
    let (key_path, virtual_plan) = if let Some(attrs) = virtual_attrs {
        if source.in_for || id.is_some() || tag.self_closing {
            return Err(crate::virtual_repeat::invalid_virtual_nesting_error(component).into());
        }
        let range_handler = if let Some(raw_handler) = &attrs.range_handler_raw {
            match parse_event_handler(raw_handler) {
                EventHandler::Valid(handler_name, args) => Some((handler_name, args)),
                EventHandler::Invalid(raw) => {
                    return Err(invalid_event_handler(
                        component,
                        Some("for"),
                        "virtual-range",
                        &raw,
                    )
                    .into());
                }
                EventHandler::Empty => {
                    return Err(crate::virtual_repeat::invalid_sparse_error(
                        component,
                        "@virtual-range requires an event handler such as @virtual-range=\"{onRange(e)}\"",
                    )
                    .into());
                }
            }
        } else {
            None
        };
        let initial_container = if attrs.is_grid() {
            webui_protocol::VirtualContainerKind::VirtualContainerGrid2d
        } else {
            webui_protocol::VirtualContainerKind::VirtualContainerBlock
        };
        let analysis = crate::virtual_repeat::analyze_virtual_body(
            component,
            item_var,
            body.html(),
            &crate::virtual_repeat::VirtualBodyContext {
                container_kind: initial_container,
                attrs: &attrs,
                for_key_path: for_key.as_deref(),
            },
        )?;
        body.repeat_keys = analysis
            .key_attr_ranges
            .iter()
            .map(|r| body.range.start + r.start)
            .collect();
        body.sticky_offsets = analysis
            .sticky_attr_ranges
            .iter()
            .map(|r| body.range.start + r.start)
            .collect();
        let plan = CompiledVirtualPlan::from_parsed(0, &attrs, &analysis, range_handler);
        (Some(analysis.key_path), Some(plan))
    } else if let Some(fk) = for_key {
        reject_duplicate_for_and_child_key_in_namespace(component, body.html(), namespace)?;
        body.repeat_keys.clear();
        body.sticky_offsets.clear();
        (Some(fk), None)
    } else {
        let repeat_key = first_child_repeat_key(component, item_var, body.html(), namespace)?;
        body.repeat_keys = repeat_key
            .as_ref()
            .map(|key| body.range.start + key.attr_range.start)
            .into_iter()
            .collect();
        body.sticky_offsets.clear();
        (repeat_key.map(|key| key.path), None)
    };

    Ok(Some(ParsedForBlock {
        collection: collection.to_string(),
        item_var: item_var.to_string(),
        key_path,
        id,
        definition: !tag.self_closing,
        body,
        virtual_plan,
        offset: source.range.start,
        consumed: close_end,
    }))
}

fn skip_repeat_key_trivia<'a>(
    mut input: &'a str,
    offset: &mut usize,
    is_html: bool,
) -> Option<&'a str> {
    loop {
        let trimmed = input.trim_start();
        *offset += input.len().saturating_sub(trimmed.len());
        input = trimmed;
        let consumed = if input.starts_with("<!--") {
            input.find("-->")? + 3
        } else if !is_html && input.starts_with("<![CDATA[") {
            webui_protocol::html_scan::find_cdata_end(input.as_bytes(), 9)
        } else if input.starts_with("<!") {
            find_tag_close(input)? + 1
        } else {
            return Some(input);
        };
        *offset += consumed;
        input = &input[consumed..];
    }
}

fn first_child_repeat_key(
    component: &str,
    item_var: &str,
    body: &str,
    namespace: MarkupNamespace,
) -> Result<Option<ParsedRepeatKey>> {
    let mut remaining = body;
    let mut offset = 0usize;
    loop {
        let Some(trimmed) =
            skip_repeat_key_trivia(remaining, &mut offset, namespace.is_html_context())
        else {
            return Ok(None);
        };
        remaining = trimmed;
        let Some(tag) = parse_tag(remaining) else {
            return Ok(None);
        };
        if tag.closing {
            return Ok(None);
        }
        let mut key_attr = None;
        for attr in tag.attrs() {
            if attr.name != "key" {
                continue;
            }
            if key_attr.is_some() {
                return Err(invalid_repeat_key_placement(component, tag.name).into());
            }
            key_attr = Some(attr);
        }
        if matches!(tag.name, "if" | "outlet") && key_attr.is_some() {
            return Err(invalid_repeat_key_placement(component, tag.name).into());
        }
        if tag.name == "if" {
            let body_start = tag.close + 1;
            let Some((body_end, _)) =
                find_matching_end_in_namespace(remaining, tag.name, body_start, namespace)
            else {
                return Ok(None);
            };
            offset += body_start;
            remaining = &remaining[body_start..body_end];
            continue;
        }
        if matches!(tag.name, "for" | "outlet") {
            return Ok(None);
        }
        let Some(attr) = key_attr else {
            return Ok(None);
        };
        let path = crate::parse_relative_repeat_key_expr(
            component,
            item_var,
            attr.value.unwrap_or_default(),
        )?;
        return Ok(Some(ParsedRepeatKey {
            path,
            attr_range: (offset + attr.raw_range.start)..(offset + attr.raw_range.end),
        }));
    }
}

#[cfg(test)]
pub(crate) fn reject_duplicate_for_and_child_key(component: &str, body: &str) -> Result<()> {
    reject_duplicate_for_and_child_key_in_namespace(component, body, MarkupNamespace::Html)
}

pub(crate) fn reject_duplicate_for_and_child_key_in_namespace(
    component: &str,
    body: &str,
    initial_namespace: MarkupNamespace,
) -> Result<()> {
    let mut stack = vec![(body, initial_namespace)];
    while let Some((mut remaining, frame_ns)) = stack.pop() {
        let mut namespaces = ForeignNamespaceStack::new(frame_ns);
        let mut offset = 0usize;
        while let Some(trimmed) =
            skip_repeat_key_trivia(remaining, &mut offset, namespaces.is_html_context())
        {
            let Some(tag) = parse_tag(trimmed) else {
                let search_from = usize::from(trimmed.starts_with('<'));
                let Some(rel) = trimmed[search_from..].find('<') else {
                    break;
                };
                remaining = &trimmed[search_from + rel..];
                continue;
            };
            let after_tag = tag.close + 1;
            if tag.closing {
                namespaces.exit_tag(tag.name);
                remaining = &trimmed[after_tag..];
                continue;
            }
            if tag.name == "for" {
                if tag.self_closing {
                    remaining = &trimmed[after_tag..];
                } else if let Some((_, close_end)) =
                    find_matching_end_in_namespace(trimmed, "for", after_tag, namespaces.current())
                {
                    remaining = &trimmed[close_end..];
                } else {
                    break;
                }
                continue;
            }
            if tag.attrs().any(|attr| attr.name == "key") {
                return Err(duplicate_repeat_key(component).into());
            }
            if !tag.self_closing
                && namespaces.is_html_context()
                && webui_protocol::html_scan::is_raw_text_element(tag.name)
            {
                let end = webui_protocol::html_scan::find_raw_text_close(
                    trimmed.as_bytes(),
                    after_tag,
                    tag.name,
                );
                remaining = &trimmed[end..];
                continue;
            }
            if tag.name == "if" && !tag.self_closing {
                let cur_ns = namespaces.current();
                if let Some((body_end, close_end)) =
                    find_matching_end_in_namespace(trimmed, "if", after_tag, cur_ns)
                {
                    stack.push((&trimmed[after_tag..body_end], cur_ns));
                    remaining = &trimmed[close_end..];
                    continue;
                }
                break;
            }
            namespaces.enter_tag(&tag);
            remaining = &trimmed[after_tag..];
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn duplicate_repeat_key(component: &str) -> Diagnostic {
    Diagnostic::error("duplicate repeat key on <for> and child element")
        .code(codes::INVALID_FOR_KEY)
        .component(component)
        .element("for")
        .snippet("key")
        .help("specify key on <for> or on its first concrete child element, not both")
}

#[cold]
#[inline(never)]
fn invalid_repeat_key_placement(component: &str, element: &str) -> Diagnostic {
    Diagnostic::error("invalid repeat key placement")
        .code(codes::INVALID_FOR_KEY)
        .component(component)
        .element(element)
        .snippet("key")
        .help(
            "place the key attribute on <for> or on the first concrete element rendered by <for>, not on <if> or <outlet>",
        )
}

/// Build a [`Diagnostic`] for an invalid `@event` handler.
///
/// Names the owning component (and element, when known) so the build error
/// points at the exact template to fix instead of only echoing the expression.
fn invalid_event_handler(
    component: &str,
    element: Option<&str>,
    event_name: &str,
    raw: &str,
) -> Diagnostic {
    let mut diag = Diagnostic::error(format!("invalid @{event_name} handler"))
        .code(crate::diagnostic::codes::INVALID_EVENT_HANDLER)
        .component(component)
        .snippet(format!("@{event_name}=\"{raw}\""))
        .help(format!(
            "use @{event_name}=\"{{handler()}}\" or @{event_name}=\"{{handler(e)}}\" \
             to pass the event"
        ));
    if let Some(tag) = element {
        diag = diag.element(tag);
    }
    diag
}

#[cold]
#[inline(never)]
fn scriptless_component_events(component: &str) -> Diagnostic {
    Diagnostic::error("scriptless component contains event bindings")
        .code(codes::SCRIPTLESS_EVENT_HANDLER)
        .component(component)
        .help(
            "add a .ts or .js file that defines a WebUIElement for this tag, or remove the @event binding",
        )
}

#[cold]
#[inline(never)]
fn scriptless_client_property(component: &str) -> Diagnostic {
    Diagnostic::error("scriptless component uses a client-only native property binding")
        .code(codes::SCRIPTLESS_CLIENT_PROPERTY)
        .component(component)
        .help(
            "add a .ts or .js file that defines a WebUIElement for this tag so client hydration can apply :indeterminate",
        )
}

#[cold]
#[inline(never)]
fn invalid_event_modifier(
    component: &str,
    element: Option<&str>,
    raw_attr: &str,
    bad_modifier: &str,
) -> Diagnostic {
    let mut help = String::from(
        "supported @event listener modifiers are `.capture` and `.passive` (for example `@scroll.passive=\"{onScroll(e)}\"`); `.` is reserved for modifiers, so use hyphens or colons (for example `@cart-updated` or `@cart:updated`) for custom event names",
    );
    if !bad_modifier.is_empty() && !matches!(bad_modifier, "capture" | "passive") {
        if let Some(suggestion) =
            crate::suggest::closest_match(bad_modifier, ["capture", "passive"].into_iter())
        {
            help = format!("did you mean `.{suggestion}`? {help}");
        }
    }
    let mut diag = Diagnostic::error(format!("invalid event modifier in @{raw_attr}"))
        .code(codes::INVALID_EVENT_MODIFIER)
        .component(component)
        .snippet(format!("@{raw_attr}"))
        .help(help);
    if let Some(tag) = element {
        diag = diag.element(tag);
    }
    diag
}

#[cold]
#[inline(never)]
fn invalid_global_event_name(
    component: &str,
    element: Option<&str>,
    raw_attr: &str,
    target_name: &str,
) -> Diagnostic {
    let example = if target_name == "window" {
        "@window:resize=\"{onResize(e)}\""
    } else {
        "@document:keydown=\"{onKeydown(e)}\""
    };
    let mut diag = Diagnostic::error(format!(
        "missing event name after `{target_name}:` in @{raw_attr}"
    ))
    .code(codes::INVALID_GLOBAL_EVENT)
    .component(component)
    .snippet(format!("@{raw_attr}"))
    .help(format!(
        "specify a DOM event name after `{target_name}:` (for example `{example}`)"
    ));
    if let Some(tag) = element {
        diag = diag.element(tag);
    }
    diag
}

#[cold]
#[inline(never)]
fn invalid_for_global_event(component: &str, attr_name: &str) -> Diagnostic {
    Diagnostic::error(format!(
        "global event listener `{attr_name}` is not supported on <for>"
    ))
    .code(codes::INVALID_GLOBAL_EVENT)
    .component(component)
    .element("for")
    .snippet(attr_name)
    .help(
        "attach `@window:*` or `@document:*` on the component root `<template>` or an `<if>` block instead (for example `<if condition=\"item.open\" @document:keydown=\"{onKey(e)}\">`)",
    )
}

fn parse_event_target_and_flags<'a>(
    component: &str,
    element: Option<&str>,
    raw_name: &'a str,
) -> Result<(EventTargetKind, &'a str, u8)> {
    let (base, flags) = parse_event_name_and_flags(component, element, raw_name)?;
    if let Some(event) = base.strip_prefix("window:") {
        if event.is_empty() {
            return Err(invalid_global_event_name(component, element, raw_name, "window").into());
        }
        return Ok((EventTargetKind::Window, event, flags));
    }
    if let Some(event) = base.strip_prefix("document:") {
        if event.is_empty() {
            return Err(invalid_global_event_name(component, element, raw_name, "document").into());
        }
        return Ok((EventTargetKind::Document, event, flags));
    }
    Ok((EventTargetKind::Local, base, flags))
}

/// Validate a `@window:*` or `@document:*` attribute name, modifiers, and handler.
#[cold]
#[inline(never)]
pub(crate) fn validate_global_event_attr(
    component: &str,
    element: &str,
    attr_name: &str,
    raw_value: Option<&str>,
) -> Result<()> {
    let raw_event_name = attr_name.strip_prefix('@').unwrap_or(attr_name);
    let _ = parse_event_target_and_flags(component, Some(element), raw_event_name)?;
    let Some(val) = raw_value else {
        return Err(invalid_event_handler(component, Some(element), raw_event_name, "").into());
    };
    match parse_event_handler(val) {
        EventHandler::Valid(_, _) => Ok(()),
        EventHandler::Empty => {
            Err(invalid_event_handler(component, Some(element), raw_event_name, val).into())
        }
        EventHandler::Invalid(raw) => {
            Err(invalid_event_handler(component, Some(element), raw_event_name, &raw).into())
        }
    }
}

fn extract_if_global_events(
    component: &str,
    tag: &crate::html_parser::Tag<'_>,
    is_inert: bool,
    block: &mut TemplateSectionMeta,
) -> Result<()> {
    for attr in tag.attrs() {
        if !crate::lazy::is_global_event_attr(attr.name) {
            continue;
        }
        let raw_event_name = attr.name.strip_prefix('@').unwrap_or(attr.name);
        let (kind, event_name, flags) =
            parse_event_target_and_flags(component, Some("if"), raw_event_name)?;
        let Some(raw_value) = attr.value else {
            return Err(invalid_event_handler(component, Some("if"), raw_event_name, "").into());
        };
        match parse_event_handler(raw_value) {
            EventHandler::Valid(handler_name, args) => {
                if !is_inert {
                    block
                        .events
                        .push((event_name.to_string(), handler_name, args, flags));
                    block.pending_event_targets.push(kind.sentinel());
                }
            }
            EventHandler::Empty => {
                return Err(invalid_event_handler(
                    component,
                    Some("if"),
                    raw_event_name,
                    raw_value,
                )
                .into());
            }
            EventHandler::Invalid(raw) => {
                return Err(
                    invalid_event_handler(component, Some("if"), raw_event_name, &raw).into(),
                );
            }
        }
    }
    Ok(())
}

fn parse_event_name_and_flags<'a>(
    component: &str,
    element: Option<&str>,
    raw_name: &'a str,
) -> Result<(&'a str, u8)> {
    let Some((base, modifiers)) = raw_name.split_once('.') else {
        if raw_name.is_empty() {
            return Err(invalid_event_modifier(component, element, raw_name, "").into());
        }
        return Ok((raw_name, 0));
    };
    if base.is_empty() || modifiers.is_empty() {
        return Err(invalid_event_modifier(component, element, raw_name, modifiers).into());
    }
    let mut flags = 0u8;
    for part in modifiers.split('.') {
        let bit = match part {
            "capture" => EVENT_FLAG_CAPTURE,
            "passive" => EVENT_FLAG_PASSIVE,
            other => {
                return Err(invalid_event_modifier(component, element, raw_name, other).into());
            }
        };
        if (flags & bit) != 0 {
            return Err(invalid_event_modifier(component, element, raw_name, part).into());
        }
        flags |= bit;
    }
    Ok((base, flags))
}

/// Parse `@event="{handler()}"` or `@event={handler()}` into event metadata.
///
/// Supports three value quoting styles:
/// - `@click="{onClick()}"` — quoted with braces inside
/// - `@click={onClick()}` — unquoted braces
/// - `@click='onClick()'` — single-quoted
///
/// Listener option modifiers `.capture` and `.passive` are parsed from the
/// attribute name into compact bitflags.
fn parse_event_attr(component: &str, input: &str, pos: usize) -> Result<Option<ParsedEventAttr>> {
    let remaining = &input[pos..];
    let Some(eq_pos) = remaining.find('=') else {
        return Ok(None);
    };
    let raw_event_name = &remaining[1..eq_pos]; // skip @
    if raw_event_name
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
    {
        return Ok(None);
    }

    let after_eq = &remaining[eq_pos + 1..];
    if after_eq.is_empty() {
        return Ok(None);
    }

    let first = after_eq.as_bytes()[0];
    let (raw_value, total_consumed) = if first == b'"' || first == b'\'' {
        let value_start = eq_pos + 2;
        let Some(close) = remaining[value_start..].find(first as char) else {
            return Ok(None);
        };
        (
            &remaining[value_start..value_start + close],
            value_start + close + 1,
        )
    } else if first == b'{' {
        let value_start = eq_pos + 2;
        let Some(close) = remaining[value_start..].find('}') else {
            return Ok(None);
        };
        (
            &remaining[value_start..value_start + close],
            value_start + close + 1,
        )
    } else {
        return Ok(None);
    };

    let (kind, base_name, flags) = parse_event_target_and_flags(component, None, raw_event_name)?;
    let inner = raw_value
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(raw_value)
        .trim();

    // Extract method name and argument specs from "handler(...)".
    if inner.is_empty() {
        if kind != EventTargetKind::Local {
            return Err(invalid_event_handler(component, None, raw_event_name, raw_value).into());
        }
        return Ok(None);
    }
    match parse_event_handler(inner) {
        EventHandler::Valid(handler_name, args) => Ok(Some((
            kind,
            base_name.to_string(),
            handler_name,
            args,
            flags,
            total_consumed,
        ))),
        EventHandler::Empty => {
            if kind != EventTargetKind::Local {
                return Err(
                    invalid_event_handler(component, None, raw_event_name, raw_value).into(),
                );
            }
            Ok(None)
        }
        EventHandler::Invalid(_raw) => {
            Err(invalid_event_handler(component, None, raw_event_name, inner).into())
        }
    }
}

struct RegularTagSite<'a> {
    source: &'a TemplateSource<'a>,
    abs_start: usize,
    is_inert: bool,
}

fn parse_regular_tag(
    component: &str,
    input: &str,
    meta: &mut TemplateSectionMeta,
    site: RegularTagSite<'_>,
) -> Result<Option<(String, usize)>> {
    let source = site.source;
    let tag_abs_start = site.abs_start;
    let is_inert = site.is_inert;
    if !input.starts_with('<') || input.starts_with("</") || input.starts_with("<!") {
        return Ok(None);
    }

    let bytes = input.as_bytes();
    if bytes.len() < 2 || !bytes[1].is_ascii_alphabetic() {
        return Ok(None);
    }

    let Some(end) = find_tag_close(input) else {
        return Ok(None);
    };
    let tag_content = &input[1..end];
    let tag_body = tag_content.trim_end();
    let self_closing = tag_body.ends_with('/');
    let tag_body = if self_closing {
        tag_body[..tag_body.len().saturating_sub(1)].trim_end()
    } else {
        tag_body
    };

    let body_bytes = tag_body.as_bytes();
    let mut cursor = 0;
    while cursor < body_bytes.len() && !body_bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }

    let tag_name = &tag_body[..cursor];
    if tag_name.is_empty() {
        return Ok(None);
    }

    let mut out = String::with_capacity(tag_body.len() + 24);
    out.push('<');
    out.push_str(tag_name);

    let binding_start = meta.attr_bindings.len();
    let static_i18n_start = meta.static_i18n_attrs.len();
    let event_start = meta.events.len();
    let mut local_event_count = 0usize;
    let mut binding_count = 0usize;
    let mut static_i18n_count = 0usize;
    let is_custom = tag_name.contains('-');
    let mut child_use = is_custom.then(|| ChildElementUse {
        tag_name: tag_name.to_ascii_lowercase(),
        bound_props: Vec::new(),
        dynamic_props: Vec::new(),
    });

    while cursor < body_bytes.len() {
        while cursor < body_bytes.len() && body_bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= body_bytes.len() {
            break;
        }

        let attr_start = cursor;
        while cursor < body_bytes.len()
            && !body_bytes[cursor].is_ascii_whitespace()
            && body_bytes[cursor] != b'='
        {
            cursor += 1;
        }
        if attr_start == cursor {
            cursor += 1;
            continue;
        }

        let name = &tag_body[attr_start..cursor];

        while cursor < body_bytes.len() && body_bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }

        let mut value: Option<&str> = None;
        if cursor < body_bytes.len() && body_bytes[cursor] == b'=' {
            cursor += 1;
            while cursor < body_bytes.len() && body_bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }

            if cursor < body_bytes.len()
                && (body_bytes[cursor] == b'"' || body_bytes[cursor] == b'\'')
            {
                let quote = body_bytes[cursor];
                cursor += 1;
                let value_start = cursor;
                while cursor < body_bytes.len() && body_bytes[cursor] != quote {
                    cursor += 1;
                }
                value = Some(&tag_body[value_start..cursor]);
                if cursor < body_bytes.len() {
                    cursor += 1;
                }
            } else {
                let value_start = cursor;
                while cursor < body_bytes.len() && !body_bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                value = Some(&tag_body[value_start..cursor]);
            }
        }

        let raw_attr = tag_body[attr_start..cursor].trim();
        if raw_attr.is_empty() {
            continue;
        }

        if name == "key" {
            let abs_attr_start = tag_abs_start + attr_start + 1;
            if source.repeat_keys.contains(&abs_attr_start) {
                continue;
            }
            return Err(invalid_repeat_key_placement(component, tag_name).into());
        }

        if name == "virtual-sticky" {
            let abs_attr_start = tag_abs_start + attr_start + 1;
            if source.sticky_offsets.contains(&abs_attr_start) {
                out.push_str(" data-wv-sticky");
                continue;
            }
            return Err(crate::virtual_repeat::invalid_virtual_sticky_error(component).into());
        }

        if let Some(raw_event_name) = name.strip_prefix('@') {
            if is_inert {
                return Err(inert_template_binding_error_at(InertBindingSite {
                    source,
                    abs_offset: tag_abs_start + attr_start + 1,
                    component,
                    element: Some(tag_name),
                    snippet: raw_attr,
                    kind: "event binding",
                }));
            }
            let (kind, base_name, flags) =
                parse_event_target_and_flags(component, Some(tag_name), raw_event_name)?;
            let Some(raw_value) = value else {
                if kind != EventTargetKind::Local {
                    return Err(invalid_event_handler(
                        component,
                        Some(tag_name),
                        raw_event_name,
                        "",
                    )
                    .into());
                }
                continue;
            };
            match parse_event_handler(raw_value) {
                EventHandler::Valid(handler_name, args) => {
                    meta.events
                        .push((base_name.to_string(), handler_name, args, flags));
                    meta.pending_event_targets.push(kind.sentinel());
                    if kind == EventTargetKind::Local {
                        local_event_count += 1;
                    }
                }
                EventHandler::Invalid(raw) => {
                    return Err(invalid_event_handler(
                        component,
                        Some(tag_name),
                        raw_event_name,
                        &raw,
                    )
                    .into());
                }
                EventHandler::Empty => {
                    if kind != EventTargetKind::Local {
                        return Err(invalid_event_handler(
                            component,
                            Some(tag_name),
                            raw_event_name,
                            raw_value,
                        )
                        .into());
                    }
                }
            }
            continue;
        }

        if name == "w-ref" {
            if is_inert {
                return Err(inert_template_binding_error_at(InertBindingSite {
                    source,
                    abs_offset: tag_abs_start + attr_start + 1,
                    component,
                    element: Some(tag_name),
                    snippet: raw_attr,
                    kind: "w-ref binding",
                }));
            }
            // Validate: w-ref must use {braces} to bind to a component property.
            // Keep the source until finalization records its element ordinal.
            if let Some(val) = value {
                if !val.starts_with('{') || !val.ends_with('}') {
                    return Err(Diagnostic::error("invalid w-ref binding")
                        .code(crate::diagnostic::codes::INVALID_W_REF)
                        .component(component)
                        .element(tag_name)
                        .snippet(format!("w-ref=\"{val}\""))
                        .help(format!(
                            "use w-ref={{{val}}} with braces to bind to a component property"
                        ))
                        .into());
                }
            }
            out.push(' ');
            out.push_str(raw_attr);
            continue;
        }

        if let Some(bool_name) = name.strip_prefix('?') {
            if let Some(raw_value) = value.and_then(extract_single_handlebars) {
                if is_inert {
                    return Err(inert_template_binding_error_at(InertBindingSite {
                        source,
                        abs_offset: tag_abs_start + attr_start + 1,
                        component,
                        element: Some(tag_name),
                        snippet: raw_attr,
                        kind: "boolean attribute binding",
                    }));
                }
                let attr_index = meta.attr_bindings.len();
                let condition =
                    compile_condition_expr(component, Some(tag_name), name, &raw_value)?;
                meta.attr_bindings.push(CompiledAttrBinding::Boolean {
                    name: bool_name.to_string(),
                    condition,
                });
                binding_count += 1;
                if let Some(child) = &mut child_use {
                    if !is_skipped_host_attr(bool_name) {
                        record_child_prop(child, bool_name, false, Some(attr_index));
                    }
                }
            }
            continue;
        }

        if let Some(prop) = name.strip_prefix(':') {
            if let Some(raw_value) = value.and_then(extract_single_handlebars) {
                if is_inert {
                    return Err(inert_template_binding_error_at(InertBindingSite {
                        source,
                        abs_offset: tag_abs_start + attr_start + 1,
                        component,
                        element: Some(tag_name),
                        snippet: raw_attr,
                        kind: "property binding",
                    }));
                }
                if is_custom {
                    if !crate::is_valid_binding_path(&raw_value) {
                        return Err(invalid_compiled_binding_error(
                            component,
                            Some(tag_name),
                            Some(name),
                            &raw_value,
                            false,
                        )
                        .into());
                    }
                    // Strip the ':' prefix and convert to camelCase for the JS property name.
                    // The runtime uses el[name] = value directly — no conversion needed.
                    let attr_index = meta.attr_bindings.len();
                    let prop_name = webui_protocol::attrs::attribute_to_camel(prop);
                    meta.attr_bindings.push(CompiledAttrBinding::Complex {
                        name: prop_name.clone(),
                        value: raw_value,
                    });
                    binding_count += 1;
                    if let Some(child) = &mut child_use {
                        record_child_prop_camel(child, prop_name, true, Some(attr_index));
                    }
                } else if let Some(spec) =
                    crate::native_property::resolve_native_property(tag_name, prop)
                {
                    let prime = matches!(spec.ssr, crate::native_property::NativePropertySsr::None);
                    let binding = match spec.kind {
                        crate::native_property::NativePropertyKind::String => {
                            if !crate::is_valid_binding_path(&raw_value) {
                                return Err(invalid_compiled_binding_error(
                                    component,
                                    Some(tag_name),
                                    Some(name),
                                    &raw_value,
                                    false,
                                )
                                .into());
                            }
                            CompiledAttrBinding::NativeStringProp {
                                name: spec.js_name,
                                value: raw_value,
                            }
                        }
                        crate::native_property::NativePropertyKind::Boolean => {
                            CompiledAttrBinding::NativeBoolProp {
                                name: spec.js_name,
                                condition: compile_condition_expr(
                                    component,
                                    Some(tag_name),
                                    name,
                                    &raw_value,
                                )?,
                                prime,
                            }
                        }
                    };
                    meta.attr_bindings.push(binding);
                    binding_count += 1;
                }
            }
            continue;
        }

        if let Some(raw_value) = value {
            if is_inert && has_attr_binding(raw_value) {
                return Err(inert_template_binding_error_at(InertBindingSite {
                    source,
                    abs_offset: tag_abs_start + attr_start + 1,
                    component,
                    element: Some(tag_name),
                    snippet: raw_attr,
                    kind: "dynamic attribute binding",
                }));
            }
            if let Some(parts) = parse_attr_parts(component, tag_name, name, raw_value)? {
                if parts_have_reactive(&parts) {
                    let attr_index = meta.attr_bindings.len();
                    let is_simple = parts.len() == 1
                        && matches!(parts.first(), Some(CompiledAttrPart::Dynamic(_)));
                    if is_simple {
                        if let Some(CompiledAttrPart::Dynamic(path)) = parts.into_iter().next() {
                            meta.attr_bindings.push(CompiledAttrBinding::Simple {
                                name: name.to_string(),
                                value: path,
                            });
                        }
                    } else {
                        let parts = if parts
                            .iter()
                            .any(|part| matches!(part, CompiledAttrPart::Message(_)))
                        {
                            decode_attr_static_parts(parts)
                        } else {
                            parts
                        };
                        meta.attr_bindings.push(CompiledAttrBinding::Template {
                            name: name.to_string(),
                            parts,
                        });
                    }
                    binding_count += 1;
                    if let Some(child) = &mut child_use {
                        if !is_skipped_host_attr(name) {
                            record_child_prop(child, name, false, Some(attr_index));
                        }
                    }
                } else {
                    let decoded_parts = decode_attr_static_parts(parts);
                    meta.static_i18n_attrs
                        .push((name.to_string(), decoded_parts));
                    static_i18n_count += 1;
                    if let Some(child) = &mut child_use {
                        if !is_skipped_host_attr(name) {
                            record_child_prop(child, name, false, None);
                        }
                    }
                }
                continue;
            }
        }

        if let Some(child) = &mut child_use {
            if !is_skipped_host_attr(name) {
                record_child_prop(child, name, false, None);
            }
        }

        out.push(' ');
        out.push_str(raw_attr);
    }

    if is_inert {
        meta.attr_bindings.truncate(binding_start);
        meta.static_i18n_attrs.truncate(static_i18n_start);
        meta.events.truncate(event_start);
        meta.pending_event_targets.truncate(event_start);
    } else {
        if let Some(child) = child_use {
            meta.child_uses.push(child);
        }

        if binding_count == 1 {
            out.push_str(" data-w-b-");
            out.push_str(&binding_start.to_string());
        } else if binding_count > 1 {
            out.push_str(" data-w-c-");
            out.push_str(&binding_start.to_string());
            out.push('-');
            out.push_str(&binding_count.to_string());
        }
        if static_i18n_count == 1 {
            out.push_str(" data-w-il-");
            let _ = write!(out, "{static_i18n_start}");
        } else if static_i18n_count > 1 {
            let _ = write!(out, " data-w-il-{static_i18n_start}-{static_i18n_count}");
        }

        if local_event_count > 0 {
            out.push_str(" data-ev=\"");
            let _ = write!(out, "{}", local_event_count);
            out.push('"');
        }
    }

    if self_closing {
        out.push_str(" />");
    } else {
        out.push('>');
    }

    Ok(Some((out, end + 1)))
}

#[inline]
fn has_attr_binding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i + 2 < len {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if bytes[i + 2] == b'{' {
                if find_brace_end(value, i + 3, 3).is_some() {
                    return true;
                }
            } else if crate::i18n::binding_end(value, i + 2).is_some() {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_skipped_host_attr(name: &str) -> bool {
    matches!(name, "class" | "style" | "role" | "id" | "slot" | "part")
        || name.starts_with("data-")
        || name.starts_with("w-")
}

fn record_child_prop(
    child: &mut ChildElementUse,
    attr_name: &str,
    is_complex: bool,
    attr_index: Option<usize>,
) {
    let prop = webui_protocol::attrs::attribute_to_camel(attr_name);
    record_child_prop_camel(child, prop, is_complex, attr_index);
}

fn record_child_prop_camel(
    child: &mut ChildElementUse,
    prop: String,
    is_complex: bool,
    attr_index: Option<usize>,
) {
    if !child.bound_props.contains(&prop) {
        child.bound_props.push(prop.clone());
    }
    if let Some(idx) = attr_index {
        child.dynamic_props.push((prop, is_complex, idx));
    }
}

enum EventHandler {
    Valid(String, Vec<EventArg>),
    Invalid(String),
    Empty,
}

fn parse_event_handler(raw_value: &str) -> EventHandler {
    let decoded = html_escape::decode_html_entities(raw_value);
    let inner = decoded
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(decoded.as_ref())
        .trim();
    if inner.is_empty() {
        return EventHandler::Empty;
    }
    match inner.find('(') {
        Some(paren) => {
            let close = match inner.rfind(')') {
                Some(close) if close > paren => close,
                _ => return EventHandler::Invalid(inner.to_string()),
            };
            if !inner[close + 1..].trim().is_empty() {
                return EventHandler::Invalid(inner.to_string());
            }
            let handler_name = inner[..paren].trim();
            if !is_valid_identifier(handler_name) {
                return EventHandler::Invalid(inner.to_string());
            }
            let Some(args) = parse_event_args(&inner[paren + 1..close]) else {
                return EventHandler::Invalid(inner.to_string());
            };
            EventHandler::Valid(handler_name.to_string(), args)
        }
        None => EventHandler::Invalid(inner.to_string()),
    }
}

fn parse_event_args(raw_args: &str) -> Option<Vec<EventArg>> {
    if raw_args.trim().is_empty() {
        return Some(Vec::new());
    }

    let raw_parts = split_event_args(raw_args)?;
    let mut args = Vec::with_capacity(raw_parts.len());
    for arg in raw_parts {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return None;
        }
        args.push(parse_event_arg(trimmed)?);
    }
    Some(args)
}

fn split_event_args(raw_args: &str) -> Option<Vec<&str>> {
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (idx, byte) in raw_args.bytes().enumerate() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                continue;
            }
            if byte == q {
                quote = None;
            }
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
            continue;
        }
        if byte == b',' {
            args.push(&raw_args[start..idx]);
            start = idx + 1;
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    args.push(&raw_args[start..]);
    Some(args)
}

fn parse_event_arg(arg: &str) -> Option<EventArg> {
    if arg.is_empty() {
        return None;
    }
    if arg == "e" || arg == "$event" {
        return Some(EventArg::Event);
    }
    if arg == "true" {
        return Some(EventArg::Bool(true));
    }
    if arg == "false" {
        return Some(EventArg::Bool(false));
    }
    if arg == "null" {
        return Some(EventArg::Null);
    }
    if let Some(value) = parse_quoted_event_string(arg) {
        return Some(EventArg::String(value));
    }
    if is_quoted_event_arg_start(arg) {
        return None;
    }
    if is_number_literal(arg) {
        return Some(EventArg::Number(arg.to_string()));
    }
    is_valid_event_path(arg).then(|| EventArg::Path(arg.to_string()))
}

fn parse_quoted_event_string(arg: &str) -> Option<String> {
    let bytes = arg.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let quote = bytes[0];
    if (quote != b'"' && quote != b'\'') || bytes[bytes.len() - 1] != quote {
        return None;
    }
    let inner = &arg[1..arg.len() - 1];
    if !inner.contains('\\') {
        return Some(inner.to_string());
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(esc @ ('"' | '\'' | '\\')) => out.push(esc),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn is_number_literal(arg: &str) -> bool {
    !arg.is_empty()
        && arg.parse::<f64>().is_ok()
        && arg
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E'))
}

fn is_quoted_event_arg_start(arg: &str) -> bool {
    matches!(arg.as_bytes().first(), Some(b'"' | b'\''))
}

fn is_valid_event_path(path: &str) -> bool {
    crate::is_valid_dotted_member_path(path)
}

fn is_valid_identifier(value: &str) -> bool {
    crate::is_valid_js_identifier(value)
}

fn extract_single_handlebars(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if let Some(inner) = trimmed
        .strip_prefix("{{{")
        .and_then(|s| s.strip_suffix("}}}"))
    {
        return Some(inner.trim().to_string());
    }

    if let Some(inner) = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
    {
        return Some(inner.trim().to_string());
    }

    None
}

fn parts_have_reactive(parts: &[CompiledAttrPart]) -> bool {
    parts.iter().any(|part| match part {
        CompiledAttrPart::Static(_) => false,
        CompiledAttrPart::Dynamic(_) => true,
        CompiledAttrPart::Message(msg) => !msg.is_static(),
    })
}

fn decode_attr_static_parts(mut parts: Vec<CompiledAttrPart>) -> Vec<CompiledAttrPart> {
    for part in &mut parts {
        if let CompiledAttrPart::Static(text) = part {
            if let Cow::Owned(decoded) = html_escape::decode_html_entities(text.as_str()) {
                *text = decoded;
            }
        }
    }
    parts
}

#[cold]
#[inline(never)]
fn disallowed_i18n_attribute_error(
    component: &str,
    element: &str,
    attr_name: &str,
    expr: &str,
) -> Diagnostic {
    Diagnostic::error(format!(
        "localized message marker is not allowed in `{attr_name}` attribute"
    ))
    .code(codes::UNSUPPORTED_MESSAGE_CONTEXT)
    .component(component)
    .element(element)
    .snippet(format!("{attr_name}=\"{{{{{expr}}}}}\""))
    .help("localized markers are only allowed in text and inert text attributes (title, aria-label, aria-description, placeholder, alt, label)")
}

#[cold]
#[inline(never)]
fn disallowed_i18n_raw_error(
    component: &str,
    element: Option<&str>,
    attr_name: Option<&str>,
    expr: &str,
) -> Diagnostic {
    let snippet = match attr_name {
        Some(name) => format!("{name}=\"{{{{{{{expr}}}}}}}\""),
        None => format!("{{{{{{{expr}}}}}}}"),
    };
    let mut diag = Diagnostic::error(
        "localized message markers cannot be used in raw triple-brace bindings",
    )
    .code(codes::UNSUPPORTED_MESSAGE_CONTEXT)
    .component(component)
    .snippet(snippet)
    .help("use double braces `{{@...}}` instead; localized messages are always escaped plain text");
    if let Some(el) = element {
        diag = diag.element(el);
    }
    diag
}

#[cold]
#[inline(never)]
fn disallowed_i18n_raw_text_error(component: &str, element: &str, expr: &str) -> Diagnostic {
    Diagnostic::error(format!(
        "localized message markers cannot be used inside <{element}>"
    ))
    .code(codes::UNSUPPORTED_MESSAGE_CONTEXT)
    .component(component)
    .element(element)
    .snippet(format!("{{{{{expr}}}}}"))
    .help("localized markers are only allowed in text and inert text attributes")
}

#[cold]
#[inline(never)]
fn enrich_i18n_error(
    error: crate::ParserError,
    component: &str,
    element: Option<&str>,
) -> crate::ParserError {
    match error {
        crate::ParserError::Template(diag) => {
            let mut diag = (*diag).component(component);
            if let Some(el) = element {
                diag = diag.element(el);
            }
            diag.into()
        }
        other => other,
    }
}

fn parse_attr_parts(
    component: &str,
    element: &str,
    attr_name: &str,
    value: &str,
) -> Result<Option<Vec<CompiledAttrPart>>> {
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut last = 0;
    let mut dynamic_found = false;
    let mut parts = Vec::new();

    while i < len {
        if i + 2 < len && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            let brace_count = if bytes[i + 2] == b'{' { 3 } else { 2 };
            let end = if brace_count == 3 {
                find_brace_end(value, i + 3, 3)
            } else {
                crate::i18n::binding_end(value, i + 2)
            };

            if let Some(end) = end {
                let expr = value[i + brace_count..end].trim();
                if expr.starts_with('@') {
                    if brace_count == 3 {
                        return Err(disallowed_i18n_raw_error(
                            component,
                            Some(element),
                            Some(attr_name),
                            expr,
                        )
                        .into());
                    }
                    if !crate::i18n::allowed_attribute(attr_name) {
                        return Err(disallowed_i18n_attribute_error(
                            component, element, attr_name, expr,
                        )
                        .into());
                    }
                    let msg = crate::i18n::parse_marker(expr)
                        .map_err(|err| enrich_i18n_error(err, component, Some(element)))?;
                    if last < i {
                        parts.push(CompiledAttrPart::Static(value[last..i].to_string()));
                    }
                    parts.push(CompiledAttrPart::Message(msg));
                    dynamic_found = true;
                    i = end + 2;
                    last = i;
                    continue;
                }
                if !crate::is_valid_binding_path(expr) {
                    return Err(invalid_compiled_binding_error(
                        component,
                        Some(element),
                        Some(attr_name),
                        expr,
                        brace_count == 3,
                    )
                    .into());
                }
                if last < i {
                    parts.push(CompiledAttrPart::Static(value[last..i].to_string()));
                }
                parts.push(CompiledAttrPart::Dynamic(expr.to_string()));
                dynamic_found = true;
                i = end + brace_count;
                last = i;
                continue;
            }
        }

        i += 1;
    }

    if !dynamic_found {
        return Ok(None);
    }

    if last < len {
        parts.push(CompiledAttrPart::Static(value[last..].to_string()));
    }

    Ok(Some(parts))
}

/// Extract `@event` bindings from the opening `<template>` tag.
///
/// Local host events become "root events" (`re` array, target `-1`), while
/// `@document:*` (`-2`) and `@window:*` (`-3`) become global root events
/// emitted into the root section's `eg` table.
fn extract_root_events(component: &str, html: &str) -> Result<RootEvents> {
    let (html, _) = leading_content(html);
    let Some(root) = parse_tag(html) else {
        return Ok(RootEvents::default());
    };
    if root.closing || !root.name.eq_ignore_ascii_case("template") {
        return Ok(RootEvents::default());
    }
    let mut events = RootEvents::default();
    for attr in root.attrs() {
        let Some(raw_event_name) = attr.name.strip_prefix('@') else {
            continue;
        };
        let (kind, base_name, flags) =
            parse_event_target_and_flags(component, Some("template"), raw_event_name)?;
        let Some(raw_value) = attr.value else {
            if kind != EventTargetKind::Local {
                return Err(
                    invalid_event_handler(component, Some("template"), raw_event_name, "").into(),
                );
            }
            continue;
        };
        match parse_event_handler(raw_value) {
            EventHandler::Valid(handler_name, args) => {
                let binding = (base_name.to_string(), handler_name, args, flags);
                match kind.sentinel() {
                    Some(target) => events.global.push((binding, target)),
                    None => events.host.push(binding),
                }
            }
            EventHandler::Invalid(raw) => {
                return Err(invalid_event_handler(
                    component,
                    Some("template"),
                    raw_event_name,
                    &raw,
                )
                .into());
            }
            EventHandler::Empty => {
                if kind != EventTargetKind::Local {
                    return Err(invalid_event_handler(
                        component,
                        Some("template"),
                        raw_event_name,
                        raw_value,
                    )
                    .into());
                }
            }
        }
    }
    Ok(events)
}

// ── Tests ──────────────────────────────────────────────────────────

#[cfg(test)]
mod i18n_tests;
#[cfg(test)]
mod whitespace_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding_plain_text_reuses_owned_buffers() {
        let text = String::from("\n  plain text \n");
        let text_pointer = text.as_ptr();
        let parts = vec![
            CompiledAttrPart::Static(text),
            CompiledAttrPart::Dynamic("label".to_string()),
        ];
        let parts_pointer = parts.as_ptr();
        let decoded = decode_text_parts(parts, false);
        assert_eq!(decoded.as_ptr(), parts_pointer);
        let CompiledAttrPart::Static(text) = &decoded[0] else {
            panic!("expected static text");
        };
        assert_eq!(text, "\n  plain text \n");
        assert_eq!(text.as_ptr(), text_pointer);
    }

    #[test]
    fn source_newline_normalization_handles_mixed_runs() {
        for (input, expected) in [
            ("", ""),
            ("plain\ntext", "plain\ntext"),
            ("\r", "\n"),
            ("\r\n", "\n"),
            ("\r\r\n\r", "\n\n\n"),
            ("a\r\nb\rc\n", "a\nb\nc\n"),
            ("é\r\n中\r🙂", "é\n中\n🙂"),
        ] {
            let mut text = input.to_string();
            normalize_text_newlines(&mut text);
            assert_eq!(text, expected);
        }
    }

    #[test]
    fn boundary_formatting_stays_separate_from_stripped_comments() {
        for text in [
            "plain text",
            "{{label}}",
            "{{{label}}}",
            "<span>{{label}}</span>",
        ] {
            let source = format!("\n<!-- leading -->{text}<!-- trailing -->\n");
            assert_eq!(
                generate_compiled_template("text-comments", &source),
                generate_compiled_template("text-comments", text),
            );
        }
    }

    #[test]
    fn text_run_edges_survive_component_and_block_boundaries() {
        let text = "\n  {{label}}\n ";
        let metadata = generate_compiled_template("text-root", text);
        assert!(metadata.contains(r#"["\n  ",0,"\n "]"#), "{metadata}");
        assert!(metadata.contains(r#""p":["label"]"#), "{metadata}");
        for source in [
            format!("<if condition=\"ready\">{text}</if>"),
            format!("<for each=\"item in items\">{text}</for>"),
        ] {
            let metadata = generate_compiled_template("text-block", &source);
            assert!(metadata.contains(r#"["\n  ",1,"\n "]"#), "{metadata}");
            assert!(metadata.contains(r#""label"]"#), "{metadata}");
        }
    }

    #[test]
    fn text_parts_follow_html_source_newline_rules() {
        let button =
            generate_compiled_template("text-newlines", "<button>\r\n  {{label}}\r</button>");
        assert!(button.contains(r#"["\n  ",0,"\n"]"#), "{button}");
        assert!(button.contains(r#""p":["label"]"#), "{button}");
        for tag in ["pre", "textarea", "listing"] {
            let source = format!("<{tag}>\r\n  {{{{label}}}}\r\n</{tag}>");
            let metadata = generate_compiled_template("text-newlines", &source);
            assert!(metadata.contains(r#"["  ",0,"\n"]"#), "{metadata}");
        }
        let entity =
            generate_compiled_template("text-newlines", "<span>&#13;{{label}}&#10;</span>");
        assert!(entity.contains(r#"["\r",0,"\n"]"#), "{entity}");
    }

    #[test]
    fn boolean_literal_conditions_have_no_state_dependencies() {
        for value in ["true", "false"] {
            let condition = ConditionExpr::identifier(value);
            let mut path_table = reactive_plan::PathTable::default();
            let mut output = String::new();
            condition_plan::emit(&condition, &mut path_table, &mut output);
            assert_eq!(output, format!("[[7,0,{value}],[]]"));
        }
    }

    #[test]
    fn event_arguments_retain_global_and_nested_repeat_state_only() {
        let meta = compile_to_metadata(
            "event-roots",
            concat!(
                "<p>{{serverTitle}}</p>",
                r#"<button @click="{open(selection.id, e, 'literal', 1, true, null)}">Open</button>"#,
                r#"<for each="project in shell.nav.canvas_projects">"#,
                r#"<for each="action in actions">"#,
                r#"<button @click="{open(action.id, project.id)}">Action</button>"#,
                "</for></for>",
            )
            .into(),
            vec![(
                "click".into(),
                "open".into(),
                vec![EventArg::Path("host.id".into())],
                0,
            )],
        )
        .unwrap();
        let plan = hydration_reads::compile("event-roots", &meta).unwrap().plan;
        let roots: Vec<_> = plan
            .roots
            .iter()
            .filter(|root| root.reaches_event)
            .map(|root| root.key.as_str())
            .collect();
        assert_eq!(roots, ["actions", "host", "selection", "shell"]);
    }

    #[test]
    fn noscript_client_metadata_emits_empty_placeholder_without_fallback_bytes() {
        let source = concat!(
            "{{before}}",
            r#"<NOSCRIPT class="fb" data-role="fallback">"#,
            r#"<input name="density" value="docked">"#,
            r#"<style>.dead{color:red}</style><link rel="stylesheet" href="/dead.css">"#,
            r#"<if condition="fallback"><for each="x in hidden"><button w-ref="{bad}" @click="{fake(secret)}">{{hiddenLabel}} &amp;</button></for></if>"#,
            "</NOSCRIPT>",
            "{{after}}",
            r#"<if condition="showAfter"><em>Shown</em></if>"#,
            r#"<button w-ref="{action}" @click="{open()}">{{label}}</button>"#,
        );
        let meta = compile_to_metadata("noscript-fallback", source.into(), Vec::new()).unwrap();
        assert_eq!(
            meta.root.html,
            r#"<NOSCRIPT class="fb" data-role="fallback"></NOSCRIPT><button></button>"#
        );
        assert_eq!(meta.root.events.len(), 1);
        assert_eq!(meta.root.event_targets, [2]);
        assert_eq!(meta.root.refs, [("action".to_string(), 2)]);
        assert_eq!(meta.root.conditionals.len(), 1);
        assert_eq!(
            meta.root
                .condition_slots
                .iter()
                .map(|slot| (slot.parent_index, slot.before_index, slot.order))
                .collect::<Vec<_>>(),
            [(0, 1, 1)]
        );
        assert!(meta.root.repeats.is_empty());
        assert_eq!(meta.blocks.len(), 1);
        assert_eq!(
            meta.root
                .text_runs
                .iter()
                .map(|(slot, _, _)| (slot.parent_index, slot.before_index, slot.order))
                .collect::<Vec<_>>(),
            [(0, 0, 0), (0, 1, 0), (2, 0, 0)]
        );
        assert_eq!(meta.root.ssr_layout.text_successor(0), 1);
        assert_eq!(meta.root.ssr_layout.text_successor(1), 5);
        assert_eq!(meta.root.ssr_layout.text_successor(2), 0);
        let plan = hydration_reads::compile("noscript-fallback", &meta)
            .unwrap()
            .plan;
        let keys: Vec<_> = plan.roots.iter().map(|root| root.key.as_str()).collect();
        assert_eq!(keys, ["after", "before", "label", "showAfter"]);

        let compiled = super::generate_compiled_template("noscript-fallback", source).unwrap();
        assert!(compiled.contains(r#""l":[5,1,1]"#), "{compiled}");
        assert!(!compiled.contains("docked"), "{compiled}");
        assert!(!compiled.contains("&lt;input"), "{compiled}");
        assert!(!compiled.contains("/dead.css"), "{compiled}");
    }

    #[test]
    fn noscript_unclosed_and_fragment_nodes_strip_fallback_body() {
        let meta = compile_to_metadata(
            "noscript-unclosed",
            r#"<p>{{before}}</p><noscript data-unclosed="1"><input name="density" value="docked"><span>trailing"#
                .into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(
            meta.root.html,
            r#"<p></p><noscript data-unclosed="1"></noscript>"#
        );
        assert!(meta.root.events.is_empty());
        assert!(meta.blocks.is_empty());
        assert_eq!(meta.root.text_runs.len(), 1);

        let closed_nodes = parse_fragment_nodes(
            r#"<noscript class="fb"><input name="x"></noscript><span>ok</span>"#,
            &[],
        );
        assert_eq!(closed_nodes.len(), 2);
        match &closed_nodes[0] {
            FragmentNode::Element(el) => {
                assert_eq!(el.tag_name, "noscript");
                assert!(el.children.is_empty());
                assert_eq!(el.attrs.len(), 1);
                assert_eq!(el.attrs[0].name, "class");
                assert_eq!(el.attrs[0].value.as_deref(), Some("fb"));
            }
            _ => panic!("expected noscript element"),
        }

        let unclosed_nodes = parse_fragment_nodes(r#"<noscript class="fb"><input name="x">"#, &[]);
        assert_eq!(unclosed_nodes.len(), 1);
        match &unclosed_nodes[0] {
            FragmentNode::Element(el) => {
                assert_eq!(el.tag_name, "noscript");
                assert!(el.children.is_empty());
            }
            _ => panic!("expected unclosed noscript element"),
        }
    }

    #[test]
    fn svg_noscript_preserves_descendants_while_html_integration_points_strip() {
        let source = concat!(
            r#"<svg viewBox="0 0 100 100">"#,
            r#"<noscript class="svg-ns">"#,
            r#"<g w-ref="{group}" @click="{select()}">"#,
            "<text>{{label}}</text>",
            r#"<if condition="show"><rect width="10" height="10" /></if>"#,
            "</g>",
            "</noscript>",
            r#"<if condition="condInSvg">"#,
            r#"<noscript><circle w-ref="{dot}" @click="{ping()}" cx="5" cy="5" r="4" /></noscript>"#,
            "</if>",
            "<foreignObject>",
            r#"<noscript data-fo="1"><input name="density" value="docked"><button @click="{fake()}">{{hidden}}</button></noscript>"#,
            r#"<span class="after">{{after}}</span>"#,
            "</foreignObject>",
            "</svg>",
            r#"<noscript><input name="outside" value="html-fallback"></noscript>"#,
        );
        let meta = compile_to_metadata("svg-noscript", source.into(), Vec::new()).unwrap();
        assert_eq!(
            meta.root.html,
            concat!(
                r#"<svg viewBox="0 0 100 100">"#,
                r#"<noscript class="svg-ns"><g><text></text></g></noscript>"#,
                r#"<foreignObject><noscript data-fo="1"></noscript><span class="after"></span></foreignObject>"#,
                "</svg>",
                "<noscript></noscript>",
            )
        );
        assert_eq!(meta.root.events.len(), 1);
        assert_eq!(meta.root.events[0].1, "select");
        assert_eq!(meta.root.event_targets, [3]);
        assert_eq!(meta.root.refs, [("group".to_string(), 3)]);
        assert_eq!(meta.root.text_runs.len(), 2);
        assert_eq!(meta.root.text_runs[0].0.parent_index, 4);
        assert_eq!(meta.root.text_runs[1].0.parent_index, 7);

        assert_eq!(meta.blocks.len(), 2);
        assert_eq!(meta.blocks[0].html, r#"<rect width="10" height="10" />"#);
        assert_eq!(
            meta.blocks[1].html,
            r#"<noscript><circle cx="5" cy="5" r="4" /></noscript>"#
        );
        assert_eq!(meta.blocks[1].events.len(), 1);
        assert_eq!(meta.blocks[1].events[0].1, "ping");
        assert_eq!(meta.blocks[1].event_targets, [2]);
        assert_eq!(meta.blocks[1].refs, [("dot".to_string(), 2)]);

        let plan = hydration_reads::compile("svg-noscript", &meta)
            .unwrap()
            .plan;
        let keys: Vec<_> = plan.roots.iter().map(|root| root.key.as_str()).collect();
        assert_eq!(keys, ["after", "condInSvg", "label", "show"]);

        let svg_nodes =
            parse_fragment_nodes("<svg><noscript><g><circle /></g></noscript></svg>", &[]);
        assert_eq!(svg_nodes.len(), 1);
        match &svg_nodes[0] {
            FragmentNode::Element(svg) => {
                assert_eq!(svg.tag_name, "svg");
                assert_eq!(svg.children.len(), 1);
                match &svg.children[0] {
                    FragmentNode::Element(ns) => {
                        assert_eq!(ns.tag_name, "noscript");
                        assert_eq!(ns.children.len(), 1);
                    }
                    _ => panic!("expected svg noscript element"),
                }
            }
            _ => panic!("expected svg element"),
        }
    }

    #[test]
    fn mathml_and_nested_foreign_integration_points_scope_noscript_stripping() {
        let source = concat!(
            "<math>",
            "<mrow><noscript><mi>{{sym}}</mi></noscript></mrow>",
            r#"<mtext><noscript><input name="mtext-fb"></noscript></mtext>"#,
            r#"<annotation-xml encoding="text/html"><noscript><input name="html-ann"></noscript></annotation-xml>"#,
            r#"<annotation-xml encoding="application/mathml+xml"><noscript><mn>{{num}}</mn></noscript></annotation-xml>"#,
            "</math>",
            "<svg>",
            r#"<desc><noscript><input name="desc-fb"></noscript></desc>"#,
            r#"<title><noscript><input name="title-fb"></noscript></title>"#,
            r#"<foreignObject><svg><noscript><rect @click="{nested()}" /></noscript></svg></foreignObject>"#,
            "</svg>",
        );
        let meta = compile_to_metadata("foreign-noscript", source.into(), Vec::new()).unwrap();
        assert_eq!(
            meta.root.html,
            concat!(
                "<math>",
                "<mrow><noscript><mi></mi></noscript></mrow>",
                "<mtext><noscript></noscript></mtext>",
                r#"<annotation-xml encoding="text/html"><noscript></noscript></annotation-xml>"#,
                r#"<annotation-xml encoding="application/mathml+xml"><noscript><mn></mn></noscript></annotation-xml>"#,
                "</math>",
                "<svg>",
                "<desc><noscript></noscript></desc>",
                "<title><noscript></noscript></title>",
                "<foreignObject><svg><noscript><rect /></noscript></svg></foreignObject>",
                "</svg>",
            )
        );
        assert_eq!(meta.root.text_runs.len(), 2);
        assert_eq!(meta.root.events.len(), 1);
        assert_eq!(meta.root.events[0].1, "nested");
    }

    #[test]
    fn annotation_xml_decodes_character_references_for_noscript_stripping() {
        let source = concat!(
            "<math>",
            r#"<annotation-xml encoding="text&#47;html"><noscript><mn>{{a}}</mn></noscript></annotation-xml>"#,
            r#"<annotation-xml encoding="TEXT&#x2f;HTML"><noscript><mn>{{b}}</mn></noscript></annotation-xml>"#,
            r#"<annotation-xml encoding="text&sol;html"><noscript><mn>{{c}}</mn></noscript></annotation-xml>"#,
            r#"<annotation-xml encoding="application&#47;xhtml&#43;xml"><noscript><mn>{{d}}</mn></noscript></annotation-xml>"#,
            r#"<annotation-xml encoding="application&#47;mathml&#43;xml"><noscript><mn>{{kept}}</mn></noscript></annotation-xml>"#,
            "</math>",
        );
        let meta =
            compile_to_metadata("encoded-annotation-xml", source.into(), Vec::new()).unwrap();
        assert_eq!(
            meta.root.html,
            concat!(
                "<math>",
                r#"<annotation-xml encoding="text&#47;html"><noscript></noscript></annotation-xml>"#,
                r#"<annotation-xml encoding="TEXT&#x2f;HTML"><noscript></noscript></annotation-xml>"#,
                r#"<annotation-xml encoding="text&sol;html"><noscript></noscript></annotation-xml>"#,
                r#"<annotation-xml encoding="application&#47;xhtml&#43;xml"><noscript></noscript></annotation-xml>"#,
                r#"<annotation-xml encoding="application&#47;mathml&#43;xml"><noscript><mn></mn></noscript></annotation-xml>"#,
                "</math>",
            )
        );
        assert_eq!(meta.root.text_runs.len(), 1);
        assert_eq!(meta.root.text_runs[0].0.parent_index, 12);
        assert!(is_html_annotation_encoding("text&#00047;html"));
        assert!(is_html_annotation_encoding("text&#47html"));

        // Verify the fragment parser pass decodes entities directly too.
        let nodes = parse_fragment_nodes(
            r#"<math><annotation-xml encoding="text&#47;html"><noscript><mn>1</mn></noscript></annotation-xml></math>"#,
            &[],
        );
        let FragmentNode::Element(math) = &nodes[0] else {
            panic!("expected math element");
        };
        let FragmentNode::Element(ann) = &math.children[0] else {
            panic!("expected annotation-xml element");
        };
        let FragmentNode::Element(ns) = &ann.children[0] else {
            panic!("expected noscript element");
        };
        assert!(ns.children.is_empty());
    }

    #[test]
    fn dynamic_annotation_xml_encoding_rejects_nested_noscript_and_allows_other_content() {
        // Dynamic encoding without `<noscript>` stays valid (matching foreign-content fixture).
        let valid = concat!(
            "<math>",
            r#"<annotation-xml encoding="{{encoding}}">"#,
            r##"<if condition="show"><a href="#ctx">{{label}}</a></if>"##,
            r#"<math><noscript><mn>{{num}}</mn></noscript></math>"#,
            r#"<annotation-xml encoding="text/html"><noscript><input name="x"></noscript></annotation-xml>"#,
            "</annotation-xml>",
            "</math>",
        );
        let meta = compile_to_metadata("dynamic-ann-ok", valid.into(), Vec::new()).unwrap();
        assert!(meta
            .root
            .html
            .contains("<math><noscript><mn></mn></noscript></math>"));
        assert!(meta.root.html.contains(
            r#"<annotation-xml encoding="text/html"><noscript></noscript></annotation-xml>"#
        ));

        // Direct, conditional, self-closing, and named-repeat `<noscript>` inside
        // dynamically encoded `<annotation-xml>` must fail with an actionable diagnostic.
        for source in [
            r#"<math><annotation-xml encoding="{{encoding}}"><noscript><mn>{{num}}</mn></noscript></annotation-xml></math>"#,
            r#"<math><annotation-xml encoding="text/{{sub}}"><if condition="show"><noscript><mn>{{num}}</mn></noscript></if></annotation-xml></math>"#,
            r#"<math><annotation-xml encoding="{{encoding}}"><noscript/></annotation-xml></math>"#,
            r#"<math><annotation-xml encoding="{{encoding}}"><for id="shared" each="item in items" /></annotation-xml></math><div><for id="shared" each="item in items"><noscript><mn>{{item}}</mn></noscript></for></div>"#,
        ] {
            let Err(crate::ParserError::Template(diagnostic)) =
                compile_to_metadata("dynamic-ann-err", source.into(), Vec::new())
            else {
                panic!("expected diagnostic error for {source}");
            };
            assert_eq!(
                diagnostic.error_code(),
                Some(codes::DYNAMIC_ANNOTATION_XML_NOSCRIPT),
                "{source}"
            );
            assert!(diagnostic.help_text().is_some(), "{source}");
            assert!(diagnostic.position_line_column().is_some(), "{source}");
        }
    }

    #[test]
    fn self_closing_html_noscript_strips_fallback_while_foreign_noscript_stays_self_closing() {
        let source = concat!(
            r#"<noscript class="sc-fb" /><input name="density" value="docked"><button @click="{fake()}">{{hidden}}</button></noscript>"#,
            r#"<span class="after">{{after}}</span>"#,
            "<svg>",
            r#"<noscript class="svg-sc" /><rect @click="{ping()}" width="10" height="10" />"#,
            "<foreignObject>",
            r#"<noscript data-fo-sc="1"/><input name="fo-dead"></noscript>"#,
            r#"<em class="fo-after">{{foAfter}}</em>"#,
            "</foreignObject>",
            "</svg>",
            r#"<math><mrow><noscript/><mn>{{num}}</mn></mrow></math>"#,
        );
        let meta = compile_to_metadata("self-closing-noscript", source.into(), Vec::new()).unwrap();
        assert_eq!(
            meta.root.html,
            concat!(
                r#"<noscript class="sc-fb"></noscript>"#,
                r#"<span class="after"></span>"#,
                "<svg>",
                r#"<noscript class="svg-sc" /><rect width="10" height="10" />"#,
                "<foreignObject>",
                r#"<noscript data-fo-sc="1"></noscript>"#,
                r#"<em class="fo-after"></em>"#,
                "</foreignObject>",
                "</svg>",
                "<math><mrow><noscript /><mn></mn></mrow></math>",
            )
        );
        assert_eq!(meta.root.events.len(), 1);
        assert_eq!(meta.root.events[0].1, "ping");
        assert_eq!(meta.root.event_targets, [5]);
        assert_eq!(meta.root.text_runs.len(), 3);

        // Unclosed HTML `<noscript/>` consumes trailing raw text through EOF.
        let unclosed = compile_to_metadata(
            "self-closing-unclosed",
            r#"<p>{{before}}</p><noscript data-sc="1"/><input name="x"><span>dead</span>"#.into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(
            unclosed.root.html,
            r#"<p></p><noscript data-sc="1"></noscript>"#
        );
        assert_eq!(unclosed.root.text_runs.len(), 1);

        // Verify `parse_fragment_nodes` directly on both HTML and foreign `<noscript/>`.
        let html_nodes = parse_fragment_nodes(
            r#"<noscript class="fb" /><input name="x"></noscript><span>ok</span>"#,
            &[],
        );
        assert_eq!(html_nodes.len(), 2);
        let FragmentNode::Element(ns) = &html_nodes[0] else {
            panic!("expected html noscript");
        };
        assert_eq!(ns.tag_name, "noscript");
        assert!(!ns.self_closing);
        assert!(ns.children.is_empty());

        let svg_nodes = parse_fragment_nodes("<svg><noscript/><rect /></svg>", &[]);
        let FragmentNode::Element(svg) = &svg_nodes[0] else {
            panic!("expected svg");
        };
        assert_eq!(svg.children.len(), 2);
        let FragmentNode::Element(svg_ns) = &svg.children[0] else {
            panic!("expected svg noscript");
        };
        assert!(svg_ns.self_closing);
        let FragmentNode::Element(rect) = &svg.children[1] else {
            panic!("expected rect sibling after svg noscript");
        };
        assert_eq!(rect.tag_name, "rect");
    }

    #[test]
    fn condition_roots_exclude_literals_and_preserve_path_order() {
        let payload = generate_compiled_template_payload(
            "condition-roots",
            r#"<if condition="true && !false && count > limits.max && ready"><span>Ready</span></if>"#,
        );
        assert_eq!(payload.navigation_roots, ["ready", "count", "limits"]);
    }

    #[test]
    fn observed_attributes_are_derived_only_for_regular_ascii_roots() -> crate::Result<()> {
        let regular = super::generate_compiled_template(
            "regular-roots",
            "<span>{{displayValue}} {{title}} {{dataURL}}</span>",
        )?;
        assert!(
            regular.contains(r#""tr":["displayValue","title","dataURL"]"#),
            "{regular}"
        );
        assert!(regular.contains(r#""v":8"#), "{regular}");
        assert!(!regular.contains(r#""ta":"#), "{regular}");
        let irregular = super::generate_compiled_template(
            "irregular-roots",
            "<span>{{displayValue}} {{readOnly}}</span>",
        )?;
        assert!(
            irregular.contains(r#""ta":["display-value","readonly"]"#),
            "{irregular}"
        );
        assert!(irregular.contains(r#""v":8"#), "{irregular}");
        Ok(())
    }

    #[test]
    fn condition_plans_encode_truthiness_and_short_circuit_across_bindings() {
        let payload = generate_compiled_template_payload(
            "collection-check",
            concat!(
                "<if condition=\"items\"><span>items</span></if>",
                "<if condition=\"!actions.trailing\"><span>empty</span></if>",
                "<if condition=\"ready && record\"><span>record</span></if>",
                "<input ?disabled=\"{{items.length}}\">",
            ),
        );
        let json = payload.template_json;
        assert!(json.contains(r#"[[0],[0]]"#), "{json}");
        assert!(json.contains(r#"[[0],[1]]"#), "{json}");
        assert!(json.contains(r#"[[1],[2]]"#), "{json}");
        assert!(
            json.contains(r#"[[0,0,false,-2,-1,0,1,false,0,-1],[3,4]]"#),
            "{json}"
        );
        assert!(
            json.contains(
                r#""p":[["items","length"],"items",["actions","trailing"],"record","ready"]"#
            ),
            "{json}"
        );
    }

    #[test]
    fn literal_and_comparison_plans_need_no_function_table() {
        let no_conditions = generate_compiled_template_payload("plain-check", "<p>static</p>");
        assert!(!no_conditions.template_json.contains(r#""c":"#));
        let payload = generate_compiled_template_payload(
            "predicate-check",
            concat!(
                "<if condition=\"true\"><span>true</span></if>",
                "<if condition=\"count > 0\"><span>positive</span></if>",
            ),
        );
        assert!(payload.template_json.contains(r#"[[7,0,true],[]]"#));
        assert!(payload.template_json.contains(r#"[[1,0,0],[0]]"#));
        assert!(payload.template_json.contains(r#""p":["count"]"#));
    }

    #[test]
    fn component_metadata_erases_boundary_directive_tags() {
        let source = concat!(
            "<template shadowrootmode=\"open\">",
            "<boundary name=\"ready\" key=\"item.id\"><span>{{label}}</span></boundary>",
            "</template>",
        );
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);
        assert_eq!(
            stripped,
            "<template shadowrootmode=\"open\"><span>{{label}}</span></template>"
        );
        let metadata = generate_compiled_template("my-card", &stripped);
        assert!(!metadata.contains("<boundary"));
        assert!(!metadata.contains("</boundary>"));
    }

    #[test]
    fn boundary_directive_tags_preserve_style_content_strings() {
        let source = r#"<style>.card::before { content: "<boundary name='css'>literal</boundary>"; }</style>"#;
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);

        assert!(matches!(&stripped, Cow::Borrowed(_)));
        assert_eq!(stripped, source);
    }

    #[test]
    fn boundary_directive_tags_preserve_script_strings() {
        let source =
            r#"<script>const marker = '<boundary name="script">literal</boundary>';</script>"#;
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);

        assert!(matches!(&stripped, Cow::Borrowed(_)));
        assert_eq!(stripped, source);
    }

    #[test]
    fn boundary_directive_tags_preserve_quoted_attribute_values() {
        let source = r#"<div data-double="<boundary name='double' data-end='>'></boundary>" data-single='<boundary name="single" data-end=">"></boundary>'></div>"#;
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);

        assert!(matches!(&stripped, Cow::Borrowed(_)));
        assert_eq!(stripped, source);
    }

    #[test]
    fn boundary_directive_tags_preserve_parser_raw_text_and_rcdata() {
        let source = concat!(
            "<textarea><boundary name=\"textarea\">literal</boundary></textarea>",
            "<title><boundary name=\"title\">literal</boundary></title>",
            "<xmp><boundary name=\"xmp\">literal</boundary></xmp>",
            "<iframe><boundary name=\"iframe\">literal</boundary></iframe>",
            "<noembed><boundary name=\"noembed\">literal</boundary></noembed>",
            "<noframes><boundary name=\"noframes\">literal</boundary></noframes>",
            "<noscript><boundary name=\"noscript\">literal</boundary></noscript>",
            "<plaintext><boundary name=\"plaintext\">literal</boundary></plaintext>",
        );
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);

        assert!(matches!(&stripped, Cow::Borrowed(_)));
        assert_eq!(stripped, source);
    }

    #[test]
    fn boundary_directive_tags_preserve_comments_and_near_matches() {
        let source = concat!(
            "<!-- <boundary name=\"comment\">literal</boundary> -->",
            "<p>&lt;boundary&gt; is text</p>",
            "<boundary-ish>near match</boundary-ish>",
            "<Boundary>case-sensitive near match</Boundary>",
            "< boundary>spaced near match</ boundary>",
            "<boundary",
        );
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);

        assert!(matches!(&stripped, Cow::Borrowed(_)));
        assert_eq!(stripped, source);
    }

    #[test]
    fn component_metadata_boundary_directive_tags_erase_real_wrapper_only() {
        let source = concat!(
            "<template shadowrootmode=\"open\">",
            "<boundary name=\"ready\">",
            r#"<style>.x::before { content: "<boundary>style</boundary>"; }</style>"#,
            r#"<script>const marker = '<boundary>script</boundary>';</script>"#,
            r#"<div data-marker="<boundary>attribute</boundary>">child</div>"#,
            "</boundary>",
            "</template>",
        );
        let expected = concat!(
            "<template shadowrootmode=\"open\">",
            r#"<style>.x::before { content: "<boundary>style</boundary>"; }</style>"#,
            r#"<script>const marker = '<boundary>script</boundary>';</script>"#,
            r#"<div data-marker="<boundary>attribute</boundary>">child</div>"#,
            "</template>",
        );
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);

        assert_eq!(stripped, expected);
        let metadata = generate_compiled_template("my-card", &stripped);
        assert_eq!(metadata.matches("<boundary>").count(), 3);
        assert_eq!(metadata.matches("</boundary>").count(), 3);
        assert!(!metadata.contains("ready"));
    }

    #[test]
    fn component_metadata_strips_boundary_fallback_while_preserving_unrelated_fallback() {
        let source = concat!(
            "<section>",
            r#"<boundary name="ready" defer>"#,
            r#"<fallback><div class="skel">Loading {{placeholder}}</div></fallback>"#,
            "<span>{{label}}</span>",
            "</boundary>",
            "<fallback>keep-outside</fallback>",
            "</section>",
        );
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);
        assert_eq!(
            stripped.as_ref(),
            "<section><span>{{label}}</span><fallback>keep-outside</fallback></section>"
        );
        let metadata = generate_compiled_template("test-fallback-strip", &stripped);
        assert!(!metadata.contains("placeholder"));
        assert!(metadata.contains("label"));

        // Case-insensitive closing `</FALLBACK>` must also terminate skipping cleanly.
        let mixed_case = concat!(
            "<section>",
            r#"<boundary name="ready" defer>"#,
            "<fallback>Loading</FALLBACK>",
            "<span>{{label}}</span>",
            "</boundary>",
            "<p>after</p>",
            "</section>",
        );
        let stripped_mixed = WebUIParserPlugin::strip_boundary_directive_tags(mixed_case);
        assert_eq!(
            stripped_mixed.as_ref(),
            "<section><span>{{label}}</span><p>after</p></section>"
        );
    }

    #[test]
    fn component_metadata_strips_boundary_after_self_closing_svg_title() {
        let source = concat!(
            r#"<svg><title/></svg>"#,
            r#"<boundary name="panel"><p>body</p></boundary>"#,
            r#"<svg><foreignObject><textarea><boundary name="literal"></textarea></foreignObject></svg>"#,
        );
        let expected = concat!(
            r#"<svg><title/></svg>"#,
            r#"<p>body</p>"#,
            r#"<svg><foreignObject><textarea><boundary name="literal"></textarea></foreignObject></svg>"#,
        );
        let stripped = WebUIParserPlugin::strip_boundary_directive_tags(source);
        assert_eq!(stripped, expected);
    }

    /// Test helper: compile a template and unwrap. The vast majority of tests
    /// exercise valid templates; tests that assert on authoring errors call
    /// [`super::generate_compiled_template`] directly and inspect the `Result`.
    #[allow(clippy::disallowed_methods)]
    pub(super) fn generate_compiled_template(tag_name: &str, html_content: &str) -> String {
        super::generate_compiled_template(tag_name, html_content).expect("valid template compiles")
    }

    #[allow(clippy::disallowed_methods)]
    fn generate_compiled_template_payload(
        tag_name: &str,
        html_content: &str,
    ) -> CompiledTemplatePayload {
        super::generate_compiled_template_with_root_source(
            html_content,
            html_content,
            super::TemplatePayloadOptions {
                owner: tag_name,
                shadow_dom: false,
                emit_static_host: false,
                compile_hydration_reads: false,
            },
        )
        .expect("valid template compiles")
    }

    /// Test helper: build a `Component` with no client-module source.
    fn test_component(
        tag_name: &str,
        html_content: &str,
        css_content: Option<&str>,
        is_client_owned: bool,
    ) -> Component {
        Component {
            tag_name: tag_name.to_string(),
            html_content: html_content.to_string(),
            css_content: css_content.map(str::to_string),
            css_definitions: Vec::new(),
            css_fallback_chains: Vec::new(),
            is_client_owned,
            script_path: None,
        }
    }

    #[test]
    fn client_cache_dependencies_follow_compiled_edges_not_source_text() {
        let mut parser = crate::HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
        for (tag, html) in [
            (
                "x-parent",
                concat!(
                    r#"<if condition="show"><x-child></x-child></if>"#,
                    r#"<for each="item in items"><x-leaf></x-leaf></for>"#,
                    r#"<x-leaf></x-leaf>"#,
                    r#"<div data-example="<x-grandchild>"></div>"#,
                    r#"<route path="/other" component="x-route" exact />"#,
                ),
            ),
            ("x-child", "<x-grandchild></x-grandchild>"),
            ("x-grandchild", "<p>Grandchild</p>"),
            ("x-leaf", "<span>Leaf</span>"),
            ("x-route", "<p>Route</p>"),
        ] {
            parser
                .component_registry_mut()
                .register_component(crate::ComponentRegistration::new(tag, html, None, false))
                .expect("component registration");
        }
        parser
            .parse("index.html", "<x-parent></x-parent>")
            .expect("entry parsing");
        let ParserPluginArtifacts::ComponentTemplates(templates) =
            parser.take_plugin_artifacts().expect("client artifacts")
        else {
            panic!("expected WebUI templates");
        };
        let metadata = |tag: &str| {
            templates
                .iter()
                .find(|template| template.tag_name == tag)
                .expect("compiled component")
                .template_json
                .as_str()
        };
        assert!(metadata("x-parent").contains(r#""v":8"#));
        assert!(metadata("x-parent").contains(r#""d":["x-child","x-leaf"]"#));
        assert!(metadata("x-child").contains(r#""d":["x-grandchild"]"#));
        assert!(metadata("x-leaf").contains(r#""v":8"#));
        assert!(!metadata("x-leaf").contains(r#""d":"#));
    }

    #[test]
    fn component_render_policy_is_encoded_in_template_metadata() {
        let mut plugin = WebUIParserPlugin::new();
        let component = test_component(
            "lazy-card",
            r#"<template w-render="lazy" w-reserve-block-size="18rem"><p>hi</p></template>"#,
            None,
            true,
        );
        plugin
            .register_component_template(
                "lazy-card",
                &component,
                r#"<template shadowrootmode="open"><p>hi</p></template>"#,
            )
            .expect("component registration");

        let templates = plugin
            .take_component_templates()
            .expect("template compilation");
        assert_eq!(templates.len(), 1);
        assert!(templates[0].template_json.contains(r#","wp":2"#));
        assert!(!templates[0].template_json.contains("w-render"));
        assert!(!templates[0].template_json.contains("w-reserve-block-size"));
    }

    #[test]
    fn interaction_policy_is_encoded_in_metadata_and_artifact() {
        let mut plugin = WebUIParserPlugin::new();
        let component = test_component(
            "interaction-shell",
            r#"<template w-hydrate="interaction"><button>Open</button></template>"#,
            None,
            true,
        );
        plugin
            .register_component_template("interaction-shell", &component, "<button>Open</button>")
            .expect("component registration");

        let templates = plugin
            .take_component_templates()
            .expect("template compilation");
        assert!(templates[0].template_json.contains(r#","wp":3"#));
        assert!(!templates[0].template_json.contains("w-hydrate"));
    }

    #[test]
    fn combined_render_interaction_policy_is_encoded_once() {
        let mut plugin = WebUIParserPlugin::new();
        let component = test_component(
            "interaction-panel",
            concat!(
                r#"<template w-render="lazy" w-reserve-block-size="18rem" "#,
                r#"w-hydrate="interaction"><button>Open</button></template>"#,
            ),
            None,
            true,
        );
        plugin
            .register_component_template("interaction-panel", &component, "<button>Open</button>")
            .expect("component registration");

        let templates = plugin
            .take_component_templates()
            .expect("template compilation");
        assert!(templates[0].template_json.contains(r#","wp":4"#));
        assert!(!templates[0].template_json.contains("w-render"));
        assert!(!templates[0].template_json.contains("w-hydrate"));
    }

    fn assert_no_client_markers(result: &str) {
        assert!(!result.contains("<!--t:"), "text markers should be removed");
        assert!(
            !result.contains("<!--c:"),
            "conditional markers should be removed"
        );
        assert!(
            !result.contains("<!--r:"),
            "repeat markers should be removed"
        );
        assert!(
            !result.contains("data-w-b-"),
            "attribute binding markers should be removed"
        );
        assert!(
            !result.contains("data-w-c-"),
            "attribute binding range markers should be removed"
        );
        assert!(
            !result.contains("data-ev="),
            "event markers should be removed"
        );
    }

    #[test]
    fn test_skip_event_attributes() {
        let mut plugin = WebUIParserPlugin::new();
        assert_eq!(plugin.classify_attribute("@click"), AttributeAction::Skip);
        assert_eq!(plugin.classify_attribute("@keydown"), AttributeAction::Skip);
        assert_eq!(plugin.classify_attribute("key"), AttributeAction::Skip);
        assert_eq!(plugin.classify_attribute("data-key"), AttributeAction::Keep);
        assert_eq!(plugin.classify_attribute("w-ref"), AttributeAction::Skip);
        assert_eq!(plugin.classify_attribute("class"), AttributeAction::Keep);
    }

    #[test]
    fn test_metadata_has_text_bindings() {
        let result = generate_compiled_template("my-comp", "<h1>{{title}}</h1>");
        assert_no_client_markers(&result);
        assert!(result.contains(r#""h":"<h1></h1>""#));
        assert!(result.contains(r#""p":["title"]"#));
        assert!(result.contains(r#","tx":[[[1,0],[0]]]"#));
        assert!(!result.contains("{{"));
    }

    #[test]
    fn test_metadata_emits_template_roots_and_observed_attrs() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<h1>{{displayValue}}</h1><input ?readonly="{{readOnly}}" />"#,
        );

        assert!(result.contains(r#","tr":["displayValue","readOnly"]"#));
        assert!(result.contains(r#","ta":["display-value","readonly"]"#));
    }

    #[test]
    fn single_root_plan_requires_complete_flat_binding_coverage() {
        for template in [
            "<span>{{value.name}} {{value.label}}</span>",
            r#"<input value="{{value.name}}" ?disabled="{{!value.ready}}" />"#,
            r#"<span title="Hello {{value.name}}">{{{value.html}}}</span>"#,
            r#"<button ?disabled="{{value.count > 2 && value.active}}">{{value.label}}</button>"#,
        ] {
            let result = generate_compiled_template("test-plan", template);
            assert!(
                result.contains(r#","dp":{"value":"#),
                "{template}: {result}"
            );
            assert!(!result.contains(r#","rp":"#), "{template}: {result}");
            assert!(
                result.contains(r#","tr":["value"]"#),
                "{template}: {result}"
            );
        }
        let static_result = generate_compiled_template("test-plan", "<span>Static</span>");
        assert!(!static_result.contains(r#","dp":"#), "{static_result}");
        let multi_result =
            generate_compiled_template("test-plan", "<span>{{first}} {{second}}</span>");
        assert!(
            multi_result.contains(r#","dp":{"first":[0],"second":[0]}"#),
            "{multi_result}"
        );
    }

    #[test]
    fn test_metadata_excludes_repeat_scope_roots() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><p>{{item.title}} {{heading}}</p></for>"#,
        );
        assert!(result.contains(r#","tr":["items","heading"]"#));
    }

    #[test]
    fn test_metadata_strips_html_comments_without_processing_bindings() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<!-- {{title}} @click="{bad()}" --><div>hello</div>"#,
        );

        assert_no_client_markers(&result);
        assert!(result.contains(r#""h":"<div>hello</div>""#));
        assert!(!result.contains("title"));
        assert!(!result.contains("@click"));
        assert!(!result.contains("-->"));
    }

    #[test]
    fn test_metadata_strips_style_comments_without_processing_bindings() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<style>/* prose {{ignored}} */ .x { color: {{color}}; } /*! @license {{kept}} */</style>"#,
        );

        assert_no_client_markers(&result);
        assert!(!result.contains("ignored"));
        assert!(result.contains(r#"["color"]"#));
        assert!(!result.contains(r#"[["kept"]]"#));
        assert!(result.contains("/*! @license {{kept}} */"));
    }

    #[test]
    fn test_metadata_processes_style_signal_comments() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<style>:root{/*{{{tokens.light}}}*/}</style>"#,
        );

        assert_no_client_markers(&result);
        assert!(
            result.contains(r#","tx":[[[1,0],[":root{",0,"}"]]]"#),
            "raw CSS stays an ordinary text binding: {result}"
        );
        assert!(result.contains(r#""p":[["tokens","light"]]"#), "{result}");
        assert!(!result.contains("/*"));
        assert!(!result.contains("*/"));
    }

    #[test]
    fn test_metadata_keeps_legal_style_comment_with_html_like_tag_as_raw_text() {
        let result = generate_compiled_template(
            "my-component",
            r#"<style>:host { display: block; }/*! @license The <my-component> element. */.container { padding: 16px; }</style><div>hello</div>"#,
        );

        assert_no_client_markers(&result);
        assert!(result.contains("@license The <my-component> element."));
        assert!(!result.contains("</my-component>"));
        assert!(result.contains("</style><div>hello</div>"));
    }

    #[test]
    fn test_metadata_keeps_marker_like_text_in_legal_style_comment_literal() {
        let result = generate_compiled_template(
            "my-component",
            r#"<p>{{title}}</p><style>/*! @license <!--t:0--> */.x { color: red; }</style>"#,
        );

        assert!(result.contains("<!--t:0-->"));
        assert!(result.contains(
            r#""h":"<p></p><style>/*! @license <!--t:0--> */.x { color: red; }</style>""#
        ));
        assert!(result.contains(r#","tx":[[[1,0],[0]]]"#));
        assert!(result.contains(r#""p":["title"]"#));
        assert!(!result.contains(r#"[[[1],0],"#));
    }

    #[test]
    fn test_metadata_keeps_marker_like_style_text_between_real_signal_markers() {
        let result = generate_compiled_template(
            "my-component",
            r#"<style>/*{{first}}*/📚/*! @license <!--t:0--> <my-component> *//*{{{second}}}*/</style><div>done</div>"#,
        );

        assert!(result.contains(r#""p":["first","second"]"#), "{result}");
        assert!(result.contains("📚/*! @license <!--t:0--> <my-component> */"));
        assert!(!result.contains("</my-component>"));
        assert!(result.contains("</style><div>done</div>"));
    }

    #[test]
    fn test_metadata_strips_style_line_comments_without_processing_bindings() {
        let result = generate_compiled_template(
            "my-comp",
            "<style>// {{ignored}}\n.x { color: {{color}}; }\n//! @license {{kept}}</style>",
        );

        assert_no_client_markers(&result);
        assert!(!result.contains("ignored"));
        assert!(result.contains(r#""p":["color"]"#));
        assert!(!result.contains(r#"[["kept"]]"#));
        assert!(result.contains("//! @license {{kept}}"));
    }

    #[test]
    fn test_metadata_has_conditionals() {
        let payload = generate_compiled_template_payload(
            "my-comp",
            r#"<if condition="state == 'done'"><span>yes</span></if>"#,
        );
        let result = payload.template_json;
        assert_no_client_markers(&result);
        assert!(result.contains(r#""c":[[[[3,0,"done"],[0]],0,[0,0]]]"#));
        assert!(result.contains(r#""p":["state"]"#));
        assert!(result.contains("<span>yes</span>"));
        assert!(!result.contains("<if"));
    }

    #[test]
    fn test_metadata_has_conditionals_with_gt_in_condition_attr() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<if condition="count > 0"><span>yes</span></if>"#,
        );
        assert_no_client_markers(&result);
        assert!(
            result.contains(r#","c":["#),
            "conditional metadata expected"
        );
        assert!(result.contains("<span>yes</span>"));
        assert!(!result.contains("<if"));
    }

    #[test]
    fn test_parse_if_block_ignores_close_marker_inside_attr_value() {
        let input = r#"<if condition="count > 0"><div data-note="</if>">yes</div></if>"#;
        let (_, body, consumed) = parse_if_block("test-comp", input.into(), MarkupNamespace::Html)
            .expect("if block should compile")
            .expect("if block should parse");

        assert_eq!(body.html(), r#"<div data-note="</if>">yes</div>"#);
        assert_eq!(consumed, input.len());
    }

    #[test]
    fn test_metadata_emits_first_child_key_path() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><p class="row" key="{{item.id}}">{{item.name}}</p></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"item",0,[0,0],1]]"#), "{result}");
        assert!(
            result.contains(r#""p":["items","id",["item","name"]]"#),
            "{result}"
        );
        assert!(!result.contains("key="));
        assert!(!result.contains(r#""a":[["key","#));
    }

    #[test]
    fn test_metadata_emits_key_from_first_element_inside_if() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><if condition="item.visible"><span key="{{item.id}}">{{item.name}}</span></if></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"item",0,[0,0],1]]"#), "{result}");
        assert!(result.contains(r#""p":["items","id","#), "{result}");
        assert!(!result.contains("key="));
    }

    #[test]
    fn test_metadata_emits_key_on_for_directive_and_multi_node_bodies() {
        let single = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items" key="{{item.id}}"><span>{{item.name}}</span></for>"#,
        );
        assert!(single.contains(r#""r":[[0,"item",0,[0,0],1]]"#), "{single}");
        assert!(
            single.contains(r#""p":["items","id",["item","name"]]"#),
            "{single}"
        );
        assert!(!single.contains("key="));

        // Multi-element body (<dt> + <dd>) and <if>-branched body both work cleanly with <for key="...">
        let pairs = generate_compiled_template(
            "my-comp",
            r#"<dl><for each="entry in entries" key="{{entry.slug}}"><dt>{{entry.term}}</dt><dd>{{entry.def}}</dd></for></dl>"#,
        );
        assert!(pairs.contains(r#""r":[[0,"entry",0,[1,0],1]]"#), "{pairs}");
        assert!(pairs.contains(r#""p":["entries","slug","#), "{pairs}");

        // Duplicate key on both <for> and child fails with INVALID_FOR_KEY
        let dup_err = super::generate_compiled_template(
            "my-comp",
            r#"<for each="item in items" key="{{item.id}}"><span key="{{item.id}}">{{item.name}}</span></for>"#,
        )
        .expect_err("duplicate key on <for> and child must fail");
        let crate::ParserError::Template(diag) = dup_err else {
            panic!("expected template diagnostic");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_KEY));

        // Key on self-closing <for id="..." /> reference fails with INVALID_FOR_KEY
        let ref_err = super::generate_compiled_template(
            "my-comp",
            r#"<for id="node" each="n in tree"><div>{{n.name}}</div><for id="node" each="n in n.children" key="{{n.id}}" /></for>"#,
        )
        .expect_err("key on self-closing <for> reference must fail");
        let crate::ParserError::Template(ref_diag) = ref_err else {
            panic!("expected template diagnostic");
        };
        assert_eq!(ref_diag.error_code(), Some(codes::INVALID_FOR_KEY));

        // Placement parity: `item.$id` and tuple-row `item.0` succeed, while `item.foo-bar` and `item.1abc` fail in both placements.
        for valid in ["{{item.$id}}", "{{item.0}}"] {
            let direct = generate_compiled_template(
                "my-comp",
                &format!(
                    r#"<for each="item in items" key="{valid}"><span>{{{{item.name}}}}</span></for>"#
                ),
            );
            let child = generate_compiled_template(
                "my-comp",
                &format!(
                    r#"<for each="item in items"><span key="{valid}">{{{{item.name}}}}</span></for>"#
                ),
            );
            assert_eq!(direct, child);
        }
        for bad in ["{{item.foo-bar}}", "{{item.1abc}}"] {
            for tpl in [
                format!(
                    r#"<for each="item in items" key="{bad}"><span>{{{{item.name}}}}</span></for>"#
                ),
                format!(
                    r#"<for each="item in items"><span key="{bad}">{{{{item.name}}}}</span></for>"#
                ),
            ] {
                let err = super::generate_compiled_template("my-comp", &tpl)
                    .expect_err("invalid key path must fail identically on <for> and child");
                let crate::ParserError::Template(d) = err else {
                    panic!("expected template diagnostic");
                };
                assert_eq!(d.error_code(), Some(codes::INVALID_FOR_KEY));
            }
        }

        // Leading nested `<for key="...">` belongs to the inner loop across unkeyed/keyed outer loops and `<if>` wrappers.
        for nested in [
            r#"<for each="group in groups"><for each="item in group.items" key="{{item.id}}"><span>{{item.name}}</span></for></for>"#,
            r#"<for each="group in groups" key="{{group.id}}"><for each="item in group.items" key="{{item.id}}"><span>{{item.name}}</span></for></for>"#,
            r#"<for each="group in groups"><if condition="group.open"><for each="item in group.items" key="{{item.id}}"><span>{{item.name}}</span></for></if></for>"#,
        ] {
            let compiled = generate_compiled_template("my-comp", nested);
            assert!(compiled.contains(r#""id""#), "{compiled}");
        }
    }

    #[test]
    fn test_metadata_rejects_key_on_repeat_child_directive() {
        let templates = [
            r#"<for each="item in items"><if key="{{item.id}}" condition="item.visible"><span>{{item.name}}</span></if></for>"#,
            r#"<for each="item in items"><outlet key="{{item.id}}" /></for>"#,
        ];

        for template in templates {
            let err = super::generate_compiled_template("my-comp", template)
                .expect_err("key on a directive must fail compilation");
            let crate::ParserError::Template(diag) = err else {
                panic!("expected template diagnostic");
            };
            assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_KEY));
            assert!(
                diag.to_string().contains("invalid repeat key placement"),
                "expected placement error, got: {diag}"
            );
        }
    }

    #[test]
    fn test_metadata_rejects_nested_for_key_rooted_at_outer_item() {
        let template = r#"<for each="item in items"><for key="{{item.id}}" each="child in item.children"><span>{{child}}</span></for></for>"#;
        let err = super::generate_compiled_template("my-comp", template)
            .expect_err("nested <for key> rooted at outer item must fail compilation");
        let crate::ParserError::Template(diag) = err else {
            panic!("expected template diagnostic");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_KEY));
        let rendered = diag.to_string();
        assert!(
            rendered.contains("child"),
            "expected key-root diagnostic naming inner loop variable `child`, got: {rendered}"
        );
    }

    #[test]
    fn test_metadata_leaves_nested_for_key_with_nested_repeat() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="group in groups"><for each="item in group.items"><span key="{{item.id}}">{{item.name}}</span></for></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"group",0,[0,0]]]"#), "{result}");
        assert!(result.contains(r#""r":[[1,"item",1,[0,0],2]]"#), "{result}");
        assert!(
            result.contains(r#""p":["groups",["group","items"],"id",["item","name"]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_metadata_scopes_key_through_nested_for_if_for_chain() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="group in groups"><for each="section in group.sections"><if condition="section.visible"><for each="item in section.items"><span key="{{item.id}}">{{item.name}}</span></for></if></for></for>"#,
        );

        assert!(result.contains(r#"[0,"group",0,[0,0]]"#), "{result}");
        assert!(result.contains(r#"[1,"section",1,[0,0]]"#), "{result}");
        assert!(result.contains(r#"[3,"item",3,[0,0],4]"#), "{result}");
        assert!(result.contains(r#""p":["groups",["group","sections"],["section","visible"],["section","items"],"id",["item","name"]]"#), "{result}");
        assert!(!result.contains("key="));
    }

    #[test]
    fn test_metadata_treats_data_key_as_ordinary_attribute() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><p data-key="{{item.id}}">{{item.name}}</p></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"item",0,[0,0]]]"#), "{result}");
        assert!(result.contains(r#""a":[["data-key",0,2]]"#), "{result}");
        assert!(
            result.contains(r#""p":["items",["item","name"],["item","id"]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_metadata_emits_empty_path_for_primitive_child_key() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><p key="{{item}}">{{item}}</p></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"item",0,[0,0],1]]"#), "{result}");
        assert!(result.contains(r#""p":["items","","item"]"#), "{result}");
    }

    #[test]
    fn test_metadata_rejects_invalid_first_child_key_path() {
        let err = super::generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><p key="{{item[0]}}">{{item}}</p></for>"#,
        )
        .expect_err("invalid explicit key must fail compilation");

        let crate::ParserError::Template(diag) = err else {
            panic!("expected template diagnostic");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_KEY));
    }

    #[test]
    fn test_metadata_keeps_data_key_alongside_structural_key() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><p key="{{item.id}}" data-key="{{item.label}}">{{item}}</p></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"item",0,[0,0],1]]"#), "{result}");
        assert!(result.contains(r#""a":[["data-key",0,3]]"#), "{result}");
        assert!(
            result.contains(r#""p":["items","id","item",["item","label"]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_metadata_rejects_key_on_later_repeat_child() {
        let err = super::generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><span>{{item.name}}</span><p key="{{item.id}}">{{item.name}}</p></for>"#,
        )
        .expect_err("key on a later child must fail compilation");

        let crate::ParserError::Template(diag) = err else {
            panic!("expected template diagnostic");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_KEY));
    }

    #[test]
    fn test_metadata_rejects_key_outside_repeat() {
        let err =
            super::generate_compiled_template("my-comp", r#"<p key="{{row.id}}">{{row.name}}</p>"#)
                .expect_err("key outside a repeat must fail compilation");

        let crate::ParserError::Template(diag) = err else {
            panic!("expected template diagnostic");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_KEY));
        assert_eq!(
            diag.help_text(),
            Some(
                "place the key attribute on <for> or on the first concrete element rendered by <for>, not on <if> or <outlet>"
            )
        );
    }

    #[test]
    fn test_metadata_finds_key_after_leading_comment() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><!-- row --><p key="{{item.id}}">{{item.name}}</p></for>"#,
        );

        assert!(result.contains(r#""r":[[0,"item",0,[0,0],1]]"#), "{result}");
        assert!(
            result.contains(r#""p":["items","id",["item","name"]]"#),
            "{result}"
        );
        assert!(!result.contains("key="));
    }

    #[test]
    fn test_parse_for_block_ignores_open_marker_inside_attr_value() {
        let input =
            r#"<for each="item in items"><div data-note="<for fake>">{{item.name}}</div></for>"#;
        let parsed = parse_for_block("my-comp", input.into(), MarkupNamespace::Html)
            .expect("for block should be valid")
            .expect("for block should parse");

        assert_eq!(parsed.collection, "items");
        assert_eq!(parsed.item_var, "item");
        assert_eq!(
            parsed.body.html(),
            r#"<div data-note="<for fake>">{{item.name}}</div>"#
        );
        assert_eq!(parsed.consumed, input.len());
    }

    #[test]
    fn test_metadata_has_for_loops_with_gt_in_other_attr() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items" data-note="a > b"><p>{{item.name}}</p></for>"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains("\"items\""));
        assert!(result.contains("\"item\""));
        assert!(!result.contains("<for"));
        assert!(!result.contains("{{item.name}}"));
    }

    #[test]
    fn test_metadata_has_events_unquoted() {
        let result =
            generate_compiled_template("my-comp", r#"<button @click={onClick()}>Go</button>"#);
        assert_no_client_markers(&result);
        assert!(result.contains("\"click\""));
        assert!(result.contains("\"onClick\""));
    }

    #[test]
    fn test_metadata_has_event_path_args() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<button @click="{selectItem(item.id, e, 'ok', 7, true, null)}">Go</button>"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains(r#"["p","item.id"]"#));
        assert!(result.contains(r#"["e"]"#));
        assert!(result.contains(r#"["s","ok"]"#));
        assert!(result.contains(r#"["n",7]"#));
        assert!(result.contains(r#"["b",1]"#));
        assert!(result.contains(r#"["z"]"#));
    }

    #[test]
    fn test_metadata_has_simple_attr_bindings() {
        let result = generate_compiled_template("my-comp", r#"<input title="{{title}}" />"#);
        assert_no_client_markers(&result);
        assert!(result.contains(r#","a":["#));
        assert!(result.contains(r#","ag":[[1,0,1]]"#));
        assert!(result.contains(r#"["title",0,0]"#), "{result}");
        assert!(result.contains(r#""p":["title"]"#), "{result}");
        assert!(!result.contains(r#"title=\"<!--t:"#));
    }

    #[test]
    fn test_metadata_has_native_property_bindings() {
        let result = generate_compiled_template(
            "my-form",
            concat!(
                r#"<input :value="{{name}}" :checked="{{done}}" :indeterminate="{{mixed}}" :read-only="{{locked}}" />"#,
                r#"<textarea :value="{{notes}}"></textarea>"#,
                r#"<select :multiple="{{multi}}"><option :selected="{{choice == 'a'}}">A</option></select>"#,
                r#"<md-checkbox :checked="{{externalChecked}}"></md-checkbox>"#,
            ),
        );
        assert_no_client_markers(&result);
        assert!(result.contains(r#"["value",4,0]"#), "got: {result}");
        assert!(
            result.contains(r#"["checked",5,[[0],[1]]]"#),
            "got: {result}"
        );
        assert!(
            result.contains(r#"["indeterminate",6,[[0],[2]]]"#),
            "got: {result}"
        );
        assert!(
            result.contains(r#"["readOnly",5,[[0],[3]]]"#),
            "got: {result}"
        );
        assert!(result.contains(r#"["value",4,4]"#), "got: {result}");
        assert!(
            result.contains(r#"["multiple",5,[[0],[5]]]"#),
            "got: {result}"
        );
        assert!(
            result.contains(r#"["selected",5,[[3,0,"a"],[6]]]"#),
            "got: {result}"
        );
        assert!(result.contains(r#"["checked",1,7]"#), "got: {result}");
        for root in [
            "name",
            "done",
            "mixed",
            "locked",
            "notes",
            "multi",
            "choice",
            "externalChecked",
        ] {
            assert!(
                result.contains(&format!(r#""{root}""#)),
                "missing root {root} in {result}"
            );
        }
    }

    #[test]
    fn test_metadata_has_template_attr_bindings() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<a href="/product/{{handle}}" class="card {{variant}}">Go</a>"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains(r#","a":["#));
        assert!(result.contains(r#","ag":[[1,0,2]]"#));
        assert!(result.contains(r#"["href",3,["/product/",0]]"#), "{result}");
        assert!(result.contains(r#"["class",3,["card ",1]]"#), "{result}");
        assert!(result.contains(r#""p":["handle","variant"]"#), "{result}");
        assert!(!result.contains(r#"/product/<!--t:"#));
    }

    #[test]
    fn test_metadata_has_boolean_attr_bindings() {
        let payload = generate_compiled_template_payload(
            "my-comp",
            r#"<a ?data-active="{{page == 'dashboard'}}">Go</a>"#,
        );
        let result = payload.template_json;
        assert_no_client_markers(&result);
        assert!(result.contains(r#","a":["#));
        assert!(result.contains(r#","ag":[[1,0,1]]"#));
        assert!(
            result.contains(r#"["data-active",2,[[3,0,"dashboard"],[0]]]"#),
            "{result}"
        );
        assert!(result.contains(r#""p":["page"]"#), "{result}");
    }

    #[test]
    fn test_metadata_has_complex_attr_bindings() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<child-view :config="{{settings}}"></child-view>"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains(r#","a":["#));
        assert!(result.contains(r#","ag":[[1,0,1]]"#));
        assert!(result.contains(r#""config",1,0"#), "{result}");
        assert!(result.contains(r#""p":["settings"]"#), "{result}");
    }

    #[test]
    fn test_w_ref_unquoted_compiles_without_retaining_its_source_attribute() {
        let result = generate_compiled_template("my-comp", r#"<span w-ref={myLabel}>0</span>"#);
        assert!(!result.contains("w-ref"));
        assert!(result.contains(r#""rf":[["myLabel",1]]"#));
    }

    #[test]
    fn test_w_ref_without_braces_is_fatal() {
        let err =
            super::generate_compiled_template("mail-inbox-page", r#"<input w-ref="myInput" />"#)
                .expect_err("non-braced w-ref must fail the build");
        assert!(err.to_string().contains("invalid w-ref binding"));
    }

    #[test]
    fn test_w_ref_error_names_component_and_element() {
        let err =
            super::generate_compiled_template("mail-inbox-page", r#"<input w-ref="myInput" />"#)
                .expect_err("non-braced w-ref must fail the build");
        assert!(err
            .to_string()
            .contains("component <mail-inbox-page> · element <input>"));
    }

    #[test]
    fn test_strips_shadowrootmode() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<template shadowrootmode="open"><p>{{title}}</p></template>"#,
        );
        assert!(!result.contains("shadowrootmode"));
        assert_no_client_markers(&result);
        assert!(result.contains(r#","sd":1"#));
        assert!(result.contains(r#","tx":[[[1,0],[0]]]"#));
        assert!(result.contains(r#""p":["title"]"#));
    }

    #[test]
    fn test_emits_precompiled_shadow_root_options() {
        let delegates_only = generate_compiled_template(
            "my-field",
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus><input></template>"#,
        );
        assert!(delegates_only.contains(r#","sd":{"mode":"open","delegatesFocus":true}"#));
        assert!(!delegates_only.contains("shadowrootdelegatesfocus"));

        let clonable_and_serializable = generate_compiled_template(
            "my-field",
            r#"<template shadowrootmode="open" shadowrootclonable shadowrootserializable><input></template>"#,
        );
        assert!(clonable_and_serializable
            .contains(r#","sd":{"mode":"open","clonable":true,"serializable":true}"#));
        assert!(!clonable_and_serializable.contains("shadowrootclonable"));
        assert!(!clonable_and_serializable.contains("shadowrootserializable"));

        let ref_only = generate_compiled_template(
            "my-field",
            r#"<template shadowrootmode="open" shadowrootreferencetarget="inner-input"><input id="inner-input"></template>"#,
        );
        assert!(ref_only.contains(r#","sd":{"mode":"open","referenceTarget":"inner-input"}"#));
        assert!(!ref_only.contains("shadowrootreferencetarget"));

        let all = generate_compiled_template(
            "my-field",
            r#"<TEMPLATE SHADOWROOTMODE="OPEN" SHADOWROOTDELEGATESFOCUS SHADOWROOTCLONABLE SHADOWROOTSERIALIZABLE SHADOWROOTREFERENCETARGET="a&amp;b"><input id="a&amp;b"></TEMPLATE>"#,
        );
        assert!(all.contains(
            r#","sd":{"mode":"open","delegatesFocus":true,"clonable":true,"serializable":true,"referenceTarget":"a&b"}"#
        ));
    }

    #[test]
    fn test_preserves_ordinary_template_in_light_client_html() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<template data-kind="ordinary"><p>content</p></template>"#,
        );
        assert!(
            result.contains(r#""h":"<template data-kind=\"ordinary\"><p>content</p></template>""#)
        );
        assert!(!result.contains(r#","sd":1"#));
    }

    #[test]
    fn test_shadow_wrapper_matching_is_ascii_case_insensitive() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<TEMPLATE SHADOWROOTMODE="OPEN"><p>content</p></TEMPLATE>"#,
        );
        assert!(result.contains(r#""h":"<p>content</p>""#));
        assert!(!result.contains("SHADOWROOTMODE"));
    }

    #[test]
    fn test_root_template_allows_gt_in_quoted_attr_values() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<template shadowrootmode="open" data-note="a > b" @click="{onClick()}"><p>hi</p></template>"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains(r#""h":"<p>hi</p>""#));
        assert!(result.contains(r#","re":[["click","onClick",[]]]"#));
    }

    #[test]
    fn test_outlet_forms_compile_identically_without_lifting_following_blocks() {
        let self_closing = generate_compiled_template(
            "my-comp",
            r#"<div class="shell-content"><main><outlet /></main><if condition="showNestedAfter"><span>nested</span></if></div><if condition="showRootAfter"><span>root</span></if>"#,
        );
        let paired = generate_compiled_template(
            "my-comp",
            r#"<div class="shell-content"><main><outlet></outlet></main><if condition="showNestedAfter"><span>nested</span></if></div><if condition="showRootAfter"><span>root</span></if>"#,
        );

        assert_eq!(paired, self_closing);
        assert!(paired.contains(r#"<main><outlet></outlet></main></div>"#));
        assert!(
            paired.contains(r#""c":[[[[0],[0]],0,[1,1]],[[[0],[1]],1,[0,1]]]"#,),
            "{paired}"
        );
        assert!(
            paired.contains(r#""p":["showNestedAfter","showRootAfter"]"#),
            "{paired}"
        );
    }

    #[test]
    fn test_uppercase_void_element_does_not_own_following_slots() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<div><INPUT><if condition="nested"><span>nested</span></if></div><if condition="root"><span>root</span></if>"#,
        );

        assert!(result.contains(r#""h":"<div><INPUT /></div>""#), "{result}");
        assert!(
            result.contains(r#""c":[[[[0],[0]],0,[1,1]],[[[0],[1]],1,[0,1]]]"#,),
            "{result}"
        );
        assert!(result.contains(r#""p":["nested","root"]"#), "{result}");
    }

    #[test]
    fn test_emoji_safe() {
        let result = generate_compiled_template("my-comp", r#"<span>📚 {{title}}</span>"#);
        assert!(result.contains("📚"));
        assert_no_client_markers(&result);
        assert!(result.contains(r#","tx":[[[1,0],["📚 ",0]]]"#));
        assert!(result.contains(r#""p":["title"]"#));
    }

    #[test]
    fn test_boolean_attr_in_for() {
        let payload = generate_compiled_template_payload(
            "my-comp",
            r#"<for each="s in sections"><a ?active="{{s.id == sectionId}}">{{s.name}}</a></for>"#,
        );
        let result = payload.template_json;
        assert_no_client_markers(&result);
        assert!(
            result.contains(r#"["active",2,[[11,0,1],[2,3]]]"#),
            "{result}"
        );
        assert!(
            result.contains(r#""p":["sections",["s","name"],["s","id"],"sectionId"]"#),
            "{result}"
        );
        assert!(!result.contains("?active"));
    }

    #[test]
    fn test_opaque_authored_component_defaults_to_unknown_surface() {
        let mut plugin = WebUIParserPlugin::new();
        let comp = test_component("test-el", "<p>{{serverTitle}}</p>", None, true);

        plugin
            .register_component_template("test-el", &comp, &comp.html_content)
            .unwrap();
        let templates = plugin.take_component_templates().unwrap();
        // Client-owned components without scannable source are still
        // authored; their surface defaults to `All` (unknown) rather than
        // silently downgrading to an empty allowlist.
        assert_eq!(templates[0].hydration, StateSurface::All);
        assert_eq!(templates[0].navigation, StateSurface::All);
        assert_eq!(templates[0].template_roots, vec!["serverTitle".to_string()]);
        assert!(templates[0].is_scripted);
        assert!(!templates[0].template_json.contains(r#","th":1"#));
    }

    #[test]
    fn test_deduplicates_components() {
        let mut plugin = WebUIParserPlugin::new();
        let comp = test_component("test-el", "<p>hi</p>", None, true);
        plugin
            .register_component_template("test-el", &comp, &comp.html_content)
            .unwrap();
        plugin
            .register_component_template("test-el", &comp, &comp.html_content)
            .unwrap();
        assert_eq!(plugin.take_component_templates().unwrap().len(), 1);
    }

    #[test]
    fn test_scriptless_component_emits_dormant_navigation_template() {
        let mut plugin = WebUIParserPlugin::new();
        let comp = test_component("test-el", "<p>{{name}}</p>", None, false);

        plugin
            .register_component_template("test-el", &comp, &comp.html_content)
            .unwrap();
        let templates = plugin.take_component_templates().unwrap();
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].hydration, StateSurface::None);
        assert_eq!(
            templates[0].navigation,
            StateSurface::Keys(vec!["name".into()])
        );
        assert!(templates[0].template_json.contains(r#","th":1"#));
    }

    #[test]
    fn test_fully_static_scriptless_component_still_emits_host_metadata() {
        let mut plugin = WebUIParserPlugin::new();
        let comp = test_component("test-el", "<p>Static</p>", None, false);

        plugin
            .register_component_template("test-el", &comp, &comp.html_content)
            .unwrap();
        let templates = plugin.take_component_templates().unwrap();
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].hydration, StateSurface::None);
        assert_eq!(templates[0].navigation, StateSurface::None);
        assert!(templates[0].template_json.contains(r#","th":1"#));
    }

    #[test]
    fn test_scriptless_event_component_template_fails() {
        let mut plugin = WebUIParserPlugin::new();
        let comp = test_component(
            "test-el",
            r#"<button @click="{onClick()}">{{name}}</button>"#,
            None,
            false,
        );

        plugin
            .register_component_template("test-el", &comp, &comp.html_content)
            .unwrap();
        let err = plugin
            .take_component_templates()
            .expect_err("scriptless event templates should fail");
        let message = err.to_string();
        assert!(
            message.contains("scriptless-event-handler"),
            "msg: {message}"
        );
    }

    #[test]
    fn test_compiled_template_preserves_inline_style_in_static_html() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<template shadowrootmode="open"><style>.root{color:red}</style><p>hi</p></template>"#,
        );
        assert!(result.contains(r#""h":"<style>.root{color:red}</style><p>hi</p>""#));
    }

    #[test]
    fn test_plugin_uses_processed_link_template_html() {
        let mut plugin = WebUIParserPlugin::new();

        let comp = test_component("test-el", "<p>hi</p>", Some(".root { color: red; }"), true);

        plugin
            .register_component_template(
                "test-el",
                &comp,
                r#"<template shadowrootmode="open"><link rel="stylesheet" href="test-el.css"><p>hi</p></template>"#,
            )
            .unwrap();
        let templates = plugin.take_component_templates().unwrap();
        assert_eq!(templates.len(), 1);
        assert!(templates[0].template_json.contains(r#"rel=\"stylesheet\""#));
        assert!(templates[0]
            .template_json
            .contains(r#"href=\"test-el.css\""#));
        assert!(templates[0].template_json.contains(r#"<p>hi</p>"#));
    }

    #[test]
    fn test_plugin_preserves_root_events_from_raw_template_source() {
        let mut plugin = WebUIParserPlugin::new();

        let comp = test_component(
            "test-el",
            concat!(
                "<!-- Copyright (C) Corporation. All rights reserved. -->\n",
                r#"<template shadowrootmode="open" @click="{onClick(e)}"><p>hi</p></template>"#,
            ),
            Some(".root { color: red; }"),
            true,
        );

        plugin
            .register_component_template(
                "test-el",
                &comp,
                r#"<template shadowrootmode="open"><link rel="stylesheet" href="test-el.css"><p>hi</p></template>"#,
            )
            .unwrap();
        let templates = plugin.take_component_templates().unwrap();
        assert_eq!(templates.len(), 1);
        assert!(templates[0]
            .template_json
            .contains(r#","re":[["click","onClick",[["e"]]]]"#));
    }

    #[test]
    fn module_template_does_not_emit_stylesheet_specifier_metadata() {
        let mut plugin = WebUIParserPlugin::new();

        let comp = test_component("test-el", "<p>hi</p>", Some(".root { color: red; }"), true);

        plugin
            .register_component_template(
                "test-el",
                &comp,
                r#"<template shadowrootmode="open" shadowrootadoptedstylesheets="test-el"><p>hi</p></template>"#,
            )
            .unwrap();
        let templates = plugin.take_component_templates().unwrap();
        assert_eq!(templates.len(), 1);
        assert!(!templates[0].template_json.contains(r#""sa":"#));
    }

    #[test]
    fn test_nested_if_inside_for_compiles_nested_blocks() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="item in items"><if condition="item.active"><span>{{item.name}}</span></if></for>"#,
        );

        assert_no_client_markers(&result);
        assert!(
            result.contains(r#","b":["#),
            "compiled block table expected"
        );
        assert!(
            result.contains(r#"[0,"item",0,[0,0]]"#),
            "repeat block index expected: {result}"
        );
        assert!(
            result.contains(r#"[[[0],[1]],1,[0,0]]"#),
            "nested conditional block index expected: {result}"
        );
        assert!(
            result.contains(r#""p":["items",["item","active"],["item","name"]]"#),
            "{result}"
        );
        assert!(!result.contains("<if"), "nested if should be compiled");
        assert!(!result.contains("{{"), "nested bindings should be compiled");
    }

    #[test]
    fn test_for_inside_if_compiles_nested_blocks() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<if condition="showList"><for each="item in items"><p>{{item.name}}</p></for></if>"#,
        );

        assert_no_client_markers(&result);
        assert!(
            result.contains(r#","b":["#),
            "compiled block table expected"
        );
        assert!(
            result.contains(r#"[[[0],[0]],0,[0,0]]"#),
            "conditional block index expected: {result}"
        );
        assert!(
            result.contains(r#"[1,"item",1,[0,0]]"#),
            "nested repeat block index expected: {result}"
        );
        assert!(
            result.contains(r#""p":["showList","items",["item","name"]]"#),
            "{result}"
        );
        assert!(!result.contains("<for"), "nested for should be compiled");
        assert!(!result.contains("{{"), "nested bindings should be compiled");
    }

    #[test]
    fn test_nested_for_inside_for_compiles_nested_blocks() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<for each="group in groups"><div><for each="item in group.items"><button data-group="{{group.name}}" ?disabled="{{item.disabled}}">{{item.label}}</button></for></div></for>"#,
        );

        assert_no_client_markers(&result);
        assert!(
            result.contains(r#","b":["#),
            "compiled block table expected"
        );
        assert!(
            result.contains(r#"[0,"group",0,[0,0]]"#),
            "outer repeat block index expected: {result}"
        );
        assert!(
            result.contains(r#"[1,"item",1,[1,0]]"#),
            "inner repeat block index expected: {result}"
        );
        assert!(
            result.contains(r#""p":["groups",["group","items"],["item","label"],["group","name"],["item","disabled"]]"#),
            "{result}"
        );
        assert!(!result.contains("<for"), "nested for should be compiled");
        assert!(!result.contains("{{"), "nested bindings should be compiled");
        assert!(
            !result.contains("?disabled"),
            "nested boolean attrs should be compiled"
        );
    }

    #[test]
    fn test_multiple_events_on_same_element() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<input @keydown="{onKey(e)}" @focus="{onFocus()}" />"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains("\"keydown\""), "keydown event expected");
        assert!(result.contains("\"onKey\""), "onKey handler expected");
        assert!(result.contains("\"focus\""), "focus event expected");
        assert!(result.contains("\"onFocus\""), "onFocus handler expected");
    }

    #[test]
    fn test_regular_tag_uses_single_event_marker_per_element() {
        let mut meta = TemplateSectionMeta::default();
        let input = r#"<input @keydown="{onKey(e)}" @focus="{onFocus()}" />"#;
        let source = TemplateSource::from(input);
        let (tag_html, _) = parse_regular_tag(
            "test-input",
            input,
            &mut meta,
            RegularTagSite {
                source: &source,
                abs_start: 0,
                is_inert: false,
            },
        )
        .expect("regular tag parse should succeed")
        .expect("regular tag should produce output");

        assert_eq!(tag_html, r#"<input data-ev="2" />"#);
    }

    #[test]
    fn test_bare_table_row_gains_the_implied_tbody() {
        // The browser moves a bare <tr> into an implied <tbody>.  Emitting that
        // wrapper keeps compiled indices aligned with the tree it will build.
        let result = generate_compiled_template(
            "my-comp",
            r#"<table><tr><td>{{cell}}</td></tr></table><button @click="{go()}"></button>"#,
        );
        assert!(
            result.contains(r#"<table><tbody><tr><td></td></tr></tbody></table>"#),
            "implied tbody expected: {result}"
        );
        // table=1, tbody=2, tr=3, td=4, button=5
        assert!(result.contains(r#""tx":[[[4,0],[0]]]"#), "{result}");
        assert!(result.contains(r#""p":["cell"]"#), "{result}");
        assert!(
            result.contains(r#""eg":[["click",[["go",[],5]]]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_implied_tbody_keeps_structural_slots_and_trailing_whitespace() {
        let result = generate_compiled_template(
            "my-comp",
            "<table><tr><td>a</td></tr><if condition=\"show\"><tr><td>conditional</td></tr></if><tr><td>{{cell}}</td></tr>  </table><button @click=\"{go()}\"></button>",
        );

        assert!(
            result.contains(
                r#""h":"<table><tbody><tr><td>a</td></tr><tr><td></td></tr>  </tbody></table><button></button>""#,
            ),
            "{result}"
        );
        // table=1, tbody=2, first tr=3, td=4, second tr=5, td=6, button=7
        assert!(result.contains(r#""tx":[[[6,0],[0]]]"#), "{result}");
        assert!(result.contains(r#""c":[[[[0],[1]],0,[2,1]]]"#), "{result}");
        assert!(result.contains(r#""p":["cell","show"]"#), "{result}");
        assert!(
            result.contains(r#""eg":[["click",[["go",[],7]]]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_bare_table_columns_gain_the_implied_colgroup() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<table><col><col><tr><td>{{cell}}</td></tr></table><button @click="{go()}"></button>"#,
        );

        assert!(
            result.contains(
                r#""h":"<table><colgroup><col /><col /></colgroup><tbody><tr><td></td></tr></tbody></table><button></button>""#,
            ),
            "{result}"
        );
        // table=1, colgroup=2, cols=3/4, tbody=5, tr=6, td=7, button=8
        assert!(result.contains(r#""tx":[[[7,0],[0]]]"#), "{result}");
        assert!(result.contains(r#""p":["cell"]"#), "{result}");
        assert!(
            result.contains(r#""eg":[["click",[["go",[],8]]]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_implied_colgroup_does_not_claim_following_row_repeat() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<table><col><for each="row in rows"><tr><td>{{row.value}}</td></tr></for></table>"#,
        );

        assert!(
            result.contains(r#""h":"<table><colgroup><col /></colgroup></table>""#),
            "{result}"
        );
        assert!(result.contains(r#""r":[[0,"row",0,[1,1]]]"#), "{result}");
        assert!(
            result.contains(r#""p":["rows",["row","value"]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_table_run_trivia_uses_html_whitespace() {
        assert!(is_table_run_trivia(
            &FragmentNode::Text("\t\n\u{000C}\r ".to_string()),
            false
        ));
        assert!(!is_table_run_trivia(
            &FragmentNode::Text("\u{00A0}".to_string()),
            true
        ));
    }

    #[test]
    fn test_authored_tbody_is_not_duplicated() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<table><tbody><tr><td>{{cell}}</td></tr></tbody></table><button @click="{go()}"></button>"#,
        );
        assert!(
            !result.contains("<tbody><tbody>"),
            "no double wrap: {result}"
        );
        assert!(
            result.contains(r#""eg":[["click",[["go",[],5]]]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_table_sections_keep_their_own_rows() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<table><thead><tr><th>h</th></tr></thead><tr><td>{{cell}}</td></tr></table><button @click="{go()}"></button>"#,
        );
        // thead keeps its row; only the bare trailing row is wrapped.
        assert!(
            result
                .contains(r#"<thead><tr><th>h</th></tr></thead><tbody><tr><td></td></tr></tbody>"#),
            "{result}"
        );
        // table=1, thead=2, tr=3, th=4, tbody=5, tr=6, td=7, button=8
        assert!(
            result.contains(r#""eg":[["click",[["go",[],8]]]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_template_content_is_not_numbered() {
        // <template> children live in `.content`, which neither runtime walk
        // traverses, so counting them would shift every later index.
        let result = generate_compiled_template(
            "my-comp",
            r#"<div><template><span></span></template></div><button @click="{go()}"></button>"#,
        );
        assert!(
            result.contains(r#"<div><template><span></span></template></div>"#),
            "template markup preserved: {result}"
        );
        // div=1, template=2, button=3 — the parked <span> is not counted.
        assert!(
            result.contains(r#""eg":[["click",[["go",[],3]]]]"#),
            "{result}"
        );
    }

    #[test]
    fn test_empty_template() {
        let result = generate_compiled_template("my-comp", "");
        assert!(result.contains(r#""h":"""#), "empty html expected");
        // No optional arrays should be present
        assert!(!result.contains(r#","tx":"#), "no text bindings");
        assert!(!result.contains(r#","c":"#), "no conditionals");
        assert!(!result.contains(r#","r":"#), "no repeats");
        assert!(!result.contains(r#","eg":"#), "no events");
        assert!(!result.contains(r#","re":"#), "no root events");
    }

    #[test]
    fn test_whitespace_only_template() {
        let result = generate_compiled_template("my-comp", "   \n  ");
        assert!(
            result.contains(r#""h":"""#),
            "whitespace-only should produce empty html"
        );
    }

    #[test]
    fn test_multiple_text_bindings() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<p>{{first}}</p><p>{{second}}</p><p>{{third}}</p>"#,
        );
        assert_no_client_markers(&result);
        assert!(result.contains(r#","tx":[[[1,0],[0]],[[2,0],[1]],[[3,0],[2]]]"#));
        assert!(result.contains(r#""p":["first","second","third"]"#));
    }

    #[test]
    fn test_locator_paths_merge_adjacent_static_text_nodes() {
        let result = generate_compiled_template(
            "mp-product-grid",
            r#"
<template shadowrootmode="open">
  <if condition="products.length == 0 && query">
    <p class="empty-results">There are no products that match "<strong>{{query}}</strong>"</p>
  </if>
  <div class="grid">
    <for each="product in products">
      <mp-product-card
        handle="{{product.handle}}"
        title="{{product.title}}"
        price="{{product.price}}"
        gradient="{{product.gradient}}"
        image-url="{{product.imageUrl}}"
        image-loading="lazy"
        variant="grid"
      ></mp-product-card>
    </for>
  </div>
</template>
"#,
        );

        assert_no_client_markers(&result);
    }

    #[test]
    fn test_mixed_bindings_events_refs() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<button w-ref="{myBtn}" @click="{onClick()}">{{label}}</button>"#,
        );
        assert_no_client_markers(&result);
        assert!(!result.contains("w-ref"));
        assert!(result.contains(r#""rf":[["myBtn",1]]"#));
        // event compiled
        assert!(result.contains("\"click\""));
        assert!(result.contains("\"onClick\""));
        // text binding compiled
        assert!(result.contains(r#","tx":[[[1,0],[0]]]"#));
        assert!(result.contains(r#""p":["label"]"#));
    }

    #[test]
    fn test_duplicate_event_groups_preserve_first_seen_order() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<button @click="{onA()}"></button><a @mouseover="{onHover()}"></a><button @click="{onB(e)}"></button>"#,
        );

        let click_pos = result.find(r#"["click","#).unwrap();
        let hover_pos = result.find(r#"["mouseover","#).unwrap();
        assert!(
            click_pos < hover_pos,
            "event groups should preserve first-seen order: {result}"
        );
        assert!(
            result.contains(r#"["click",[["onA",[],1],["onB",[["e"]],3,1]]]"#),
            "duplicate click handlers should share one group: {result}"
        );
    }

    #[test]
    fn raw_binding_is_split_from_adjacent_text_and_escaped_binding() {
        let result =
            generate_compiled_template("my-comp", r#"<div>Before {{{html}}} After {{name}}</div>"#);

        assert!(
            result.contains(
                r#","tx":[[[1,0],["Before "]],[[1,0,1],[0],1],[[1,0,2],[" After ",1]]]"#,
            ),
            "raw HTML must own only its signal while adjacent text remains separate: {result}"
        );
        assert!(result.contains(r#""p":["html","name"]"#), "{result}");
    }

    #[test]
    fn adjacent_raw_bindings_compile_to_distinct_ranges() {
        let result = generate_compiled_template("my-comp", r#"<div>{{{first}}}{{{second}}}</div>"#);

        assert!(
            result.contains(r#","tx":[[[1,0],[0],1],[[1,0,1],[1],1]]"#,),
            "each raw binding needs one metadata entry and one marker range: {result}"
        );
        assert!(result.contains(r#""p":["first","second"]"#), "{result}");
    }

    #[test]
    fn test_mixed_text_uses_text_runs() {
        let result = generate_compiled_template("my-comp", r#"<p>Hello {{name}}!</p>"#);

        assert_no_client_markers(&result);
        assert!(result.contains(r#""h":"<p></p>""#));
        assert!(result.contains(r#","tx":[[[1,0],["Hello ",0,"!"]]]"#));
        assert!(result.contains(r#""p":["name"]"#));
    }

    #[test]
    fn test_js_string_escaping() {
        let payload = generate_compiled_template_payload(
            "my-comp",
            r#"<if condition="name == 'a&quot;b'"><span>ok</span></if>"#,
        );
        assert!(
            payload.template_json.contains(r#","c":["#),
            "conditional array present"
        );
        // The right-side string literal should remain properly escaped in the AST payload.
        assert!(
            payload.template_json.contains(r#"[[3,0,"a&quot;b"],[0]]"#)
                && payload.template_json.contains(r#""p":["name"]"#),
            "condition plan preserves the escaped string literal: {}",
            payload.template_json
        );
        assert!(
            !payload.template_json.contains("function(v,s)"),
            "metadata JSON should not contain executable functions"
        );
    }

    #[test]
    fn test_js_string_escapes_script_breakout_sequences() {
        let result = generate_compiled_template(
            "my-comp",
            r#"<div title="</script><script>alert(1)</script>"></div>"#,
        );

        assert!(
            result.contains(r#"\u003C/script><script>alert(1)\u003C/script>"#),
            "script-closing sequences should be neutralized inside metadata strings: {result}"
        );
        assert!(
            !result.contains(r#"title=\"</script><script>alert(1)</script>\""#),
            "raw </script> must not appear inside serialized metadata strings: {result}"
        );
    }

    #[test]
    fn test_js_string_escapes_line_separator_codepoints() {
        let html = format!("<p>before{}middle{}after</p>", '\u{2028}', '\u{2029}');
        let result = generate_compiled_template("my-comp", &html);

        assert!(
            result.contains(r#"\u2028"#),
            "U+2028 should be escaped in metadata strings: {result}"
        );
        assert!(
            result.contains(r#"\u2029"#),
            "U+2029 should be escaped in metadata strings: {result}"
        );
    }

    #[test]
    fn test_on_element_parsed_returns_none_and_advances_event_counter() {
        let mut plugin = WebUIParserPlugin::new();
        let _ = plugin.classify_attribute("@click");
        let _ = plugin.classify_attribute("@keydown");
        assert!(
            plugin.finish_element(3).is_none(),
            "WebUIParserPlugin must not emit dead Fragment::Plugin(WebUIElementData) ops"
        );
        assert_eq!(plugin.element_events.get(), 0);
        assert_eq!(plugin.next_event_idx.get(), 2);

        // Second element with 1 event advances global event counter without emitting plugin data.
        let _ = plugin.classify_attribute("@blur");
        assert!(plugin.finish_element(0).is_none());
        assert_eq!(plugin.element_events.get(), 0);
        assert_eq!(plugin.next_event_idx.get(), 3);
    }

    #[test]
    fn test_on_element_parsed_no_data_when_empty() {
        let mut plugin = WebUIParserPlugin::new();
        let data = plugin.finish_element(0);
        assert!(
            data.is_none(),
            "no plugin data when no bindings and no events"
        );
    }

    #[test]
    fn test_text_run_decodes_html_entities_in_static_parts() {
        // Template: `<nav>{{sectionName}} &gt; {{topicName}}</nav>`
        // The `&gt;` is a static part between two dynamic bindings.
        // On the client, $resolveAttrParts concatenates parts and sets
        // textContent, which does NOT decode entities — so the compiler
        // must decode them in the metadata.
        let result =
            generate_compiled_template("my-comp", "<nav>{{sectionName}} &gt; {{topicName}}</nav>");
        assert_no_client_markers(&result);
        // The static part " > " should be decoded, not " &gt; "
        assert!(
            result.contains(r#"" > ""#),
            "static text run part should contain decoded '>' not '&gt;': {}",
            result
        );
        assert!(
            !result.contains(r#"" &gt; ""#),
            "static text run part should not contain raw '&gt;': {}",
            result
        );
    }

    #[test]
    fn test_invalid_event_handler_error_names_component_and_element() {
        let err = super::generate_compiled_template(
            "mail-inbox-page",
            r#"<button @pointerdown="e.preventDefault()">x</button>"#,
        )
        .expect_err("invalid @event handler must fail the build");
        assert!(err
            .to_string()
            .contains("component <mail-inbox-page> · element <button>"));
    }

    #[test]
    fn test_invalid_root_event_handler_error_names_component() {
        let err = super::generate_compiled_template(
            "my-card",
            r#"<template shadowrootmode="open" @click="e.stopPropagation()"><slot></slot></template>"#,
        )
        .expect_err("invalid root @event handler must fail the build");
        assert!(err.to_string().contains("in component <my-card>"));
    }

    #[test]
    fn test_parse_event_handler_bare_name_is_invalid() {
        assert!(matches!(
            parse_event_handler("{closeMenu}"),
            EventHandler::Invalid(ref name) if name == "closeMenu"
        ));
    }

    #[test]
    fn test_parse_event_attr_bare_name_errors() {
        let input = r#"<button @click="{closeMenu}">Click</button>"#;
        let err = parse_event_attr("test-button", input, 8)
            .expect_err("bare handler name must be rejected");
        assert!(err.to_string().contains("invalid @click handler"));
    }

    #[test]
    fn test_parse_event_handler_with_parens() {
        assert!(matches!(
            parse_event_handler("{onClick()}"),
            EventHandler::Valid(ref name, ref args) if name == "onClick" && args.is_empty()
        ));
    }

    #[test]
    fn test_parse_event_handler_with_mixed_args() {
        assert!(matches!(
            parse_event_handler("{onClick(item.id, e, 'ok', 7, false, null)}"),
            EventHandler::Valid(ref name, ref args)
                if name == "onClick"
                    && args == &vec![
                        EventArg::Path("item.id".to_string()),
                        EventArg::Event,
                        EventArg::String("ok".to_string()),
                        EventArg::Number("7".to_string()),
                        EventArg::Bool(false),
                        EventArg::Null,
                    ]
        ));
    }

    #[test]
    fn test_parse_event_handler_rejects_trailing_tokens() {
        assert!(matches!(
            parse_event_handler("{onClick(e)} trailing"),
            EventHandler::Invalid(ref raw) if raw == "{onClick(e)} trailing"
        ));
        assert!(matches!(
            parse_event_handler("{onClick(e) trailing}"),
            EventHandler::Invalid(ref raw) if raw == "onClick(e) trailing"
        ));
    }

    #[test]
    fn test_parse_event_handler_rejects_empty_args() {
        assert!(matches!(
            parse_event_handler("{onClick(, e)}"),
            EventHandler::Invalid(ref raw) if raw == "onClick(, e)"
        ));
        assert!(matches!(
            parse_event_handler("{onClick(e,)}"),
            EventHandler::Invalid(ref raw) if raw == "onClick(e,)"
        ));
    }

    #[test]
    fn test_parse_event_handler_rejects_malformed_args() {
        assert!(matches!(
            parse_event_handler("{onClick('unterminated)}"),
            EventHandler::Invalid(ref raw) if raw == "onClick('unterminated)"
        ));
        assert!(matches!(
            parse_event_handler("{onClick(other())}"),
            EventHandler::Invalid(ref raw) if raw == "onClick(other())"
        ));
        assert!(matches!(
            parse_event_handler("{onClick(count + 1)}"),
            EventHandler::Invalid(ref raw) if raw == "onClick(count + 1)"
        ));
    }

    #[test]
    fn test_parse_event_handler_rejects_invalid_handler_name() {
        assert!(matches!(
            parse_event_handler("{handler.name()}"),
            EventHandler::Invalid(ref raw) if raw == "handler.name()"
        ));
        assert!(matches!(
            parse_event_handler("{1handler()}"),
            EventHandler::Invalid(ref raw) if raw == "1handler()"
        ));
    }

    #[test]
    fn test_parse_event_handler_empty_value() {
        assert!(matches!(parse_event_handler("{}"), EventHandler::Empty));
    }

    #[test]
    fn test_form_control_flag_omitted_for_non_form_templates() {
        for html in [
            r#"<div class="card"><h1>{{title}}</h1><button @click="{go()}">Go</button></div>"#,
            r#"<ul><li value="{{idx}}">{{label}}</li></ul><progress value="{{pct}}"></progress>"#,
            r#"<my-card :config="{{cfg}}" :title="{{title}}"></my-card>"#,
            r#"<div><template><input type="text"></template></div>"#,
            r#"<div><template><select><option>A</option></select><textarea>Static</textarea></template></div>"#,
            r#"<div><noscript><input type="text"></noscript><span>ok</span></div>"#,
            r#"<svg><input /></svg>"#,
        ] {
            let result = generate_compiled_template("non-form", html);
            assert!(
                !result.contains(r#""fc":"#),
                "unexpected fc flag for non-form template `{html}`: {result}"
            );
        }
    }

    #[test]
    fn test_form_control_flag_emitted_for_live_controls_and_prop_bindings() {
        for html in [
            r#"<input type="text" value="{{q}}">"#,
            r#"<INPUT type="checkbox" :checked="{{done}}">"#,
            r#"<textarea>{{note}}</textarea>"#,
            r#"<select><option value="a">A</option></select>"#,
            r#"<option :selected="{{active}}">A</option>"#,
            r#"<svg><foreignObject><input type="text"></foreignObject></svg>"#,
            r#"<my-field :value="{{v}}"></my-field>"#,
            r#"<my-check :checked="{{c}}"></my-check>"#,
            r#"<my-check :indeterminate="{{m}}"></my-check>"#,
            r#"<my-opt :selected="{{s}}"></my-opt>"#,
        ] {
            let result = generate_compiled_template("form-comp", html);
            assert!(
                result.contains(r#","fc":1"#),
                "expected fc:1 for `{html}`: {result}"
            );
        }
    }

    #[test]
    fn test_form_control_flag_propagates_from_nested_blocks_without_flagging_siblings() {
        let result = generate_compiled_template(
            "nested-form",
            r#"<div><if condition="showForm"><input type="text" :value="{{q}}"></if><if condition="showBadge"><span>{{badge}}</span></if></div>"#,
        );
        let (root_part, blocks_part) = result.split_once(r#","b":["#).expect("blocks array");
        assert!(
            root_part.contains(r#","fc":1"#),
            "root must carry propagated fc:1: {result}"
        );
        let (first_block, rest) = blocks_part.split_once("},{").expect("two sibling blocks");
        let second_block = rest.split_once("],").map_or(rest, |(b, _)| b);
        assert!(
            first_block.contains(r#","fc":1"#),
            "form block must carry fc:1: {first_block}"
        );
        assert!(
            !second_block.contains(r#""fc":"#),
            "non-form sibling block must omit fc: {second_block}"
        );
    }

    #[test]
    fn test_form_control_flag_propagates_through_repeats_and_lazy_regions() {
        let payload = generate_compiled_template_with_root_source(
            r#"<div><if lazy condition="open"><for each="item in items"><input type="checkbox" :checked="{{item.done}}"></for></if></div>"#,
            "",
            TemplatePayloadOptions {
                owner: "lazy-form",
                shadow_dom: true,
                emit_static_host: false,
                compile_hydration_reads: false,
            },
        )
        .expect("lazy form compiles");

        assert!(
            payload.template_json.contains(r#","fc":1"#),
            "owner root must propagate fc:1 from lazy region: {}",
            payload.template_json
        );
        assert_eq!(payload.lazy_templates.len(), 1);
        let lazy_json = &payload.lazy_templates[0].template_json;
        let (lazy_root, lazy_blocks) = lazy_json
            .split_once(r#","b":["#)
            .expect("lazy repeat block");
        assert!(
            lazy_root.contains(r#","fc":1"#),
            "lazy region root must carry fc:1: {lazy_json}"
        );
        assert!(
            lazy_blocks.contains(r#","fc":1"#),
            "repeat block inside lazy region must carry fc:1: {lazy_blocks}"
        );
    }

    #[test]
    fn test_form_control_flag_propagates_for_shared_named_repeat_used_live() {
        let result = generate_compiled_template(
            "shared-named",
            r#"<div><if condition="showA"><for id="row" each="item in items"><input type="text" :value="{{item.name}}"></for></if><if condition="showB"><for id="row" each="item in liveItems" /></if></div>"#,
        );
        assert!(
            result.contains(r#","fc":1"#),
            "shared named repeat must propagate fc:1: {result}"
        );

        let err = super::generate_compiled_template(
            "inert-named",
            r#"<div><template><for id="row" each="item in items"><input type="text" :value="{{item.name}}"></for></template><for id="row" each="item in liveItems" /></div>"#,
        )
        .expect_err("named repeat inside inert <template> must fail explicitly");
        assert!(
            matches!(err, crate::ParserError::Template(ref d) if d.error_code() == Some(codes::INERT_TEMPLATE_BINDING)),
            "expected inert-template-binding, got: {err:?}"
        );
    }

    #[test]
    fn test_form_control_flag_propagates_linearly_through_deep_chain() {
        let depth = 128usize;
        let mut html = String::with_capacity(depth * 32 + 32);
        for _ in 0..depth {
            html.push_str(r#"<if condition="show">"#);
        }
        html.push_str(r#"<input type="text">"#);
        for _ in 0..depth {
            html.push_str("</if>");
        }
        let result = generate_compiled_template("deep-form", &html);
        let (root_part, _) = result.split_once(r#","b":["#).expect("blocks array");
        assert!(
            root_part.contains(r#","fc":1"#),
            "root must receive fc:1 from deep leaf block"
        );
    }

    #[test]
    fn test_compiled_template_rejects_bogus_expressions_explicitly() {
        let cases: &[(&str, &str)] = &[
            (
                r#"<if condition="a + b == 1"><span>x</span></if>"#,
                codes::INVALID_IF_CONDITION,
            ),
            (
                r#"<if condition="name == &quot;test&quot;"><span>x</span></if>"#,
                codes::INVALID_IF_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a ? true : false}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a !== b}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<input :checked="{{foo()}}" />"#,
                codes::INVALID_NATIVE_PROPERTY,
            ),
            (
                r#"<input :value="{{a + b}}" />"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<my-card :data="{{a ? b : c}}"></my-card>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div title="{{a == b}}"></div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div class="prefix {{fn()}}"></div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<span>{{a ? 'yes' : 'no'}}</span>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div>{{{a + b}}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
        ];

        for (html, expected_code) in cases {
            let Err(err) = super::generate_compiled_template_with_root_source(
                html,
                html,
                super::TemplatePayloadOptions {
                    owner: "bad-expr",
                    shadow_dom: true,
                    emit_static_host: false,
                    compile_hydration_reads: false,
                },
            ) else {
                panic!("expected `{html}` to fail explicitly");
            };
            let crate::ParserError::Template(diag) = err else {
                panic!("expected template diagnostic for `{html}`, got: {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(*expected_code),
                "unexpected code for `{html}`: {diag}"
            );
            assert!(
                !diag.to_string().contains('\x1b'),
                "diagnostic must be plain color-free text: {diag}"
            );
            assert!(
                diag.help_text().is_some(),
                "diagnostic must include actionable help for `{html}`: {diag}"
            );
        }
    }

    #[test]
    fn test_inert_template_scope_barriers_and_rcdata_rawtext_isolation() {
        // Non-template end tags cannot cross an open HTML `<template>` barrier,
        // and `</template>` inside HTML RCDATA `<textarea>` cannot close an outer `<template>`.
        for html in [
            r#"<div><template><div><template></div></template><span class="{{x}}"></span></template></div>"#,
            r#"<div><template><textarea></template></textarea><span class="{{x}}"></span></template></div>"#,
            r#"<div><template><script>const s = "</template>";</script><span class="{{x}}"></span></template></div>"#,
            r#"<div><template><button @window:resize="{onResize()}">Hi</button></template></div>"#,
        ] {
            let err = super::generate_compiled_template("barrier-test", html)
                .expect_err(&format!("expected inert-template-binding for `{html}`"));
            assert!(
                matches!(err, crate::ParserError::Template(ref d) if d.error_code() == Some(codes::INERT_TEMPLATE_BINDING)),
                "unexpected error for `{html}`: {err:?}"
            );
        }

        // Unclosed literal `<template>` inside `<script>` or `<textarea>` must not leak inert depth.
        for html in [
            r#"<div><script>const s = "<template>";</script><p>{{live}}</p></div>"#,
            r#"<div><textarea><template>{{note}}</template></textarea><p>{{live}}</p></div>"#,
        ] {
            let json = super::generate_compiled_template("rcdata-ok", html)
                .expect(&format!("expected `{html}` to compile cleanly"));
            assert!(
                json.contains(r#""live""#),
                "expected live binding after rawtext/RCDATA `<template>` for `{html}`: {json}"
            );
        }
    }

    #[test]
    fn test_global_events_root_template_if_and_inner_elements() {
        let html = r#"<template @click="{onHost(e)}" @window:resize.passive="{onResize(e)}" @document:visibilitychange="{onVis()}"><button @cart:updated="{onCart(e)}" @window:scroll.capture.passive="{onScroll()}">ok</button><if condition="open" @document:keydown.capture="{onKey(e)}" @document:click="{onOutside(e)}"><div class="menu">menu</div></if><if condition="track" @window:blur="{onBlur()}"></if></template>"#;
        let payload = super::generate_compiled_template_with_root_source(
            html,
            html,
            super::TemplatePayloadOptions {
                owner: "global-demo",
                shadow_dom: false,
                emit_static_host: false,
                compile_hydration_reads: true,
            },
        )
        .expect("valid global events template");

        let json = &payload.template_json;
        // Local host @click stays in `re`; global root listeners go into root `eg` with -3 / -2.
        assert!(
            json.contains(r#""re":[["click","onHost",[["e"]]]]"#),
            "expected local root @click in re: {json}"
        );
        assert!(
            json.contains(r#"["resize",[["onResize",[["e"]],-3,1]],2]"#),
            "expected window:resize.passive (-3, flags=2) in root eg: {json}"
        );
        assert!(
            json.contains(r#"["visibilitychange",[["onVis",[],-2]]]"#),
            "expected document:visibilitychange (-2) in root eg: {json}"
        );
        assert!(
            json.contains(r#"["scroll",[["onScroll",[],-3]],3]"#),
            "expected window:scroll.capture.passive (-3, flags=3) in root eg: {json}"
        );
        // Custom colon-namespaced event `@cart:updated` remains a local element event on button (target 1).
        assert!(
            json.contains(r#"["cart:updated",[["onCart",[["e"]],1,1]]]"#),
            "custom colon-namespaced @cart:updated must stay untouched on target 1: {json}"
        );
        // Conditional `<if>` blocks hold their own scoped global listeners in `b[0].eg` and `b[1].eg`.
        assert!(
            json.contains(
                r#""eg":[["keydown",[["onKey",[["e"]],-2,1]],1],["click",[["onOutside",[["e"]],-2,1]]]]"#
            ),
            "expected <if> block document listeners in b[0].eg: {json}"
        );
        assert!(
            json.contains(r#""h":"","l":[1],"eg":[["blur",[["onBlur",[],-3]]]]"#),
            "expected empty <if> block window:blur in b[1].eg: {json}"
        );

        // Hydration read plan keeps `track` for the empty SSR `<if>` with global event.
        let plan = payload.hydration_reads.expect("hydration read plan");
        assert!(
            plan.roots
                .iter()
                .any(|r| r.key == "track" && r.reaches_event),
            "empty global-event <if> condition root must reach hydration event read: {plan:?}"
        );
    }

    #[test]
    fn test_global_event_prefixes_do_not_collide_with_similar_names() {
        let html = r#"<template shadowrootmode="open" @windows:open="{onWins(e)}" @documents:sync="{onDocs(e)}"><div @my:window:resize="{onCustom(e)}" @cart:updated.capture="{onCart(e)}"></div></template>"#;
        let payload = super::generate_compiled_template_with_root_source(
            html,
            html,
            super::TemplatePayloadOptions {
                owner: "custom-colon",
                shadow_dom: true,
                emit_static_host: false,
                compile_hydration_reads: false,
            },
        )
        .expect("custom colon namespaced events");

        let json = &payload.template_json;
        assert!(
            json.contains(
                r#""re":[["windows:open","onWins",[["e"]]],["documents:sync","onDocs",[["e"]]]]"#
            ),
            "similar prefixes must stay in re: {json}"
        );
        assert!(
            json.contains(
                r#""eg":[["my:window:resize",[["onCustom",[["e"]],1,1]]],["cart:updated",[["onCart",[["e"]],1,1]],1]]"#
            ),
            "custom colon-namespaced events must stay local target 1: {json}"
        );
    }

    #[test]
    fn test_global_event_lazy_if_preserves_targets() {
        let html = r#"<if condition="open" lazy @window:resize.passive="{onResize(e)}"><div>lazy</div></if>"#;
        let payload = super::generate_compiled_template_with_root_source(
            html,
            html,
            super::TemplatePayloadOptions {
                owner: "lazy-global",
                shadow_dom: false,
                emit_static_host: false,
                compile_hydration_reads: false,
            },
        )
        .expect("lazy <if> with global event");

        assert_eq!(payload.lazy_templates.len(), 1);
        let lazy_json = &payload.lazy_templates[0].template_json;
        assert!(
            lazy_json.contains(r#""eg":[["resize",[["onResize",[["e"]],-3,1]],2]]"#),
            "lazy <if> must preserve -3 target and passive flag: {lazy_json}"
        );
    }

    #[test]
    fn test_localized_only_global_if_retains_condition_hydration_read() {
        let html = r#"<if condition="open" @window:resize="{onResize()}">{{@label}}</if>"#;
        let payload = super::generate_compiled_template_with_root_source(
            html,
            html,
            super::TemplatePayloadOptions {
                owner: "i18n-global",
                shadow_dom: false,
                emit_static_host: false,
                compile_hydration_reads: true,
            },
        )
        .expect("localized-only <if> with global event");

        let plan = payload.hydration_reads.expect("hydration read plan");
        assert!(
            plan.roots
                .iter()
                .any(|r| r.key == "open" && r.reaches_event),
            "localized-only global-event <if> condition root must reach hydration read: {plan:?}"
        );
    }

    #[test]
    fn test_global_event_diagnostics() {
        let cases: &[(&str, bool, &str)] = &[
            (
                r#"<template @window:="{onResize()}"><div></div></template>"#,
                false,
                codes::INVALID_GLOBAL_EVENT,
            ),
            (
                r#"<template @window:.capture="{onResize()}"><div></div></template>"#,
                false,
                codes::INVALID_GLOBAL_EVENT,
            ),
            (
                r#"<template @document:="{onKey()}"><div></div></template>"#,
                false,
                codes::INVALID_GLOBAL_EVENT,
            ),
            (
                r#"<if condition="open" @document:.passive="{onKey()}"><div></div></if>"#,
                false,
                codes::INVALID_GLOBAL_EVENT,
            ),
            (
                r#"<if condition="open" @window:resize.once="{onResize()}"><div></div></if>"#,
                false,
                codes::INVALID_EVENT_MODIFIER,
            ),
            (
                r#"<if condition="open" @document:click.capture.capture="{onClick()}"><div></div></if>"#,
                false,
                codes::INVALID_EVENT_MODIFIER,
            ),
            (
                r#"<if condition="open" @window:resize="onResize"><div></div></if>"#,
                false,
                codes::INVALID_EVENT_HANDLER,
            ),
            (
                r#"<if condition="open" @document:keydown="{}"><div></div></if>"#,
                false,
                codes::INVALID_EVENT_HANDLER,
            ),
            (
                r#"<if condition="open" @window:resize><div></div></if>"#,
                false,
                codes::INVALID_EVENT_HANDLER,
            ),
            (
                r#"<if condition="open" @click="{onClick()}"><div></div></if>"#,
                false,
                codes::INVALID_IF_ATTRIBUTE,
            ),
            (
                r#"<for each="x in xs" @window:resize="{onResize()}"><div>{{x}}</div></for>"#,
                false,
                codes::INVALID_GLOBAL_EVENT,
            ),
            (
                r#"<template @window:resize="{onResize()}"><div></div></template>"#,
                true,
                codes::SCRIPTLESS_EVENT_HANDLER,
            ),
        ];

        for &(html, emit_static_host, expected_code) in cases {
            let Err(err) = super::generate_compiled_template_with_root_source(
                html,
                html,
                super::TemplatePayloadOptions {
                    owner: "bad-global",
                    shadow_dom: false,
                    emit_static_host,
                    compile_hydration_reads: false,
                },
            ) else {
                panic!("expected `{html}` to fail with `{expected_code}`");
            };
            let crate::ParserError::Template(diag) = err else {
                panic!("expected template diagnostic for `{html}`, got: {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(expected_code),
                "unexpected code for `{html}`: {diag}"
            );
            assert!(
                !diag.to_string().contains('\x1b'),
                "diagnostic must stay plain: {diag}"
            );
            assert!(
                diag.help_text().is_some(),
                "diagnostic must include help for `{html}`: {diag}"
            );
        }
    }
}
