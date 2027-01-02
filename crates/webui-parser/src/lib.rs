// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Directive parser for WebUI template directives.
//!
//! This module handles parsing WebUI-specific directives like <for>, <if>, etc.
mod asset_filename;
pub mod client_instantiability;
mod comment_policy;
pub mod component_modules;
mod component_policy;
mod component_registry;
mod condition_parser;
mod css_light;
mod css_link;
mod css_parser;
pub(crate) use webui_css::scan as css_scan;
mod diagnostic;
mod error;
mod handlebars_parser;
mod html_parser;
pub(crate) mod i18n;
mod inline_light_dom;
mod lazy;
mod native_control_warnings;
mod native_property;
mod outlet_warnings;
pub mod plugin;
mod route_parser;
mod scoped_visits;
mod suggest;
pub(crate) mod virtual_branch;
pub(crate) mod virtual_repeat;

pub use asset_filename::{
    AssetFileNameTemplate, AssetFileNameTemplateError, DEFAULT_ASSET_FILE_NAME_TEMPLATE,
};
pub use client_instantiability::{
    compute_client_instantiable_components, compute_ssr_only_html_components,
};
pub use component_registry::{Component, ComponentRegistration, ComponentRegistry};
pub use condition_parser::ConditionParser;
pub use css_link::{CssLinkHref, CssLinkOptions, DEFAULT_CSS_FILE_NAME_TEMPLATE};
pub use css_parser::CssParser;
pub use diagnostic::{codes, Diagnostic, Severity};
pub use error::{ParserError, Result};
pub use handlebars_parser::HandlebarsParser;
pub use virtual_repeat::VIRTUAL_BASE_CSS;
pub use webui_css::{
    compute_specificity, lower_cascade_layers, lower_cascade_layers_detailed, minify_css,
    minify_css_into, CommentRetention, CssMinifyOptions, LayerLowerError, LayerLowerOptions,
    LoweredCss, SelectorSpecificity,
};
pub use webui_tokens::CssFallbackChain;

use crate::component_policy::{
    parse_component_render_policy, ComponentRenderPolicy, HYDRATE_ATTR as COMPONENT_HYDRATE_ATTR,
    RENDER_ATTR as COMPONENT_RENDER_ATTR,
    RESERVE_BLOCK_SIZE_ATTR as COMPONENT_RESERVE_BLOCK_SIZE_ATTR,
};
use crate::html_parser::{self as html, Element, Event, Walker};
use crate::plugin::{
    AttributeAction, AttributeContext, ComponentBuildContext, ComponentProcessing,
    ElementStartContext, FragmentContext, ParserPlugin, ParserPluginArtifacts,
};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use webui_protocol::{
    web_ui_fragment, web_ui_fragment::Fragment, ConditionExpr, FragmentList, WebUIFragment,
    WebUIFragmentAttribute, WebUIFragmentRecords, WebUiFragmentBoundary, WebUiFragmentRoute,
};

struct TagAttributesResult {
    binding_count: u32,
    textarea_value: Option<String>,
}

/// Maximum template size accepted by the parser.
///
/// Build-time parsing should never need to ingest arbitrarily large single
/// templates. This cap prevents accidental or malicious OOM-scale inputs while
/// staying far above normal component/page sizes.
const MAX_TEMPLATE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum nested HTML element depth accepted by semantic parsing.
///
/// The scanner itself is iterative, but semantic fragment construction still
/// enters child ranges. This limit keeps pathological nesting from exhausting
/// the Rust call stack while preserving generous headroom for real templates.
const MAX_TEMPLATE_DEPTH: usize = 512;

/// Prefix for compiler-owned structural signals.
///
/// `}}}` cannot occur in a parsed double- or triple-brace expression: it closes
/// the binding first. This keeps transport structure distinct from every
/// authored state key without changing the protocol schema.
const STRUCTURAL_SIGNAL_PREFIX: &str = "}}}webui:";

fn structural_signal(value: impl AsRef<str>) -> WebUIFragment {
    WebUIFragment::signal(
        format!("{STRUCTURAL_SIGNAL_PREFIX}{}", value.as_ref()),
        true,
    )
}

fn rfind_closing_template(html: &str) -> Option<usize> {
    const NEEDLE: &[u8] = b"</template>";
    let bytes = html.as_bytes();
    if bytes.len() < NEEDLE.len() {
        return None;
    }
    let mut i = bytes.len() - NEEDLE.len();
    loop {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            return Some(i);
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

/// How an element affects the HTML insertion mode that decides whether an
/// unknown element (the generated `<webui-hydrate>` sentinel) is
/// foster-parented away from its payload script.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FosterContext {
    /// Does not change the current insertion mode.
    Transparent,
    /// "in table"/"in table body"/"in row"/"in column group"/"in select":
    /// unknown elements are foster-parented out of this subtree.
    Hostile,
    /// `<td>`/`<th>`/`<caption>` return to "in body" rules, so a boundary
    /// inside them is safe even though an ancestor is hostile.
    Barrier,
}

/// Classify `name` for foster-parenting purposes.
///
/// Dispatching on length first means the common non-table element (`div`,
/// `span`, `p`, `section`, …) costs one integer compare and a fallthrough,
/// keeping this off the parser's measured hot path.
#[inline]
fn foster_context_of(name: &str) -> FosterContext {
    match name.len() {
        2 => {
            if name.eq_ignore_ascii_case("tr") {
                FosterContext::Hostile
            } else if name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th") {
                FosterContext::Barrier
            } else {
                FosterContext::Transparent
            }
        }
        5 => {
            if name.eq_ignore_ascii_case("table")
                || name.eq_ignore_ascii_case("tbody")
                || name.eq_ignore_ascii_case("thead")
                || name.eq_ignore_ascii_case("tfoot")
            {
                FosterContext::Hostile
            } else {
                FosterContext::Transparent
            }
        }
        6 => {
            if name.eq_ignore_ascii_case("select") {
                FosterContext::Hostile
            } else {
                FosterContext::Transparent
            }
        }
        7 => {
            if name.eq_ignore_ascii_case("caption") {
                FosterContext::Barrier
            } else {
                FosterContext::Transparent
            }
        }
        8 => {
            if name.eq_ignore_ascii_case("optgroup") || name.eq_ignore_ascii_case("colgroup") {
                FosterContext::Hostile
            } else {
                FosterContext::Transparent
            }
        }
        _ => FosterContext::Transparent,
    }
}

/// Return the browser parsing context that prevents a nested boundary sentinel
/// from becoming an active custom element.
#[inline]
fn boundary_parent_scope(name: &str) -> Option<&'static str> {
    match name.len() {
        3 if name.eq_ignore_ascii_case("svg") => Some("<svg> foreign content"),
        3 if name.eq_ignore_ascii_case("xmp") => Some("<xmp> raw-text content"),
        4 if name.eq_ignore_ascii_case("math") => Some("<math> foreign content"),
        5 if name.eq_ignore_ascii_case("title") => Some("<title> text content"),
        6 if name.eq_ignore_ascii_case("iframe") => Some("<iframe> raw-text content"),
        6 if name.eq_ignore_ascii_case("script") => Some("<script> raw-text content"),
        7 if name.eq_ignore_ascii_case("noembed") => Some("<noembed> raw-text content"),
        8 if name.eq_ignore_ascii_case("template") => Some("<template> inert content"),
        8 if name.eq_ignore_ascii_case("textarea") => Some("<textarea> text content"),
        8 if name.eq_ignore_ascii_case("noframes") => Some("<noframes> raw-text content"),
        8 if name.eq_ignore_ascii_case("noscript") => Some("<noscript> inert content"),
        9 if name.eq_ignore_ascii_case("plaintext") => Some("<plaintext> text content"),
        _ => None,
    }
}

#[inline]
pub(crate) fn is_html_text_only_tag(tag_name: &str) -> bool {
    match tag_name.len() {
        3 => tag_name.eq_ignore_ascii_case("xmp"),
        5 => tag_name.eq_ignore_ascii_case("title"),
        6 => tag_name.eq_ignore_ascii_case("script") || tag_name.eq_ignore_ascii_case("iframe"),
        7 => tag_name.eq_ignore_ascii_case("noembed"),
        8 => tag_name.eq_ignore_ascii_case("textarea") || tag_name.eq_ignore_ascii_case("noframes"),
        9 => tag_name.eq_ignore_ascii_case("plaintext"),
        _ => false,
    }
}

fn find_boundary_tag_offset(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while let Some(rel) = text[i..].find("<boundary") {
        let pos = i + rel;
        let end = pos + "<boundary".len();
        if bytes
            .get(end)
            .is_some_and(|&b| b.is_ascii_whitespace() || b == b'/' || b == b'>')
        {
            return Some(pos);
        }
        i = end;
    }
    None
}

#[inline]
fn is_html_text_only_scope(scope: Option<&str>) -> bool {
    // Explicit allowlist of the raw-text/RCDATA scopes returned by
    // `boundary_parent_scope`, so a new scope value must be deliberately
    // added here to become text-only rather than silently defaulting to it.
    // `<template> inert content` and "component host content" are
    // intentionally excluded: both parse normal (escaped) child content.
    matches!(
        scope,
        Some(
            "<xmp> raw-text content"
                | "<title> text content"
                | "<iframe> raw-text content"
                | "<script> raw-text content"
                | "<noembed> raw-text content"
                | "<textarea> text content"
                | "<noframes> raw-text content"
                | "<noscript> inert content"
                | "<plaintext> text content"
        )
    )
}

#[inline]
fn is_disallowed_message_text_scope(scope: &str) -> bool {
    matches!(
        scope,
        "<script> raw-text content"
            | "<xmp> raw-text content"
            | "<iframe> raw-text content"
            | "<noembed> raw-text content"
            | "<noframes> raw-text content"
            | "<plaintext> text content"
    )
}

/// Strategy for how component CSS is delivered in rendered output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum CssStrategy {
    /// Emit `<link rel="stylesheet" href="component.css">` tags (default).
    #[default]
    Link,
    /// Embed CSS content in `<style>` tags within the component.
    Style,
    /// Register each component's CSS module as a `<script type="importmap">`
    /// data-URI entry. The client runtime applies the registered sheet via
    /// the document's adopted stylesheets.
    Module,
}

impl std::fmt::Display for CssStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CssStrategy::Link => write!(f, "link"),
            CssStrategy::Style => write!(f, "style"),
            CssStrategy::Module => write!(f, "module"),
        }
    }
}

impl std::str::FromStr for CssStrategy {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "link" => Ok(CssStrategy::Link),
            "style" => Ok(CssStrategy::Style),
            "module" => Ok(CssStrategy::Module),
            other => Err(format!(
                "Unknown CSS strategy: {other}. Use \"link\", \"style\", or \"module\"."
            )),
        }
    }
}

/// Default DOM strategy for components without an authored declarative Shadow root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum DomStrategy {
    /// Wrap unwrapped component content in an open declarative Shadow root.
    #[default]
    Shadow,
    /// Render unwrapped component content directly in Light DOM.
    Light,
}

impl std::fmt::Display for DomStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shadow => write!(f, "shadow"),
            Self::Light => write!(f, "light"),
        }
    }
}

impl std::str::FromStr for DomStrategy {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "shadow" => Ok(Self::Shadow),
            "light" => Ok(Self::Light),
            other => Err(format!(
                "Unknown DOM strategy: {other}. Use \"shadow\" or \"light\"."
            )),
        }
    }
}

/// Strategy for preserving legal comments in generated output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum LegalComments {
    /// Strip every HTML and CSS comment.
    None,
    /// Preserve legal CSS comments inline and strip all other comments.
    #[default]
    Inline,
}

impl std::fmt::Display for LegalComments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LegalComments::None => write!(f, "none"),
            LegalComments::Inline => write!(f, "inline"),
        }
    }
}

impl std::str::FromStr for LegalComments {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "none" => Ok(LegalComments::None),
            "inline" => Ok(LegalComments::Inline),
            other => Err(format!(
                "Unknown legal comments strategy: {other}. Use \"none\" or \"inline\"."
            )),
        }
    }
}

/// Build/output options that affect parser-generated component templates.
#[derive(Debug, Clone, Default)]
pub struct ParserOptions {
    /// Strategy for how component CSS is delivered.
    pub css_strategy: CssStrategy,
    /// Fallback DOM strategy for components without an authored Shadow root.
    pub dom_strategy: DomStrategy,
    /// Link-mode CSS filename/href options.
    pub css_link_options: CssLinkOptions,
    /// Legal comment preservation strategy.
    pub legal_comments: LegalComments,
    /// Minify component `.css` files and inline `<style>` tags during build.
    pub minify: bool,
}

impl ParserOptions {
    /// Create parser output options.
    ///
    /// # Errors
    ///
    /// Returns [`ParserError::Css`] when Link-mode CSS link options are invalid.
    pub fn try_new(
        css_strategy: CssStrategy,
        dom_strategy: DomStrategy,
        css_file_name_template: &str,
        legal_comments: LegalComments,
    ) -> Result<Self> {
        let css_link_options = if css_strategy == CssStrategy::Link {
            CssLinkOptions::try_new(css_file_name_template.to_string())?
        } else {
            CssLinkOptions::deferred(css_file_name_template.to_string())
        };

        Ok(Self {
            css_strategy,
            dom_strategy,
            css_link_options,
            legal_comments,
            minify: false,
        })
    }

    /// Enable or disable CSS minification for component `.css` files and inline `<style>` tags.
    #[must_use]
    pub fn with_minify(mut self, minify: bool) -> Self {
        self.minify = minify;
        self
    }
}

impl From<DomStrategy> for ParserOptions {
    fn from(dom_strategy: DomStrategy) -> Self {
        Self {
            dom_strategy,
            ..Self::default()
        }
    }
}

impl From<CssStrategy> for ParserOptions {
    fn from(css_strategy: CssStrategy) -> Self {
        Self {
            css_strategy,
            ..Self::default()
        }
    }
}

impl From<(CssStrategy, DomStrategy)> for ParserOptions {
    fn from((css_strategy, dom_strategy): (CssStrategy, DomStrategy)) -> Self {
        Self {
            css_strategy,
            dom_strategy,
            ..Self::default()
        }
    }
}

/// Framework plugin to load for build-time and render-time processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Plugin {
    /// Deprecated compatibility alias for the FAST 2 hydration plugin.
    #[cfg_attr(feature = "cli", value(name = "fast"))]
    Fast,
    /// Deprecated FAST 2 hydration plugin with legacy marker output.
    #[cfg_attr(feature = "cli", value(name = "fast-v2"))]
    FastV2,
    /// FAST 3 hydration plugin with compact marker output.
    #[cfg_attr(feature = "cli", value(name = "fast-v3"))]
    FastV3,
    /// WebUI plugin — full component model with shadow DOM support.
    #[cfg_attr(feature = "cli", value(name = "webui"))]
    WebUI,
}

impl std::fmt::Display for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Plugin::Fast => write!(f, "fast"),
            Plugin::FastV2 => write!(f, "fast-v2"),
            Plugin::FastV3 => write!(f, "fast-v3"),
            Plugin::WebUI => write!(f, "webui"),
        }
    }
}

impl std::str::FromStr for Plugin {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "fast" => Ok(Plugin::Fast),
            "fast-v2" => Ok(Plugin::FastV2),
            "fast-v3" => Ok(Plugin::FastV3),
            "webui" => Ok(Plugin::WebUI),
            other => Err(format!(
                "Unknown plugin: {other}. Use \"webui\", \"fast-v3\", \"fast-v2\", or \"fast\"."
            )),
        }
    }
}

/// Counter for generating unique fragment IDs.
struct FragmentIdCounter {
    /// Map of counter types to their current values.
    counters: HashMap<String, usize>,
}

impl FragmentIdCounter {
    /// Create a new fragment ID counter.
    fn new() -> Self {
        Self {
            counters: HashMap::new(),
        }
    }

    /// Generate a unique fragment ID.
    fn next_id(&mut self, prefix: &str) -> String {
        let count = self.counters.entry(prefix.to_string()).or_insert(0);
        *count += 1;
        format!("{}-{}", prefix, count)
    }

    fn has_generated(&self, id: &str) -> bool {
        let Some((prefix, number)) = id.rsplit_once('-') else {
            return false;
        };
        self.counters.get(prefix).is_some_and(|count| {
            number
                .parse::<usize>()
                .is_ok_and(|number| number > 0 && number <= *count)
        })
    }
}

#[derive(Default)]
struct NamedForLoops {
    entries: HashMap<String, NamedFor>,
}

struct NamedFor {
    item: String,
    offset: usize,
    defined: bool,
}

impl NamedForLoops {
    fn register(&mut self, owner: &str, id: &str, item: &str, site: (bool, usize)) -> Result<()> {
        let (definition, offset) = site;
        if let Some(entry) = self.entries.get_mut(id) {
            if definition && entry.defined {
                return Err(named_for_error(
                    owner,
                    codes::DUPLICATE_FOR_ID,
                    "duplicate named <for> definition",
                    id,
                    "define the body once per file and use a self-closing <for id=\"...\" each=\"...\" /> to reuse it",
                )
                .into());
            }
            if entry.item != item {
                return Err(named_for_error(
                    owner,
                    codes::INCOMPATIBLE_FOR_ITEM,
                    "inconsistent item variable for named <for>",
                    id,
                    &format!(
                        "use each=\"{} in collection\" at every reference to this id",
                        entry.item
                    ),
                )
                .into());
            }
            entry.defined |= definition;
        } else {
            self.entries.insert(
                id.to_string(),
                NamedFor {
                    item: item.to_string(),
                    offset,
                    defined: definition,
                },
            );
        }
        Ok(())
    }

    fn validate(&self, owner: &str, source: &str) -> Result<()> {
        let missing = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.defined)
            .min_by_key(|(_, entry)| entry.offset);
        if let Some((id, entry)) = missing {
            return Err(named_for_error(
                owner,
                codes::UNKNOWN_FOR_ID,
                "unknown named <for> definition",
                id,
                "add a <for> with this id and a body in the same file; definitions in other files are not visible",
            )
            .at_offset(source, entry.offset)
            .into());
        }
        Ok(())
    }
}

fn parse_for_each<'a>(owner: &str, each: &'a str) -> Result<(&'a str, &'a str)> {
    let mut parts = each.split_whitespace();
    let (Some(item), Some("in"), Some(collection), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid_for_each(owner, each, codes::INVALID_FOR_EACH));
    };
    let allowed = |value: &str| {
        value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' || byte == b'.'
        })
    };
    if !allowed(item) || !allowed(collection) {
        return Err(invalid_for_each(owner, each, codes::INVALID_FOR_IDENTIFIER));
    }
    Ok((item, collection))
}

fn validate_for_id<'a>(owner: &str, tag: &html::Tag<'a>) -> Result<Option<&'a str>> {
    let mut id = None;
    let mut id_count = 0;
    for attr in tag.attrs() {
        match attr.name {
            "template" => return Err(unsupported_for_template(owner)),
            "id" => {
                id = Some(attr.value.unwrap_or_default());
                id_count += 1;
            }
            _ => {}
        }
    }
    let Some(id) = id else {
        return Ok(None);
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        || id_count != 1
    {
        return Err(named_for_error(
            owner,
            codes::INVALID_FOR_ID,
            "invalid <for> id",
            id,
            "use one non-empty static id containing letters, digits, '_' or '-'",
        )
        .into());
    }
    Ok(Some(id))
}

fn strip_condition_braces(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix("{{")
        .and_then(|value| value.strip_suffix("}}"))
        .map_or(value, str::trim)
}

pub(crate) fn is_valid_js_identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

pub(crate) fn is_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn is_valid_dotted_member_path(path: &str) -> bool {
    let mut parts = path.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if !is_valid_js_identifier(first) {
        return false;
    }
    parts.all(|part| is_valid_js_identifier(part) || is_ascii_digits(part))
}

fn is_valid_binding_ident(segment: &str) -> bool {
    if segment.is_ascii() {
        return is_valid_js_identifier(segment);
    }
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// Returns `true` when `path` is a valid WebUI dotted state binding path
/// (identifier root followed by `.`-separated identifier or index segments).
#[inline]
pub(crate) fn is_valid_binding_path(path: &str) -> bool {
    let mut parts = path.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if !is_valid_binding_ident(first) {
        return false;
    }
    parts.all(|part| is_valid_binding_ident(part) || is_ascii_digits(part))
}

#[cold]
#[inline(never)]
pub(crate) fn binding_expression_help(expr: &str) -> &'static str {
    if expr.bytes().any(|b| {
        matches!(
            b,
            b'?' | b':'
                | b'='
                | b'!'
                | b'&'
                | b'|'
                | b'+'
                | b'-'
                | b'*'
                | b'/'
                | b'<'
                | b'>'
                | b'('
                | b')'
                | b'['
                | b']'
        )
    }) {
        "expressions like `==`, `? :`, arithmetic, or calls are not supported in `{{...}}` text/attribute bindings; compute the value in state, or use `<if>` / `?attr=\"{{cond}}\"`"
    } else {
        "use a dotted state path such as `{{name}}` or `{{user.name}}`"
    }
}

pub(crate) fn is_valid_repeat_key_subpath(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('.')
            .all(|part| is_valid_js_identifier(part) || is_ascii_digits(part))
}

pub(crate) fn parse_relative_repeat_key_expr(
    owner: &str,
    item_var: &str,
    raw: &str,
) -> Result<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("{{")
        .and_then(|v| v.strip_suffix("}}"))
        .filter(|v| !v.starts_with('{') && !v.ends_with('}'))
        .map(str::trim);
    let Some(key) = inner else {
        return Err(for_key_expr_error(owner, item_var, raw).into());
    };
    if key == item_var {
        return Ok(String::new());
    }
    if let Some(rel) = key.strip_prefix(item_var).and_then(|r| r.strip_prefix('.')) {
        if is_valid_repeat_key_subpath(rel) {
            return Ok(rel.to_string());
        }
    }
    Err(for_key_expr_error(owner, item_var, raw).into())
}

pub(crate) fn parse_for_tag_key(
    owner: &str,
    item_var: &str,
    tag: &html::Tag<'_>,
    is_reference: bool,
) -> Result<Option<String>> {
    let mut found = None;
    for attr in tag.attrs() {
        if attr.name != "key" {
            continue;
        }
        if found.is_some() {
            return Err(duplicate_for_tag_key_error(owner).into());
        }
        if is_reference {
            return Err(reference_for_key_error(owner).into());
        }
        let raw = attr.value.unwrap_or_default();
        found = Some(parse_relative_repeat_key_expr(owner, item_var, raw)?);
    }
    Ok(found)
}

#[cold]
#[inline(never)]
fn for_key_expr_error(owner: &str, item_var: &str, key: &str) -> Diagnostic {
    Diagnostic::error("invalid repeat key expression")
        .code(codes::INVALID_FOR_KEY)
        .component(owner)
        .snippet(key)
        .help(format!(
            "use key=\"{{{{{item_var}}}}}\" or key=\"{{{{{item_var}.id}}}}\" on <for> or on its first concrete child element"
        ))
}

#[cold]
#[inline(never)]
fn duplicate_for_tag_key_error(owner: &str) -> Diagnostic {
    Diagnostic::error("duplicate key attribute on <for>")
        .code(codes::INVALID_FOR_KEY)
        .component(owner)
        .element("for")
        .snippet("key")
        .help("specify at most one key attribute on <for>")
}

#[cold]
#[inline(never)]
fn reference_for_key_error(owner: &str) -> Diagnostic {
    Diagnostic::error("key is not allowed on a self-closing <for> reference")
        .code(codes::INVALID_FOR_KEY)
        .component(owner)
        .element("for")
        .snippet("key")
        .help("place key on the <for id=\"...\"> definition; references inherit it automatically")
}

/// Returns true for HTML5 ASCII whitespace characters:
/// space, tab, LF, FF (`\x0c`), and CR.
#[inline]
pub(crate) fn is_html_ascii_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// Returns true for HTML5 ASCII-whitespace-only text that contains a line break.
///
/// Non-ASCII Unicode spaces such as U+00A0 (NBSP) are visible content in HTML
/// and return `false` here so both SSR and compiled client markup retain them.
pub(crate) fn is_formatting_whitespace(content: &str) -> bool {
    let mut line_break = false;
    for b in content.bytes() {
        match b {
            b'\n' | b'\r' => line_break = true,
            b' ' | b'\t' | 0x0c => {}
            _ => return false,
        }
    }
    line_break
}

/// Returns true when `html` contains any ASCII line break (`\n` or `\r`),
/// meaning formatting-whitespace preservation can change its parsed text nodes.
#[inline]
pub(crate) fn contains_line_break(html: &str) -> bool {
    html.bytes().any(|b| b == b'\n' || b == b'\r')
}

/// Propagate per-block sensitivity flags transitively across a callee adjacency
/// list in O(V + E) time using a reverse caller graph and worklist (iterative,
/// cycle-safe).
pub(crate) fn propagate_callee_sensitivity(sensitive: &mut [bool], calls: &[Vec<usize>]) {
    let n = sensitive.len();
    let mut callers: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut worklist = Vec::new();
    for (caller, callees) in calls.iter().enumerate() {
        if sensitive[caller] {
            worklist.push(caller);
        } else {
            for &callee in callees {
                if callee < n {
                    callers[callee].push(caller);
                }
            }
        }
    }
    while let Some(node) = worklist.pop() {
        for &caller in &callers[node] {
            if !sensitive[caller] {
                sensitive[caller] = true;
                worklist.push(caller);
            }
        }
    }
}

/// Elements whose first immediate LF is ignored by HTML5 parsing.
#[inline]
pub(crate) fn ignores_initial_lf_tag(name: &str) -> bool {
    match name.len() {
        3 => name.eq_ignore_ascii_case("pre"),
        7 => name.eq_ignore_ascii_case("listing"),
        8 => name.eq_ignore_ascii_case("textarea"),
        _ => false,
    }
}

/// Elements whose formatting whitespace (including newline-only text nodes)
/// must be preserved in both SSR and compiled client templates.
#[inline]
pub(crate) fn preserves_whitespace_tag(name: &str) -> bool {
    match name.len() {
        3 => name.eq_ignore_ascii_case("pre") || name.eq_ignore_ascii_case("xmp"),
        5 => name.eq_ignore_ascii_case("style"),
        6 => name.eq_ignore_ascii_case("script"),
        7 => name.eq_ignore_ascii_case("listing"),
        8 => name.eq_ignore_ascii_case("textarea") || name.eq_ignore_ascii_case("template"),
        9 => name.eq_ignore_ascii_case("plaintext"),
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn locate_for_error(error: ParserError, element: &Element<'_>) -> ParserError {
    match error {
        ParserError::Template(diagnostic) => (*diagnostic)
            .at_offset(element.source(), element.start)
            .into(),
        other => other,
    }
}

#[cold]
#[inline(never)]
fn invalid_for_each(owner: &str, each: &str, code: &'static str) -> ParserError {
    Diagnostic::error("invalid <for> each expression")
        .code(code)
        .component(owner)
        .element("for")
        .snippet(format!("each=\"{each}\""))
        .help("use each=\"item in collection\" without braces; item and collection names may use only letters, digits, '_', '-', and '.'")
        .into()
}

#[cold]
#[inline(never)]
fn unsupported_for_template(owner: &str) -> ParserError {
    Diagnostic::error("unsupported <for> template attribute")
        .code(codes::INVALID_FOR_ID)
        .component(owner)
        .element("for")
        .snippet("template")
        .help("replace template with id on the loop definition and every reference; named loops are local to their file")
        .into()
}

#[cold]
#[inline(never)]
fn named_for_error(
    owner: &str,
    code: &'static str,
    title: &str,
    id: &str,
    help: &str,
) -> Diagnostic {
    Diagnostic::error(title)
        .code(code)
        .component(owner)
        .element("for")
        .snippet(format!("id=\"{id}\""))
        .help(help)
}

struct ParseContext {
    fragments: Vec<WebUIFragment>,
    raw_buffer: String,
}

struct PendingBoundary {
    declaration_id: u32,
}

struct ActiveBoundaryParse {
    declaration_id: u32,
    start_fragment_index: usize,
    body_depth: usize,
    has_fallback: bool,
}

#[derive(Clone, Copy)]
enum ExplicitDeferReason {
    DeferAttr,
    Fallback,
}

struct BoundaryGraphEdge {
    target: String,
}

/// A `<for>` callsite, used to name the offending repeat in a diagnostic.
struct RepeatSite<'a> {
    owner: &'a str,
    item: &'a str,
    collection: &'a str,
}

/// A boundary declaration a `<for>` repeat body can reach.
struct RepeatBoundaryViolation {
    repeat_owner: String,
    each: String,
    boundary_owner: String,
    boundary_name: String,
}

/// Push every record a route subtree renders into `targets`.
fn push_route_records<'a>(targets: &mut Vec<&'a str>, root: &'a WebUiFragmentRoute) {
    let mut pending = vec![root];
    while let Some(route) = pending.pop() {
        targets.push(route.fragment_id.as_str());
        targets.push(route.content_fragment_id.as_str());
        targets.push(route.pending_component.as_str());
        targets.push(route.error_component.as_str());
        pending.extend(route.children.iter());
    }
}

/// Push every record `list` renders through a lexical child edge.
fn push_child_records<'a>(list: &'a FragmentList, targets: &mut Vec<&'a str>) {
    for fragment in &list.fragments {
        match fragment.fragment.as_ref() {
            Some(Fragment::Component(component)) => targets.push(&component.fragment_id),
            Some(Fragment::IfCond(if_cond)) => targets.push(&if_cond.fragment_id),
            Some(Fragment::ForLoop(for_loop)) => targets.push(&for_loop.fragment_id),
            Some(Fragment::Route(route)) => push_route_records(targets, route),
            _ => {}
        }
    }
}

#[derive(Default)]
struct FragmentCssTokens {
    definitions: Vec<String>,
    fallback_chains: Vec<CssFallbackChain>,
}

/// CSS token analysis produced from the parsed template/component graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssTokenAnalysis {
    /// Sorted, deduplicated token candidates stored in the protocol.
    pub protocol_tokens: Vec<String>,
    /// Fallback chains that still need theme/literal coverage after local and
    /// ancestor custom-property definitions are considered.
    pub fallback_chains: Vec<CssFallbackChain>,
    /// Source location of each unresolved token's first `var()` usage, keyed by
    /// token name. Used to point theme-validation diagnostics at the offending
    /// CSS. Build-time only; never serialized.
    pub(crate) token_sites: HashMap<String, TokenSite>,
}

/// Where an unresolved CSS token is first referenced, for diagnostics.
///
/// `owner` is a file-like label (`my-card.css`, or the entry file for inline
/// `<style>`). `position`/`snippet` are populated for component CSS where the
/// source is a standalone file; inline styles record the owner only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TokenSite {
    owner: String,
    position: Option<(usize, usize)>,
    snippet: Option<String>,
}

enum ParseOp<'a> {
    Parse {
        range: Range<usize>,
        depth: usize,
    },
    /// Flush zero-width inlined fragment stylesheet sites anchored at the exact
    /// closing boundary of a parsed range (e.g. `<div><empty-css-frag></empty-css-frag></div>`
    /// or EOF) while still inside the owning `<if>`/`<for>` scope.
    FlushStyleSites(usize),
    EmitClose(&'a str),
    EndComponent(&'a str),
    EndHead(&'a str),
    EndBody(&'a str),
    CompleteBoundary {
        boundary: PendingBoundary,
    },
    CompleteBoundaryFallback {
        parent: ParseContext,
        fragment_id: String,
    },
    /// Restore [`HtmlParser::foster_context_depth`] to the saved value when
    /// leaving an element that changed it.
    ///
    /// Save/restore of the single overwritten value keeps ancestor tracking
    /// allocation-free: no ancestor stack is retained.
    RestoreFosterDepth(u32),
    /// Restore the enclosing component/raw/inert context after its child range
    /// has been parsed.
    RestoreBoundaryParentScope(Option<&'static str>),
    /// Restore [`HtmlParser::shadow_template_depth`] after leaving a
    /// declarative `<template shadowrootmode="...">`.
    RestoreShadowTemplateDepth(usize),
    RestoreStyleSourceScope,
    /// Restore [`HtmlParser::in_interactive_select`] after leaving a `<select>`
    /// or inert `<template>` that changed it.
    RestoreInteractiveSelect(bool),
    /// Restore [`HtmlParser::preserve_whitespace`] after leaving a
    /// whitespace-preserving element.
    RestorePreserveWhitespace(bool),
    /// Restore [`HtmlParser::markup_namespace`] after leaving an element that
    /// changed the HTML/SVG/MathML namespace.
    RestoreNamespace(plugin::webui::MarkupNamespace),
    PopOpenElement,
    CompleteFor {
        parent: ParseContext,
        item: String,
        collection: String,
        fragment_id: String,
        named_definition: bool,
        previous_for_depth: usize,
        previous_virtual_for_depth: usize,
        virtual_config: Option<Box<webui_protocol::VirtualRepeatConfig>>,
    },
    CompleteIf {
        parent: ParseContext,
        condition: ConditionExpr,
        fragment_id: String,
        lazy: bool,
    },
}

fn rewrite_for_loop_ids(fragments: &mut [WebUIFragment], rewrites: &[(String, String)]) {
    for fragment in fragments {
        if let Some(Fragment::ForLoop(repeat)) = fragment.fragment.as_mut() {
            if let Some((_, to)) = rewrites
                .iter()
                .find(|(from, _)| from == &repeat.fragment_id)
            {
                repeat.fragment_id.clone_from(to);
            }
        }
    }
}

fn named_for_variant_id(
    base_scoped_id: &str,
    ns: plugin::webui::MarkupNamespace,
    preserve_ws: bool,
) -> String {
    if ns == plugin::webui::MarkupNamespace::Html && !preserve_ws {
        base_scoped_id.to_owned()
    } else {
        format!(
            "{base_scoped_id}~c{}",
            ns.index() * 2 + usize::from(preserve_ws)
        )
    }
}

struct NamedForWsVariant {
    base_scoped_id: String,
    def_range: Option<(Range<usize>, usize, plugin::webui::MarkupNamespace, bool)>,
    used_contexts: u16,
    built_contexts: u16,
}

enum TokenGraphOp<'a> {
    EnterFragment(&'a str),
    ExitFragment(&'a str),
    EnterComponent(&'a str),
    EnterRoute(&'a WebUiFragmentRoute),
    ExitDefinitions(&'a [String]),
}

impl Default for HtmlParser {
    fn default() -> Self {
        Self::new()
    }
}

/// Parser for WebUI directives.
pub struct HtmlParser {
    /// CSS parser.
    css_parser: CssParser,

    /// Fragment ID counter.
    id_counter: FragmentIdCounter,

    /// Condition parser for parsing conditions in directives.
    condition_parser: ConditionParser,

    /// Handlebars parser for parsing handlebars expressions.
    handlebars_parser: HandlebarsParser,

    /// Component registry for WebUI components.
    component_registry: ComponentRegistry,

    /// Map of fragment IDs to their fragments
    fragment_records: WebUIFragmentRecords,

    /// Non-fatal parser advisories collected while parsing templates.
    warnings: Vec<Diagnostic>,

    /// Buffer for accumulating raw content
    raw_buffer: String,

    /// Parser output options for generated component templates.
    options: ParserOptions,

    /// Optional parser plugin for framework-specific behavior.
    plugin: Option<Box<dyn ParserPlugin>>,

    /// Static component behavior copied from the plugin at construction.
    component_processing: ComponentProcessing,

    /// Declarative Shadow DOM analysis resolved once per component tag.
    component_dom_analyses: HashMap<String, ComponentDomAnalysis>,

    /// Top-level fragments parsed by callers. Token graph traversal starts
    /// from these roots after parsing completes.
    token_roots: Vec<String>,

    /// CSS custom property definitions and fallback chains from inline
    /// `<style>` tags, keyed by owning fragment id.
    fragment_css_tokens: HashMap<String, FragmentCssTokens>,

    /// Fragment IDs currently being parsed, used to reject recursive component
    /// references before they can recurse through template parsing.
    in_progress_fragments: HashSet<String>,

    /// The fragment ID (entry file or component tag) currently being parsed.
    /// Used to name the owning template in authoring [`Diagnostic`]s.
    current_fragment_id: String,

    loop_owner_indices: HashMap<String, usize>,
    named_for_loops: NamedForLoops,
    named_for_fragment_ids: HashSet<String>,

    /// Next protocol-wide compile-time boundary declaration identity.
    next_boundary_declaration_id: u32,
    lazy_ordinal: usize,

    /// Authored boundary names keyed by their owning entry/component template.
    boundary_names_by_owner: HashMap<String, HashSet<String>>,

    /// `true` while parsing is inside an open `<boundary>`, used to
    /// reject a nested boundary.
    in_boundary: bool,

    /// Active `<boundary>` parse metadata for direct-child `<fallback>` validation.
    active_boundary: Option<ActiveBoundaryParse>,

    /// `true` while parsing inside a `<boundary>`'s `<fallback>` body.
    in_fallback: bool,

    /// Nesting depth inside declarative `<template shadowrootmode="...">`.
    shadow_template_depth: usize,

    /// Boundary declarations authored directly inside `<template shadowrootmode>`.
    shadow_authored_boundaries: HashSet<u32>,

    /// Fragment records directly entered while inside `<template shadowrootmode>`.
    shadow_entered_records: HashSet<String>,

    /// Boundary declarations whose authoring explicitly requires out-of-order deferral.
    explicit_defer_boundaries: HashMap<u32, ExplicitDeferReason>,

    /// Number of boundary scopes surrounding the current reusable-template
    /// callsite. Kept separate from lexical `in_boundary` so component syntax
    /// is analyzed independently while island-owned module entries stay
    /// excluded from critical preloads.
    boundary_ancestor_depth: usize,

    /// Number of currently open native `<body>` elements. A depth rather than
    /// a boolean preserves the parent state while recursively parsing a
    /// component template.
    body_depth: usize,

    /// Number of lexical `<for>` scopes in the current template. Boundaries in
    /// such scopes can occur repeatedly and therefore require an authored key.
    for_depth: usize,

    /// Number of enclosing virtualized `<for>` scopes in the current template.
    virtual_for_depth: usize,

    /// Open native HTML elements in the current template parse for validating
    /// virtualized `<for>` host containers and `#id` scroll roots.
    open_elements: Vec<virtual_repeat::OpenElementInfo>,

    /// True only while parsing a template whose source contains `virtual-`,
    /// avoiding open-element allocations on ordinary templates.
    track_open_elements: bool,

    /// Fragment/component IDs that directly contain at least one virtualized `<for>`.
    virtual_owners: HashSet<String>,

    /// Shadow-DOM component IDs that emitted a `shadow_styles:` opening hook.
    shadow_template_owners: Vec<String>,

    /// Number of runtime route-content scopes currently being parsed.
    route_depth: usize,

    /// Number of enclosing elements whose HTML insertion mode would
    /// foster-parent an unknown element such as the generated
    /// `<webui-hydrate>` sentinel.
    ///
    /// Non-zero means a `<boundary>` here would be split from its
    /// payload script by the browser's parser, so it must be rejected at build
    /// time. `<td>`/`<th>`/`<caption>` reset it to `0` because those switch
    /// back to "in body" insertion rules.
    foster_context_depth: u32,

    /// Enclosing component host content or native raw/inert HTML context.
    ///
    /// A generated sentinel in any of these contexts is either text or lives
    /// in an inert fragment, so it cannot commit a streaming boundary.
    boundary_parent_scope: Option<&'static str>,
    opaque_style_source_scope: bool,
    /// True while inside an enclosing `<select>` with `@change` or `@input`.
    in_interactive_select: bool,
    /// True while inside a whitespace-preserving element (`<pre>`, `<textarea>`,
    /// `<listing>`, `<script>`, `<style>`, inert `<template>`, `<xmp>`, `<plaintext>`).
    preserve_whitespace: bool,
    /// Effective HTML/SVG/MathML markup namespace of the active element.
    markup_namespace: plugin::webui::MarkupNamespace,
    /// Named `<for>` definitions and requested `(namespace, whitespace)` contexts.
    named_for_ws_variants: Vec<NamedForWsVariant>,
    /// O(1) lookup from `base_scoped_id` into `named_for_ws_variants`.
    named_for_ws_index: HashMap<String, usize>,
    /// True while compiling a secondary whitespace variant of a shared named `<for>`.
    specializing_named_for_ws: bool,
    /// Incremental forward `(line, column)` cursor for non-fatal warnings in the
    /// current template source.
    warning_line_cursor: diagnostic::LineCursor,
    /// True while parsing a transformed `built.ssr` component template rather
    /// than authored HTML directly, so any detected `native-control-attribute`
    /// warning is resolved against the component's authored HTML once parsing
    /// succeeds.
    parsing_transformed_component: bool,
    /// Set when a transformed component template triggers at least one
    /// `native-control-attribute` warning during `parse_range`.
    component_native_control_warning: bool,
    /// Byte cursor into the authored HTML of a transformed component so
    /// repeated condition warnings resolve to their respective source offsets.
    authored_condition_warning_offset: usize,

    /// `src` of every authored `<script type="module">` outside any
    /// `<boundary>`, in document order, from the current top-level parse.
    ///
    /// These are the page's critical module entries. The build resolves each
    /// against the projection manifest to emit `<link rel="modulepreload">`
    /// for the shared chunks they statically import, which the browser's
    /// preload scanner cannot discover on its own.
    ///
    /// Scripts *inside* a boundary are deliberately excluded: an island loader
    /// is meant to be requested only when the parser reaches its chunk, so
    /// preloading it would undo the deferral the author asked for.
    /// Explicit `fetchpriority="low"` modules are excluded for the same reason.
    module_entry_srcs: Vec<String>,
    /// Static `<script type="module" src="...">` URLs outside `<boundary>`,
    /// including `fetchpriority="low"` modules. Used by build-time analysis
    /// (such as `<if lazy>` static-import defeat checks) that must inspect
    /// every module entry the browser executes, without promoting low-priority
    /// scripts to `<link rel="modulepreload">`.
    all_module_entry_srcs: Vec<String>,
    /// Component asset roots that must retain standalone component entries and
    /// style-closure component payloads.
    component_asset_roots: HashSet<String>,
    /// Component tags proven externally client-owned (e.g. via projection
    /// manifests or explicit module mappings without sibling `.ts`/`.js` files).
    external_client_owned_tags: HashSet<String>,
    /// Whether compile-time inlining of eligible pure Light-DOM scriptless leaf
    /// components is enabled for this parser instance.
    inline_scriptless_light_dom: bool,
    /// Whether client projection manifests may arrive after `prepare_build()`.
    allow_late_manifests: bool,
    /// Active build-time plan for `<template w-inline>` hostless fragments.
    fragment_plan: Option<inline_light_dom::fragment::FragmentPlan>,
    /// Active build-time plan for inlining eligible pure Light-DOM scriptless
    /// leaf components.
    inline_plan: Option<inline_light_dom::InlinePlan>,
    /// Sorted byte offsets in the currently parsed component HTML corresponding
    /// to already-inlined `<leaf-tag>` host elements.
    current_inlined_host_offsets: Vec<usize>,
    /// Sorted `(byte_offset, css_tag)` sites in the currently parsed component
    /// HTML for CSS-bearing leaves inlined at `byte_offset`.
    current_inlined_style_sites: Vec<(usize, String)>,
    /// `(fragment_index, css_tag)` pairs recorded while parsing the active
    /// fragment list.
    current_fragment_inlined_styles: Vec<(usize, String)>,
    /// Saved parent `current_fragment_inlined_styles` frames for nested `<for>`
    /// / `<if>` scopes (only pushed when `current_inlined_style_sites` is non-empty,
    /// keeping `ParseContext`/`ParseOp` at exact baseline size).
    saved_fragment_inlined_styles: Vec<Vec<(usize, String)>>,
    /// Per-fragment-id interleaved `(fragment_index, css_tag)` style dependencies
    /// contributed by compile-time inlined Light-DOM leaves.
    inlined_style_deps: HashMap<String, Vec<(usize, String)>>,
    /// Set of CSS-bearing leaf component tags that were compile-time inlined.
    inlined_style_components: HashSet<String>,
    /// Leaf component tags whose authored native-control warnings were already
    /// collected.
    emitted_inlined_warnings: HashSet<String>,
    /// Materialized parent component tags that have inlined each leaf tag.
    /// Used to preserve all-or-nothing consistency if a subsequent root `parse`
    /// materializes a previously inlined leaf.
    inlined_parents_by_leaf: HashMap<String, Vec<String>>,
}

struct BuiltComponentTemplate {
    ssr: String,
    artifact: Option<String>,
    uses_shadow_dom: bool,
    style: Option<OwnedComponentStyle>,
    inlined_host_offsets: Vec<usize>,
    inlined_style_sites: Vec<(usize, String)>,
    inlined_tags: Vec<String>,
}

/// Owned form of [`plugin::ComponentStyleDelivery`], held for the lifetime of a
/// built component template so plugin context can borrow from it.
enum OwnedComponentStyle {
    Link(String),
    Inline(String),
    Adopted(String),
}

#[derive(Clone, Copy)]
struct ComponentStyleInjection<'a> {
    css_snippet: Option<&'a str>,
    adopted_specifier: Option<&'a str>,
}

#[derive(Clone, Copy)]
struct ComponentTemplateMode {
    preserve_runtime_attrs: bool,
    policy_wrapper: bool,
    // Emit inline CSS after bindings for clients that scan braces.
    styles_at_end: bool,
}

impl BuiltComponentTemplate {
    fn artifact(&self) -> &str {
        self.artifact.as_deref().unwrap_or(&self.ssr)
    }

    fn plugin_context<'a>(&'a self, component: &'a Component) -> ComponentBuildContext<'a> {
        ComponentBuildContext {
            component,
            template: self.artifact(),
            uses_shadow_dom: self.uses_shadow_dom,
            style: self.style.as_ref().map(|style| match style {
                OwnedComponentStyle::Link(href) => plugin::ComponentStyleDelivery::Link { href },
                OwnedComponentStyle::Inline(css) => plugin::ComponentStyleDelivery::Inline { css },
                OwnedComponentStyle::Adopted(specifier) => {
                    plugin::ComponentStyleDelivery::Adopted { specifier }
                }
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InlineFragmentMode {
    /// `<template w-inline>`: hostless fragment (0 wrapper elements).
    Hostless,
    /// `<template w-inline="host">`: wrapper-preserving compile-time Light DOM component.
    Host,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ComponentDomAnalysis {
    pub(crate) uses_shadow_dom: bool,
    /// Byte range of the authored declarative Shadow DOM root, when present.
    pub(crate) authored_shadow_root: Option<(usize, usize)>,
    /// Content range of a sole bare `<template>` that explicitly selects Light
    /// DOM.
    pub(crate) authored_light_root: Option<(usize, usize)>,
    /// Content range and mode of a sole `<template w-inline>` compile-time component.
    pub(crate) inline_fragment_root: Option<((usize, usize), InlineFragmentMode)>,
}

struct ShadowRootModeOccurrence<'a> {
    element_start: usize,
    element_end: usize,
    element_name: &'a str,
    has_closing_tag: bool,
    dynamically_bound: bool,
    attr_offset: usize,
    value: Option<&'a str>,
}

struct ShadowRootOptionOccurrence<'a> {
    attr_name: &'static str,
    element_start: usize,
    element_end: usize,
    dynamically_bound: bool,
    attr_offset: usize,
    value: Option<&'a str>,
}

#[derive(Default)]
struct ShadowRootOptions<'a> {
    delegates_focus: Option<ShadowRootOptionOccurrence<'a>>,
    clonable: Option<ShadowRootOptionOccurrence<'a>>,
    serializable: Option<ShadowRootOptionOccurrence<'a>>,
    reference_target: Option<ShadowRootOptionOccurrence<'a>>,
}

struct ShadowRootOptionError<'a> {
    attr_name: &'static str,
    title: &'a str,
    help: &'a str,
}

#[cfg(test)]
fn analyze_component_dom(
    tag_name: &str,
    source: &str,
    fallback: DomStrategy,
) -> Result<ComponentDomAnalysis> {
    analyze_component_dom_with_diagnostic_source(tag_name, source, fallback, None)
}

fn analyze_component_dom_with_diagnostic_source(
    tag_name: &str,
    source: &str,
    fallback: DomStrategy,
    diagnostic_source: Option<&str>,
) -> Result<ComponentDomAnalysis> {
    let mut ranges = Vec::with_capacity(8);
    ranges.push((0..source.len(), true));
    let mut top_level_element_count = 0usize;
    let mut top_level_root_start = 0usize;
    let mut has_top_level_content = false;
    let mut bare_template_root = None;
    let mut shadow_mode = None;
    let mut shadow_options = ShadowRootOptions::default();
    let mut slot_offset = None;

    while let Some((range, top_level)) = ranges.pop() {
        for event in Walker::new_range(source, range.start, range.end) {
            match event {
                Event::Text(text) if top_level && !text.trim().is_empty() => {
                    has_top_level_content = true;
                }
                Event::Declaration(_) if top_level => {
                    has_top_level_content = true;
                }
                Event::Element(element) => {
                    if top_level {
                        top_level_element_count += 1;
                        top_level_root_start = element.start;
                        bare_template_root = (element.name().eq_ignore_ascii_case("template")
                            && !element.self_closing()
                            && element.attrs().next().is_none())
                        .then_some((element.content_start, element.content_end));
                    }

                    for attr in element.attrs() {
                        let attr_name = attr.name.trim_prefix([':', '?']);
                        let option_slot = match attr_name.len() {
                            14 if attr_name.eq_ignore_ascii_case("shadowrootmode") => {
                                if shadow_mode.is_some() {
                                    return Err(invalid_shadow_root_mode_error(
                                        tag_name,
                                        DiagnosticSite::new(
                                            source,
                                            diagnostic_source,
                                            element.start + attr.raw_range.start,
                                        ),
                                        "a component may declare only one `shadowrootmode`",
                                        "keep one `shadowrootmode=\"open\"` attribute on the sole top-level `<template>`",
                                    ));
                                }
                                shadow_mode = Some(ShadowRootModeOccurrence {
                                    element_start: element.start,
                                    element_end: element.close_end(),
                                    element_name: element.name(),
                                    has_closing_tag: !element.self_closing()
                                        && element.close_end() > element.content_end(),
                                    dynamically_bound: attr.name != attr_name
                                        || attr.value.is_some_and(HtmlParser::contains_handlebars),
                                    attr_offset: element.start + attr.raw_range.start,
                                    value: attr.value,
                                });
                                None
                            }
                            18 if attr_name.eq_ignore_ascii_case("shadowrootclonable") => {
                                Some((&mut shadow_options.clonable, "shadowrootclonable"))
                            }
                            22 if attr_name.eq_ignore_ascii_case("shadowrootserializable") => {
                                Some((&mut shadow_options.serializable, "shadowrootserializable"))
                            }
                            24 if attr_name.eq_ignore_ascii_case("shadowrootdelegatesfocus") => {
                                Some((
                                    &mut shadow_options.delegates_focus,
                                    "shadowrootdelegatesfocus",
                                ))
                            }
                            25 if attr_name.eq_ignore_ascii_case("shadowrootreferencetarget") => {
                                Some((
                                    &mut shadow_options.reference_target,
                                    "shadowrootreferencetarget",
                                ))
                            }
                            _ => None,
                        };
                        if let Some((slot, canonical)) = option_slot {
                            let attr_offset = element.start + attr.raw_range.start;
                            record_shadow_root_option(
                                slot,
                                tag_name,
                                DiagnosticSite::new(source, diagnostic_source, attr_offset),
                                ShadowRootOptionOccurrence {
                                    attr_name: canonical,
                                    element_start: element.start,
                                    element_end: element.close_end(),
                                    dynamically_bound: attr.name != attr_name
                                        || attr.value.is_some_and(HtmlParser::contains_handlebars),
                                    attr_offset,
                                    value: attr.value,
                                },
                            )?;
                        }
                    }

                    if slot_offset.is_none() && element.name().eq_ignore_ascii_case("slot") {
                        slot_offset = Some(element.start);
                    }

                    let name = element.name();
                    let raw_text = name.eq_ignore_ascii_case("script")
                        || name.eq_ignore_ascii_case("style")
                        || name.eq_ignore_ascii_case("textarea")
                        || name.eq_ignore_ascii_case("title");
                    if element.content_end() > element.inner().start && !raw_text {
                        ranges.push((element.inner(), false));
                    }
                }
                Event::Text(_)
                | Event::Comment(_)
                | Event::Declaration(_)
                | Event::ClosingTag(_) => {}
            }
        }
    }

    let authored_shadow_root = match shadow_mode {
        Some(mode) => {
            let value = mode.value;
            if mode.dynamically_bound {
                return Err(invalid_shadow_root_mode_error(
                    tag_name,
                    DiagnosticSite::new(source, diagnostic_source, mode.attr_offset),
                    "`shadowrootmode` must be a static attribute",
                    "replace the binding with `shadowrootmode=\"open\"` on the sole top-level `<template>`",
                ));
            }
            if value.is_some_and(|value| value.eq_ignore_ascii_case("closed")) {
                return Err(invalid_shadow_root_mode_error(
                    tag_name,
                    DiagnosticSite::new(source, diagnostic_source, mode.attr_offset),
                    "`shadowrootmode=\"closed\"` is not supported",
                    "use `shadowrootmode=\"open\"`; WebUI requires an open root for hydration and style delivery",
                ));
            }
            if !value.is_some_and(|value| value.eq_ignore_ascii_case("open")) {
                return Err(invalid_shadow_root_mode_error(
                    tag_name,
                    DiagnosticSite::new(source, diagnostic_source, mode.attr_offset),
                    "`shadowrootmode` must be `open`",
                    "set the attribute to `shadowrootmode=\"open\"`",
                ));
            }
            if top_level_element_count != 1
                || has_top_level_content
                || mode.element_start != top_level_root_start
                || !mode.element_name.eq_ignore_ascii_case("template")
                || !mode.has_closing_tag
            {
                return Err(invalid_shadow_root_mode_error(
                    tag_name,
                    DiagnosticSite::new(source, diagnostic_source, mode.attr_offset),
                    "the declarative Shadow DOM wrapper must be the sole top-level element",
                    "wrap the complete component in one top-level `<template shadowrootmode=\"open\">`",
                ));
            }
            Some((mode.element_start, mode.element_end))
        }
        None => None,
    };

    validate_shadow_root_options(
        tag_name,
        source,
        diagnostic_source,
        shadow_options,
        authored_shadow_root,
    )?;

    let inline_fragment_root = validate_inline_and_root_template(
        tag_name,
        source,
        diagnostic_source,
        top_level_element_count == 1 && !has_top_level_content,
        authored_shadow_root.is_some(),
    )?;

    let authored_light_root = if authored_shadow_root.is_none()
        && inline_fragment_root.is_none()
        && top_level_element_count == 1
        && !has_top_level_content
    {
        bare_template_root
    } else {
        None
    };
    let uses_shadow_dom = authored_shadow_root.is_some()
        || (inline_fragment_root.is_none()
            && authored_light_root.is_none()
            && fallback == DomStrategy::Shadow);
    if !uses_shadow_dom && inline_fragment_root.is_none() {
        if let Some(offset) = slot_offset {
            return Err(light_dom_slot_error(
                tag_name,
                DiagnosticSite::new(source, diagnostic_source, offset),
            ));
        }
    }

    Ok(ComponentDomAnalysis {
        uses_shadow_dom,
        authored_shadow_root,
        authored_light_root,
        inline_fragment_root,
    })
}

fn validate_shadow_root_options(
    tag_name: &str,
    source: &str,
    diagnostic_source: Option<&str>,
    options: ShadowRootOptions<'_>,
    authored_shadow_root: Option<(usize, usize)>,
) -> Result<()> {
    for occurrence in [
        options.delegates_focus,
        options.clonable,
        options.serializable,
    ]
    .into_iter()
    .flatten()
    {
        validate_shadow_root_boolean_option(
            tag_name,
            DiagnosticSite::new(source, diagnostic_source, occurrence.attr_offset),
            occurrence,
            authored_shadow_root,
        )?;
    }
    if let Some(occurrence) = options.reference_target {
        validate_shadow_root_reference_target(
            tag_name,
            DiagnosticSite::new(source, diagnostic_source, occurrence.attr_offset),
            occurrence,
            authored_shadow_root,
        )?;
    }
    Ok(())
}

fn record_shadow_root_option<'a>(
    slot: &mut Option<ShadowRootOptionOccurrence<'a>>,
    tag_name: &str,
    site: DiagnosticSite<'_>,
    occurrence: ShadowRootOptionOccurrence<'a>,
) -> Result<()> {
    if slot.is_some() {
        return Err(duplicate_shadow_root_option_error(
            tag_name,
            site,
            occurrence.attr_name,
        ));
    }
    *slot = Some(occurrence);
    Ok(())
}

#[cold]
#[inline(never)]
fn duplicate_shadow_root_option_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    attr_name: &'static str,
) -> ParserError {
    let title = format!("a component may declare only one `{attr_name}`");
    let help = format!(
        "keep one `{attr_name}` attribute on the sole top-level `<template shadowrootmode=\"open\">`"
    );
    invalid_shadow_root_option_error(
        tag_name,
        site,
        ShadowRootOptionError {
            attr_name,
            title: &title,
            help: &help,
        },
    )
}

fn validate_shadow_root_boolean_option(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    occurrence: ShadowRootOptionOccurrence<'_>,
    authored_shadow_root: Option<(usize, usize)>,
) -> Result<()> {
    let attr_name = occurrence.attr_name;
    if occurrence.dynamically_bound {
        return Err(invalid_shadow_root_boolean_dynamic_error(
            tag_name, site, attr_name,
        ));
    }
    if let Some(value) = occurrence.value {
        if !value.is_empty() && !value.eq_ignore_ascii_case(attr_name) {
            return Err(invalid_shadow_root_boolean_value_error(
                tag_name, site, attr_name,
            ));
        }
    }
    if authored_shadow_root != Some((occurrence.element_start, occurrence.element_end)) {
        return Err(invalid_shadow_root_misplaced_error(
            tag_name, site, attr_name,
        ));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid_shadow_root_boolean_dynamic_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    attr_name: &'static str,
) -> ParserError {
    let title = format!("`{attr_name}` must be a static attribute");
    let help = format!(
        "replace the binding with static `{attr_name}` on the sole top-level `<template shadowrootmode=\"open\">`"
    );
    invalid_shadow_root_option_error(
        tag_name,
        site,
        ShadowRootOptionError {
            attr_name,
            title: &title,
            help: &help,
        },
    )
}

#[cold]
#[inline(never)]
fn invalid_shadow_root_boolean_value_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    attr_name: &'static str,
) -> ParserError {
    let title = format!("`{attr_name}` is a boolean attribute and cannot take a value");
    let help = format!("write bare `{attr_name}` to enable it, or omit it to disable it");
    invalid_shadow_root_option_error(
        tag_name,
        site,
        ShadowRootOptionError {
            attr_name,
            title: &title,
            help: &help,
        },
    )
}

#[cold]
#[inline(never)]
fn invalid_shadow_root_misplaced_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    attr_name: &'static str,
) -> ParserError {
    let title = format!(
        "`{attr_name}` must be declared on the top-level `<template shadowrootmode=\"open\">`"
    );
    let help =
        format!("move `{attr_name}` onto the sole top-level `<template shadowrootmode=\"open\">`");
    invalid_shadow_root_option_error(
        tag_name,
        site,
        ShadowRootOptionError {
            attr_name,
            title: &title,
            help: &help,
        },
    )
}

fn validate_shadow_root_reference_target(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    occurrence: ShadowRootOptionOccurrence<'_>,
    authored_shadow_root: Option<(usize, usize)>,
) -> Result<()> {
    if occurrence.dynamically_bound {
        return Err(invalid_shadow_root_option_error(
            tag_name,
            site,
            ShadowRootOptionError {
                attr_name: "shadowrootreferencetarget",
                title: "`shadowrootreferencetarget` must be a static attribute",
                help: "replace the binding with a static `shadowrootreferencetarget=\"<id>\"` on the sole top-level `<template shadowrootmode=\"open\">`",
            },
        ));
    }
    let decoded = occurrence.value.map(html_escape::decode_html_entities);
    if decoded.as_deref().is_none_or(str::is_empty) {
        return Err(invalid_shadow_root_option_error(
            tag_name,
            site,
            ShadowRootOptionError {
                attr_name: "shadowrootreferencetarget",
                title: "`shadowrootreferencetarget` must specify a non-empty target ID",
                help: "set `shadowrootreferencetarget=\"<id>\"` to the static `id` of an element inside the Shadow root",
            },
        ));
    }
    if decoded
        .as_deref()
        .is_some_and(|value| value.bytes().any(|b| b.is_ascii_whitespace()))
    {
        return Err(invalid_shadow_root_option_error(
            tag_name,
            site,
            ShadowRootOptionError {
                attr_name: "shadowrootreferencetarget",
                title: "`shadowrootreferencetarget` must be a valid element ID without whitespace",
                help: "set `shadowrootreferencetarget=\"<id>\"` to a single non-empty element ID with no spaces",
            },
        ));
    }
    if authored_shadow_root != Some((occurrence.element_start, occurrence.element_end)) {
        return Err(invalid_shadow_root_misplaced_error(
            tag_name,
            site,
            "shadowrootreferencetarget",
        ));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid_shadow_root_mode_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    title: &str,
    help: &str,
) -> ParserError {
    let (source, offset) = site.resolve(DiagnosticTarget::Attribute("shadowrootmode"));
    Diagnostic::error(title)
        .code(codes::INVALID_SHADOW_ROOT_MODE)
        .component(tag_name)
        .at_offset(source, offset)
        .snippet(source_line_snippet(source, offset))
        .help(help)
        .into()
}

#[cold]
#[inline(never)]
fn invalid_shadow_root_option_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    error: ShadowRootOptionError<'_>,
) -> ParserError {
    let (source, offset) = site.resolve(DiagnosticTarget::Attribute(error.attr_name));
    Diagnostic::error(error.title)
        .code(codes::INVALID_SHADOW_ROOT_OPTION)
        .component(tag_name)
        .at_offset(source, offset)
        .snippet(source_line_snippet(source, offset))
        .help(error.help)
        .into()
}

#[cold]
#[inline(never)]
fn light_dom_slot_error(tag_name: &str, site: DiagnosticSite<'_>) -> ParserError {
    let (source, offset) = site.resolve(DiagnosticTarget::Element("slot"));
    Diagnostic::error("native `<slot>` projection requires Shadow DOM or compile-time Light DOM expansion")
        .code(codes::LIGHT_DOM_SLOT)
        .component(tag_name)
        .element("slot")
        .at_offset(source, offset)
        .snippet(source_line_snippet(source, offset))
        .help(
            "wrap the complete component template in `<template shadowrootmode=\"open\">` for Shadow DOM `<slot>`, or `<template w-inline>` for a compile-time hostless Light DOM fragment",
        )
        .into()
}

fn validate_inline_and_root_template(
    tag_name: &str,
    source: &str,
    diagnostic_source: Option<&str>,
    sole_top_level_element: bool,
    has_shadow_root: bool,
) -> Result<Option<((usize, usize), InlineFragmentMode)>> {
    if inline_light_dom::slots::contains_ascii_case_insensitive(source, b"w-inline") {
        if let Some(res) =
            check_inline_fragment_root(tag_name, source, diagnostic_source, sole_top_level_element)
        {
            return res.map(Some);
        }
    }
    if sole_top_level_element && !has_shadow_root {
        validate_light_root_template_attrs(tag_name, source, diagnostic_source)?;
    }
    Ok(None)
}

fn check_inline_fragment_root(
    tag_name: &str,
    source: &str,
    diagnostic_source: Option<&str>,
    sole_top_level_element: bool,
) -> Option<Result<((usize, usize), InlineFragmentMode)>> {
    let mut ranges = vec![(0..source.len(), true)];
    let mut root_span: Option<((usize, usize), InlineFragmentMode)> = None;
    while let Some((range, top_level)) = ranges.pop() {
        for event in Walker::new_range(source, range.start, range.end) {
            let Event::Element(el) = event else {
                continue;
            };
            for attr in el.attrs() {
                let base = attr.name.trim_prefix([':', '?']);
                if base.eq_ignore_ascii_case("w-inline") {
                    let offset = el.start + attr.raw_range.start;
                    let site = DiagnosticSite::new(source, diagnostic_source, offset);
                    if !top_level
                        || !sole_top_level_element
                        || !el.name().eq_ignore_ascii_case("template")
                        || el.self_closing()
                        || el.close_end() <= el.content_end()
                    {
                        return Some(Err(invalid_inline_fragment_error(
                            tag_name,
                            site,
                            "`w-inline` must sit on the sole top-level `<template w-inline>` wrapper",
                            "wrap the entire fragment component in `<template w-inline>...</template>`",
                        )));
                    }
                    let mode = if attr.name != base {
                        return Some(Err(invalid_inline_fragment_error(
                            tag_name,
                            site,
                            "`w-inline` must be a static compile-time attribute",
                            "use `<template w-inline>` (hostless) or `<template w-inline=\"host\">` (wrapper-preserving)",
                        )));
                    } else {
                        match attr.value {
                            None | Some("" | "fragment") => InlineFragmentMode::Hostless,
                            Some("host") => InlineFragmentMode::Host,
                            Some(_) => {
                                return Some(Err(invalid_inline_fragment_error(
                                    tag_name,
                                    site,
                                    "invalid `w-inline` mode; expected empty, `\"fragment\"`, or `\"host\"`",
                                    "use `<template w-inline>` for a hostless fragment or `<template w-inline=\"host\">` to preserve the outer host element",
                                )));
                            }
                        }
                    };
                    if el.attrs().count() > 1 {
                        return Some(Err(invalid_inline_fragment_error(
                            tag_name,
                            site,
                            "`<template w-inline>` cannot combine with `shadowrootmode`, `w-render`, `w-hydrate`, or root `@event` attributes",
                            "keep `<template w-inline>` free of other attributes; bind `@event` on an inner element or at the call site",
                        )));
                    }
                    root_span = Some(((el.content_start, el.content_end), mode));
                }
            }
            let name = el.name();
            let raw_text = name.eq_ignore_ascii_case("script")
                || name.eq_ignore_ascii_case("style")
                || name.eq_ignore_ascii_case("textarea")
                || name.eq_ignore_ascii_case("title");
            if el.content_end() > el.inner().start && !raw_text {
                ranges.push((el.inner(), false));
            }
        }
    }
    root_span.map(Ok)
}

fn validate_light_root_template_attrs(
    tag_name: &str,
    source: &str,
    diagnostic_source: Option<&str>,
) -> Result<()> {
    let (trimmed, base_offset) = html::leading_content(source.trim_end());
    let Some(tag) = html::parse_tag(trimmed) else {
        return Ok(());
    };
    if tag.closing || !tag.name.eq_ignore_ascii_case("template") {
        return Ok(());
    }
    let has_root_directive = tag
        .attrs()
        .any(|a| is_component_root_directive_attr(a.name));
    if !has_root_directive {
        return Ok(());
    }
    for attr in tag.attrs() {
        if !is_component_root_directive_attr(attr.name) {
            return Err(invalid_root_template_attribute_error(
                tag_name,
                DiagnosticSite::new(
                    source,
                    diagnostic_source,
                    base_offset + attr.raw_range.start,
                ),
                attr.name,
            ));
        }
    }
    Ok(())
}

#[inline]
pub(crate) fn is_component_root_directive_attr(name: &str) -> bool {
    name.starts_with('@') || matches!(name, "w-render" | "w-hydrate" | "w-reserve-block-size")
}

pub(crate) fn is_root_directive_template_wrapper(html: &str) -> bool {
    let (trimmed, _) = html::leading_content(html.trim_end());
    let Some(tag) = html::parse_tag(trimmed) else {
        return false;
    };
    if tag.closing || tag.self_closing || !tag.name.eq_ignore_ascii_case("template") {
        return false;
    }
    let mut has_directive = false;
    for attr in tag.attrs() {
        if attr.name.eq_ignore_ascii_case("shadowrootmode")
            || attr.name.eq_ignore_ascii_case("w-inline")
        {
            return false;
        }
        if !is_component_root_directive_attr(attr.name) {
            return false;
        }
        has_directive = true;
    }
    if !has_directive {
        return false;
    }
    let Some((_, close_end)) = html::find_matching_end_in_html(trimmed, tag.name, tag.close + 1)
    else {
        return false;
    };
    html::leading_content(&trimmed[close_end..]).0.is_empty()
}

#[cold]
#[inline(never)]
fn invalid_inline_fragment_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    title: &str,
    help: &str,
) -> ParserError {
    let (source, offset) = site.resolve(DiagnosticTarget::Attribute("w-inline"));
    Diagnostic::error(title)
        .code(codes::INVALID_INLINE_FRAGMENT)
        .component(tag_name)
        .element("template")
        .at_offset(source, offset)
        .snippet(source_line_snippet(source, offset))
        .help(help)
        .into()
}

#[cold]
#[inline(never)]
fn invalid_root_template_attribute_error(
    tag_name: &str,
    site: DiagnosticSite<'_>,
    attr_name: &str,
) -> ParserError {
    let (source, offset) = site.resolve(DiagnosticTarget::Element("template"));
    Diagnostic::error(format!(
        "unsupported attribute `{attr_name}` on component root `<template>` wrapper"
    ))
    .code(codes::INVALID_ROOT_TEMPLATE_ATTRIBUTE)
    .component(tag_name)
    .element("template")
    .at_offset(source, offset)
    .snippet(source_line_snippet(source, offset))
    .help(
        "remove HTML attributes from the root `<template>` wrapper (only `shadowrootmode`, `w-render`, `w-hydrate`, `w-reserve-block-size`, `w-inline`, and `@event` are valid on a component root `<template>`)",
    )
    .into()
}

#[derive(Clone, Copy)]
struct DiagnosticSite<'a> {
    source: &'a str,
    authored_source: Option<&'a str>,
    offset: usize,
}

impl<'a> DiagnosticSite<'a> {
    fn new(source: &'a str, authored_source: Option<&'a str>, offset: usize) -> Self {
        Self {
            source,
            authored_source,
            offset,
        }
    }

    fn resolve(self, target: DiagnosticTarget) -> (&'a str, usize) {
        let Some(authored_source) = self.authored_source else {
            return (self.source, self.offset);
        };
        let transformed_offsets = diagnostic_target_offsets(self.source, target);
        let occurrence = transformed_offsets
            .iter()
            .position(|offset| *offset == self.offset)
            .unwrap_or(0);
        let authored_offsets = diagnostic_target_offsets(authored_source, target);
        authored_offsets
            .get(occurrence)
            .copied()
            .map_or((self.source, self.offset), |offset| {
                (authored_source, offset)
            })
    }
}

#[derive(Clone, Copy)]
enum DiagnosticTarget {
    Element(&'static str),
    Attribute(&'static str),
}

#[cold]
#[inline(never)]
fn diagnostic_target_offsets(source: &str, target: DiagnosticTarget) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut ranges = Vec::with_capacity(4);
    ranges.push(0..source.len());

    while let Some(range) = ranges.pop() {
        for event in Walker::new_range(source, range.start, range.end) {
            let Event::Element(element) = event else {
                continue;
            };
            match target {
                DiagnosticTarget::Element(name) if element.name().eq_ignore_ascii_case(name) => {
                    offsets.push(element.start);
                }
                DiagnosticTarget::Attribute(name) => {
                    for attr in element.attrs() {
                        let attr_name = attr.name.trim_prefix([':', '?']);
                        if attr_name.eq_ignore_ascii_case(name) {
                            offsets.push(element.start + attr.raw_range.start);
                        }
                    }
                }
                DiagnosticTarget::Element(_) => {}
            }

            let name = element.name();
            let raw_text = name.eq_ignore_ascii_case("script")
                || name.eq_ignore_ascii_case("style")
                || name.eq_ignore_ascii_case("textarea")
                || name.eq_ignore_ascii_case("title");
            if element.content_end() > element.inner().start && !raw_text {
                ranges.push(element.inner());
            }
        }
    }
    offsets.sort_unstable();
    offsets
}

struct ComponentTemplateInput<'a> {
    tag_name: &'a str,
    html: &'a str,
    artifact_html: Option<&'a str>,
    authored_html: Option<&'a str>,
    css_content: Option<&'a str>,
    artifact_needed: bool,
}

fn add_token_definitions<'a>(
    definitions: &'a [String],
    available_counts: &mut HashMap<&'a str, usize>,
) {
    for definition in definitions {
        let count = available_counts.entry(definition.as_str()).or_insert(0);
        *count += 1;
    }
}

fn remove_token_definitions(definitions: &[String], available_counts: &mut HashMap<&str, usize>) {
    for definition in definitions {
        if let Some(count) = available_counts.get_mut(definition.as_str()) {
            if *count == 1 {
                available_counts.remove(definition.as_str());
            } else {
                *count -= 1;
            }
        }
    }
}

/// Accumulators for the token-graph walk: the unresolved fallback chains and
/// the per-token source locations, grouped so walk helpers stay within the
/// argument-count budget.
#[derive(Default)]
struct UnresolvedTokens {
    chains: Vec<CssFallbackChain>,
    sites: HashMap<String, TokenSite>,
}

fn record_unresolved_requirements(
    source: &[CssFallbackChain],
    available_counts: &HashMap<&str, usize>,
    owner: &str,
    css_source: Option<(&str, &[usize])>,
    out: &mut UnresolvedTokens,
) {
    for (index, requirement) in source.iter().enumerate() {
        let tokens: Vec<String> = requirement
            .tokens
            .iter()
            .filter(|token| !available_counts.contains_key(token.as_str()))
            .cloned()
            .collect();
        if tokens.is_empty() {
            continue;
        }
        for token in &tokens {
            if !out.sites.contains_key(token) {
                out.sites.insert(
                    token.clone(),
                    token_site(
                        owner,
                        css_source.map(|(css, offsets)| (css, offsets[index])),
                        token,
                    ),
                );
            }
        }
        out.chains.push(CssFallbackChain {
            tokens,
            has_literal_fallback: requirement.has_literal_fallback,
        });
    }
}

// Locate a surviving var() usage, or record only the owner for inline styles.
#[cold]
#[inline(never)]
fn token_site(owner: &str, css_source: Option<(&str, usize)>, token: &str) -> TokenSite {
    let (position, snippet) =
        match css_source.and_then(|(css, start)| locate_css_token(css, token, start)) {
            Some((line, column, snippet)) => (Some((line, column)), Some(snippet)),
            None => (None, None),
        };
    TokenSite {
        owner: owner.to_string(),
        position,
        snippet,
    }
}

// Locate token within a surviving var() call starting at start.
#[cold]
#[inline(never)]
fn locate_css_token(css: &str, token: &str, start: usize) -> Option<(usize, usize, String)> {
    let bytes = css.as_bytes();
    let name = token.as_bytes();
    let mut index = start;
    while index + 2 + name.len() <= bytes.len() {
        match bytes[index] {
            b'"' | b'\'' => {
                index = css_scan::quoted_end(css, index);
                continue;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = css_scan::block_comment_end(css, index);
                continue;
            }
            b'/' if comment_policy::is_css_line_comment_start(css, index) => {
                index = comment_policy::find_css_line_comment_end(css, index + 2);
                continue;
            }
            b'\\' => {
                index = css_scan::css_escape_end(bytes, index, bytes.len());
                continue;
            }
            _ => {}
        }
        let is_prefixed = bytes[index] == b'-'
            && bytes[index + 1] == b'-'
            && bytes.get(index + 2..index + 2 + name.len()) == Some(name);
        if is_prefixed {
            let after = index + 2 + name.len();
            let is_exact_name = bytes
                .get(after)
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_'));
            if is_exact_name {
                let mut cursor = after;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                // `--token:` is a definition, not the usage we want to point at.
                if bytes.get(cursor) != Some(&b':') {
                    let (line, column) = diagnostic::line_column(css, index);
                    return Some((line, column, source_line_snippet(css, index)));
                }
            }
        }
        index += 1;
    }
    None
}

/// Extract the trimmed line containing byte `offset`, capped so minified input
/// does not produce a wall-of-text snippet.
fn source_line_snippet(source: &str, offset: usize) -> String {
    const MAX_SNIPPET: usize = 80;
    let start = source[..offset].rfind('\n').map_or(0, |n| n + 1);
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |n| offset + n);
    let line = source[start..end].trim();
    if line.chars().count() > MAX_SNIPPET {
        let truncated: String = line.chars().take(MAX_SNIPPET).collect();
        format!("{truncated}…")
    } else {
        line.to_string()
    }
}

/// File-like owner label for a component's standalone CSS
/// (`my-card` → `my-card.css`), used as the `--> owner:line:column` prefix.
fn css_owner_label(tag_name: &str) -> String {
    let mut label = String::with_capacity(tag_name.len() + 4);
    label.push_str(tag_name);
    label.push_str(".css");
    label
}

impl CssTokenAnalysis {
    /// Validate the required CSS tokens against a loaded design-token theme.
    ///
    /// A token is *required* in every theme only when it appears in at least one
    /// unresolved `var()` chain with **no** literal CSS fallback. A chain such as
    /// `var(--x, 16px)` provides its own value, so `--x` stays in
    /// [`protocol_tokens`](Self::protocol_tokens) for runtime resolution (the
    /// theme value still wins when present) but does not fail the build when the
    /// theme omits it. The chain/theme policy lives in
    /// [`webui_tokens::validate_chain_tokens`]; this only adapts its
    /// [`webui_tokens::TokenError`] into a structured [`Diagnostic`].
    ///
    /// # Errors
    ///
    /// Returns [`ParserError::Template`] with a stable diagnostic code when a
    /// required token is missing from a theme. Theme token values are trusted and
    /// their transitive references are left to browser CSS semantics.
    pub fn validate_theme_tokens(&self, theme: &webui_tokens::TokenFile) -> Result<()> {
        webui_tokens::validate_chain_tokens(&self.fallback_chains, theme)
            .map_err(|source| self.theme_token_error(source, theme))
    }

    /// CSS tokens used **only** with a literal `var()` fallback and defined in no
    /// theme — likely typos that callers may surface as non-fatal advisories.
    ///
    /// Thin wrapper over [`webui_tokens::unthemed_literal_fallback_tokens`].
    #[must_use]
    pub fn unthemed_literal_fallback_tokens(&self, theme: &webui_tokens::TokenFile) -> Vec<String> {
        webui_tokens::unthemed_literal_fallback_tokens(&self.fallback_chains, theme)
    }

    /// Structured, color-free advisories for CSS tokens used only with a
    /// literal `var()` fallback and defined in no theme — almost always typos.
    ///
    /// Returned as warning-severity [`Diagnostic`]s so hosts render them with
    /// the same location/snippet/`help:` layout as errors (the CLI colorizes;
    /// other hosts use the plain [`Diagnostic::body`]). Each carries the token's
    /// source location and a `did you mean --…?` suggestion.
    #[must_use]
    pub fn theme_token_warnings(&self, theme: &webui_tokens::TokenFile) -> Vec<Diagnostic> {
        let mut warnings = Vec::new();
        for token in webui_tokens::unthemed_literal_fallback_tokens(&self.fallback_chains, theme) {
            let help = match closest_theme_token(&token, theme.themes.values()) {
                Some(suggestion) => {
                    format!("did you mean --{suggestion}? otherwise the literal fallback is used")
                }
                None => format!(
                    "define --{token} in the theme, or keep its literal fallback if intentional"
                ),
            };
            let diag = self.locate_diagnostic(
                Diagnostic::warning(format!("unthemed CSS token --{token}"))
                    .code(codes::UNTHEMED_TOKEN)
                    .help(help),
                &token,
            );
            warnings.push(diag);
        }
        warnings
    }

    /// Adapt a [`webui_tokens::TokenError`] into a structured [`Diagnostic`],
    /// enriching it with the token's source location and a `did you mean …?`
    /// suggestion drawn from the theme's own tokens.
    #[cold]
    #[inline(never)]
    fn theme_token_error(
        &self,
        source: webui_tokens::TokenError,
        theme: &webui_tokens::TokenFile,
    ) -> ParserError {
        match source {
            webui_tokens::TokenError::MissingToken {
                theme: theme_name,
                token,
            } => {
                // The error title + snippet already say the token is missing
                // from the theme, so the help only adds what isn't obvious: the
                // likely-typo suggestion and the local-definition escape hatch.
                let help =
                    match closest_theme_token(&token, theme.themes.get(&theme_name).into_iter()) {
                        Some(suggestion) => {
                            format!("did you mean --{suggestion}? otherwise define it locally")
                        }
                        None => {
                            "define it locally if it should not come from the theme".to_string()
                        }
                    };
                self.locate_diagnostic(
                    Diagnostic::error("missing theme token")
                        .code(codes::MISSING_THEME_TOKEN)
                        .help(help),
                    &token,
                )
                .into()
            }
            other => ParserError::Generic(format!("Theme token validation failed: {other}")),
        }
    }

    /// Attach `token`'s recorded source location (owner, `line:column`, snippet)
    /// to `diag`. Falls back to a `--token` snippet when no location is known.
    fn locate_diagnostic(&self, diag: Diagnostic, token: &str) -> Diagnostic {
        let Some(site) = self.token_sites.get(token) else {
            return diag.snippet(format!("--{token}"));
        };
        let mut diag = diag.component(site.owner.clone());
        if let Some((line, column)) = site.position {
            diag = diag.position(line, column);
        }
        match &site.snippet {
            Some(snippet) => diag.snippet(snippet.clone()),
            None => diag.snippet(format!("--{token}")),
        }
    }
}

/// Closest theme token to `target` by Levenshtein distance across the given
/// theme token maps, considering each theme's keys. Sorted for determinism.
#[cold]
#[inline(never)]
fn closest_theme_token<'a>(
    target: &str,
    themes: impl Iterator<Item = &'a std::collections::HashMap<String, String>>,
) -> Option<String> {
    let mut names: Vec<&str> = themes
        .flat_map(|theme| theme.keys().map(String::as_str))
        .collect();
    names.sort_unstable();
    names.dedup();
    crate::suggest::closest_match(target, names.into_iter()).map(ToOwned::to_owned)
}

impl HtmlParser {
    /// Create a new directive parser with default parser options.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(ParserOptions::default())
    }

    /// Create a new directive parser with explicit parser options.
    #[must_use]
    pub fn with_options(options: impl Into<ParserOptions>) -> Self {
        let options = options.into();

        Self {
            component_registry: ComponentRegistry::with_options(
                options.legal_comments,
                options.minify,
            ),
            css_parser: CssParser::new(),
            id_counter: FragmentIdCounter::new(),
            condition_parser: ConditionParser::new(),
            handlebars_parser: HandlebarsParser::new(),
            raw_buffer: String::new(),
            fragment_records: WebUIFragmentRecords::new(),
            warnings: Vec::new(),
            options,
            plugin: None,
            component_processing: ComponentProcessing::default(),
            component_dom_analyses: HashMap::new(),
            token_roots: Vec::new(),
            fragment_css_tokens: HashMap::new(),
            in_progress_fragments: HashSet::new(),
            current_fragment_id: String::new(),
            loop_owner_indices: HashMap::new(),
            named_for_loops: NamedForLoops::default(),
            named_for_fragment_ids: HashSet::new(),
            next_boundary_declaration_id: 0,
            lazy_ordinal: 0,
            boundary_names_by_owner: HashMap::new(),
            in_boundary: false,
            active_boundary: None,
            in_fallback: false,
            shadow_template_depth: 0,
            shadow_authored_boundaries: HashSet::new(),
            shadow_entered_records: HashSet::new(),
            explicit_defer_boundaries: HashMap::new(),
            boundary_ancestor_depth: 0,
            body_depth: 0,
            for_depth: 0,
            virtual_for_depth: 0,
            open_elements: Vec::new(),
            track_open_elements: false,
            virtual_owners: HashSet::new(),
            shadow_template_owners: Vec::new(),
            route_depth: 0,
            foster_context_depth: 0,
            boundary_parent_scope: None,
            opaque_style_source_scope: false,
            in_interactive_select: false,
            preserve_whitespace: false,
            markup_namespace: plugin::webui::MarkupNamespace::Html,
            named_for_ws_variants: Vec::new(),
            named_for_ws_index: HashMap::new(),
            specializing_named_for_ws: false,
            warning_line_cursor: diagnostic::LineCursor::new(),
            parsing_transformed_component: false,
            component_native_control_warning: false,
            authored_condition_warning_offset: 0,
            module_entry_srcs: Vec::new(),
            all_module_entry_srcs: Vec::new(),
            component_asset_roots: HashSet::new(),
            external_client_owned_tags: HashSet::new(),
            inline_scriptless_light_dom: false,
            allow_late_manifests: false,
            fragment_plan: None,
            inline_plan: None,
            current_inlined_host_offsets: Vec::new(),
            current_inlined_style_sites: Vec::new(),
            current_fragment_inlined_styles: Vec::new(),
            saved_fragment_inlined_styles: Vec::new(),
            inlined_style_deps: HashMap::new(),
            inlined_style_components: HashSet::new(),
            emitted_inlined_warnings: HashSet::new(),
            inlined_parents_by_leaf: HashMap::new(),
        }
    }

    /// Create a new parser with a plugin and default parser options.
    #[must_use]
    pub fn with_plugin(plugin: Box<dyn ParserPlugin>) -> Self {
        Self::with_plugin_options(plugin, ParserOptions::default())
    }

    /// Create a new parser with a plugin and explicit parser options.
    #[must_use]
    pub fn with_plugin_options(
        mut plugin: Box<dyn ParserPlugin>,
        options: impl Into<ParserOptions>,
    ) -> Self {
        let mut p = Self::with_options(options);
        plugin.configure_parser(&p.options);
        let component_processing = plugin.component_processing();
        p.component_registry
            .set_component_source_transform(component_processing.source_transform);
        p.component_processing = component_processing;
        p.plugin = Some(plugin);
        p
    }

    /// Get a mutable reference to the component registry.
    pub fn component_registry_mut(&mut self) -> &mut ComponentRegistry {
        &mut self.component_registry
    }

    /// Get a shared reference to the component registry.
    #[must_use]
    pub fn component_registry(&self) -> &ComponentRegistry {
        &self.component_registry
    }

    pub fn into_fragment_records(mut self) -> WebUIFragmentRecords {
        std::mem::take(&mut self.fragment_records)
    }

    /// Take non-fatal parser warnings collected so far.
    #[must_use]
    pub fn take_warnings(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.warnings)
    }

    /// Check if a fragment ID has been parsed (exists in the fragment records).
    pub fn has_fragment(&self, fragment_id: &str) -> bool {
        self.fragment_records.contains_key(fragment_id)
    }

    /// Configure component asset roots that must retain standalone component
    /// records and style-closure component payloads.
    pub fn set_component_asset_roots(&mut self, roots: &[String]) {
        self.component_asset_roots.clear();
        self.component_asset_roots
            .extend(roots.iter().map(|root| root.trim().to_string()));
    }

    /// Record component tags proven to have authored client classes outside
    /// sibling `.ts`/`.js` discovery (such as bundled projection manifests or
    /// explicit component-module mappings).
    #[doc(hidden)]
    pub fn set_external_client_owned_tags<I, S>(&mut self, tags: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.external_client_owned_tags.clear();
        self.external_client_owned_tags
            .extend(tags.into_iter().map(Into::into));
    }

    /// Enable or disable compile-time inlining of eligible pure Light-DOM
    /// scriptless leaf components.
    ///
    /// Internal compiler hook enabled by high-level build entry points (`webui`
    /// and `webui-wasm`) that forward style-only resources and closures.
    #[doc(hidden)]
    pub fn set_inline_scriptless_light_dom(&mut self, enabled: bool) {
        self.inline_scriptless_light_dom = enabled;
    }

    /// Configure whether client projection manifests may arrive after initial
    /// preparation (disabling asset-root descendant leaf inlining).
    #[doc(hidden)]
    pub fn set_allow_late_manifests(&mut self, allow: bool) {
        self.allow_late_manifests = allow;
    }

    /// Return the sorted set of leaf component tags committed to the active
    /// compile-time Light-DOM inlining plan.
    #[doc(hidden)]
    #[must_use]
    pub fn committed_inlined_leaves(&self) -> Vec<String> {
        self.inline_plan
            .as_ref()
            .map_or_else(Vec::new, inline_light_dom::InlinePlan::committed_leaf_tags)
    }

    /// Return the tag names of all `<template w-inline>` fragment components.
    #[doc(hidden)]
    #[must_use]
    pub fn inline_fragment_tags(&self) -> Vec<String> {
        self.fragment_plan
            .as_ref()
            .map_or_else(Vec::new, inline_light_dom::fragment::FragmentPlan::all_tags)
    }

    /// Return interleaved `(fragment_index, css_tag)` style dependencies
    /// contributed by compile-time inlined Light-DOM leaf components.
    #[doc(hidden)]
    #[must_use]
    pub fn inlined_style_deps(&self) -> &HashMap<String, Vec<(usize, String)>> {
        &self.inlined_style_deps
    }

    /// Return true when `tag_name` is a CSS-bearing Light-DOM leaf component
    /// that was compile-time inlined into its callers.
    #[doc(hidden)]
    #[must_use]
    pub fn is_inlined_style_component(&self, tag_name: &str) -> bool {
        self.inlined_style_components.contains(tag_name)
    }

    #[inline(never)]
    fn record_inlined_style_sites_in_span(
        &mut self,
        span_start: usize,
        span_end: usize,
        fragment_index: usize,
    ) {
        if self.current_inlined_style_sites.is_empty() {
            return;
        }
        let pos = self
            .current_inlined_style_sites
            .partition_point(|(offset, _)| *offset < span_start);
        for (offset, tag) in &self.current_inlined_style_sites[pos..] {
            if *offset > span_end {
                break;
            }
            self.current_fragment_inlined_styles
                .push((fragment_index, tag.clone()));
            self.inlined_style_components.insert(tag.clone());
        }
    }

    #[inline(never)]
    fn emit_inlined_native_control_warnings(&mut self, tags: &[String]) {
        for tag in tags {
            if !self.emitted_inlined_warnings.insert(tag.clone()) {
                continue;
            }
            if let Some(component) = self.component_registry.get(tag) {
                native_control_warnings::collect_authored_warnings(
                    tag,
                    &component.html_content,
                    &mut self.warnings,
                );
            }
        }
    }

    fn compile_and_parse_component(
        &mut self,
        tag_name: &str,
        html_content: &str,
        css_content: Option<&str>,
        authored_html: Option<&str>,
    ) -> Result<()> {
        match self.compile_and_parse_component_once(
            tag_name,
            html_content,
            css_content,
            authored_html,
        ) {
            Ok(()) => Ok(()),
            Err((err, true)) => {
                // Cold path: re-parse without inlining so diagnostics keep exact
                // authored component owner, line, column, and snippet.
                self.remove_component_fragment_subtree(tag_name);
                self.remove_parent_from_inlined_map(tag_name);
                let saved_plan = self.inline_plan.take();
                let retry = self.compile_and_parse_component_once(
                    tag_name,
                    html_content,
                    css_content,
                    authored_html,
                );
                self.inline_plan = saved_plan;
                match retry {
                    Err((exact, _)) => Err(exact),
                    Ok(()) => Err(err),
                }
            }
            Err((err, false)) => Err(err),
        }
    }

    fn compile_and_parse_component_once(
        &mut self,
        tag_name: &str,
        html_content: &str,
        css_content: Option<&str>,
        authored_html: Option<&str>,
    ) -> std::result::Result<(), (ParserError, bool)> {
        let artifact_html = self
            .component_registry
            .component_artifact_source(tag_name)
            .map(str::to_string);
        let built = self
            .build_component_templates(ComponentTemplateInput {
                tag_name,
                html: html_content,
                artifact_html: artifact_html.as_deref(),
                authored_html,
                css_content,
                artifact_needed: self.plugin.is_some(),
            })
            .map_err(|e| (e, false))?;
        let had_inlined = !built.inlined_host_offsets.is_empty();

        if let Some(ref mut p) = self.plugin {
            let component_data = self
                .component_registry
                .get(tag_name)
                .ok_or_else(|| {
                    (
                        ParserError::NotFound(format!(
                            "component <{tag_name}> disappeared during CSS compilation"
                        )),
                        had_inlined,
                    )
                })?
                .clone();
            p.component_built(built.plugin_context(&component_data))
                .map_err(|e| (e, had_inlined))?;
        }

        for leaf_tag in &built.inlined_tags {
            let parents = self
                .inlined_parents_by_leaf
                .entry(leaf_tag.clone())
                .or_default();
            if !parents.iter().any(|p| p == tag_name) {
                parents.push(tag_name.to_string());
            }
        }
        self.emit_inlined_native_control_warnings(&built.inlined_tags);
        self.parse_component_ssr(
            tag_name,
            &built.ssr,
            built.inlined_host_offsets,
            built.inlined_style_sites,
        )
        .map_err(|e| (e, had_inlined))
    }

    #[cold]
    #[inline(never)]
    fn dematerialize_inlined_leaf(&mut self, tag: &str) -> Result<()> {
        if !self.inlined_parents_by_leaf.contains_key(tag) {
            return Ok(());
        }
        let evicted = match self.inline_plan.as_mut() {
            Some(plan) => plan.evict_leaf(tag),
            None => vec![tag.to_string()],
        };
        let mut parents_to_rebuild = Vec::new();
        for leaf in &evicted {
            self.inlined_style_components.remove(leaf);
            if let Some(parents) = self.inlined_parents_by_leaf.remove(leaf) {
                for parent in parents {
                    if !parents_to_rebuild.contains(&parent)
                        && !self.in_progress_fragments.contains(&parent)
                    {
                        parents_to_rebuild.push(parent);
                    }
                }
            }
        }
        for parent in parents_to_rebuild {
            self.remove_component_fragment_subtree(&parent);
            self.remove_parent_from_inlined_map(&parent);
            let authored = self.component_registry.component_authored_source(&parent);
            let Some((html, css)) = self
                .component_registry
                .get(&parent)
                .map(|c| (c.html_content.clone(), c.css_content.clone()))
            else {
                continue;
            };
            self.compile_and_parse_component(&parent, &html, css.as_deref(), authored.as_deref())?;
        }
        Ok(())
    }

    fn remove_parent_from_inlined_map(&mut self, parent_tag: &str) {
        self.inlined_parents_by_leaf.retain(|_, parents| {
            parents.retain(|p| p != parent_tag);
            !parents.is_empty()
        });
    }

    fn remove_component_fragment_subtree(&mut self, root_tag: &str) {
        let mut stack = vec![root_tag.to_string()];
        let mut visited = HashSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id.clone()) {
                continue;
            }
            self.inlined_style_deps.remove(&id);
            let Some(list) = self.fragment_records.remove(&id) else {
                continue;
            };
            for frag in &list.fragments {
                let child_id = match frag.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::ForLoop(f)) => Some(f.fragment_id.as_str()),
                    Some(web_ui_fragment::Fragment::IfCond(i)) => Some(i.fragment_id.as_str()),
                    Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                        Some(a.template.as_str())
                    }
                    Some(web_ui_fragment::Fragment::Route(r))
                        if !r.content_fragment_id.is_empty() =>
                    {
                        Some(r.content_fragment_id.as_str())
                    }
                    Some(web_ui_fragment::Fragment::Boundary(b)) => {
                        self.shadow_authored_boundaries.remove(&b.declaration_id);
                        self.explicit_defer_boundaries.remove(&b.declaration_id);
                        (!b.fallback_fragment_id.is_empty())
                            .then_some(b.fallback_fragment_id.as_str())
                    }
                    _ => None,
                };
                if let Some(sub) = child_id {
                    if !self.component_registry.contains(sub) {
                        stack.push(sub.to_string());
                    }
                }
            }
        }
    }

    /// Return true when any parsed template contains a virtualized `<for>`.
    #[must_use]
    pub fn has_virtual_repeat(&self) -> bool {
        !self.virtual_owners.is_empty()
    }

    /// Fragment/component IDs that directly author a virtualized `<for>`.
    #[must_use]
    pub fn virtual_owners(&self) -> &HashSet<String> {
        &self.virtual_owners
    }

    /// Pair every Shadow DOM template that emitted `shadow_styles:` with a
    /// closing `shadow_virtual_styles` hook whenever the build contains any
    /// virtualized `<for>`, so Light-DOM virtual lists rendered inside an
    /// enclosing ShadowRoot always flush their spacer CSS before `</template>`.
    #[cold]
    #[inline(never)]
    fn attach_shadow_virtual_style_hooks(&mut self) {
        const SHADOW_VIRTUAL_SIGNAL: &str = "}}}webui:shadow_virtual_styles";
        for owner in &self.shadow_template_owners {
            let Some(list) = self.fragment_records.get_mut(owner) else {
                continue;
            };
            let already_present = list.fragments.iter().any(|frag| {
                matches!(
                    frag.fragment.as_ref(),
                    Some(Fragment::Signal(sig)) if sig.raw && sig.value == SHADOW_VIRTUAL_SIGNAL
                )
            });
            if already_present {
                continue;
            }
            let Some((frag_idx, split_pos)) =
                list.fragments.iter().enumerate().rev().find_map(|(i, f)| {
                    let Some(Fragment::Raw(raw)) = f.fragment.as_ref() else {
                        return None;
                    };
                    rfind_closing_template(&raw.value).map(|pos| (i, pos))
                })
            else {
                continue;
            };
            let tail_html = match list.fragments[frag_idx].fragment.as_mut() {
                Some(Fragment::Raw(raw)) => raw.value.split_off(split_pos),
                _ => continue,
            };
            let keep_prefix = matches!(
                list.fragments[frag_idx].fragment.as_ref(),
                Some(Fragment::Raw(raw)) if !raw.value.is_empty()
            );
            let insert_at = if keep_prefix {
                frag_idx + 1
            } else {
                list.fragments.remove(frag_idx);
                frag_idx
            };
            list.fragments
                .insert(insert_at, structural_signal("shadow_virtual_styles"));
            list.fragments
                .insert(insert_at + 1, WebUIFragment::raw(tail_html));
        }
    }

    /// Compute transitive boundary presence and conservative declaration
    /// repeatability for the complete parsed fragment graph, and reject every
    /// boundary a `<for>` repeat body can reach.
    ///
    /// This runs only after a top-level parse succeeds. Every analysis is
    /// iterative: presence propagates through reverse edges, repeat
    /// reachability is a multi-source forward walk, and occurrence counts use a
    /// two-value (once/many) fixed point. Cycles therefore converge without
    /// recursion and are conservatively classified as repeatable.
    #[cold]
    #[inline(never)]
    fn finalize_boundary_metadata(&mut self) -> Result<()> {
        if self.next_boundary_declaration_id != 0 {
            let (outgoing, direct_boundary_records) = self.boundary_graph();
            self.mark_boundary_records(&outgoing, direct_boundary_records);
            if let Some(violation) = self.find_repeat_reachable_boundary() {
                return Err(Self::repeat_reachable_boundary_error(&violation));
            }
            let occurrence_counts = self.boundary_occurrence_counts(&outgoing);

            let mut unkeyed_repeat: Option<(u32, String, String)> = None;
            for (fragment_id, list) in &mut self.fragment_records {
                let repeated = occurrence_counts
                    .get(fragment_id)
                    .is_some_and(|count| *count > 1);
                if !repeated {
                    continue;
                }
                for fragment in &mut list.fragments {
                    if let Some(Fragment::Boundary(boundary)) = fragment.fragment.as_mut() {
                        boundary.may_repeat = true;
                        if boundary.key.is_none()
                            && unkeyed_repeat
                                .as_ref()
                                .is_none_or(|(id, _, _)| boundary.declaration_id < *id)
                        {
                            unkeyed_repeat = Some((
                                boundary.declaration_id,
                                boundary.owner_fragment_id.clone(),
                                boundary.name.clone(),
                            ));
                        }
                    }
                }
            }
            if let Some((_, owner, name)) = unkeyed_repeat {
                return Err(Self::missing_boundary_key_error(&owner, &name));
            }

            if let Some((owner, name)) = self.find_transitively_nested_boundary() {
                return Err(Self::transitively_nested_boundary_error(&owner, &name));
            }
            self.finalize_boundary_deferrability(&outgoing)?;
        }
        self.finalize_component_span_signals();
        Ok(())
    }

    fn propagate_record_scope<'a>(
        seeds: HashSet<&'a str>,
        outgoing: &'a HashMap<String, Vec<BoundaryGraphEdge>>,
        mounts: &HashMap<&'a str, Vec<&'a str>>,
    ) -> HashSet<&'a str> {
        let mut enclosed = seeds;
        let mut pending: Vec<&'a str> = enclosed.iter().copied().collect();
        while let Some(id) = pending.pop() {
            if let Some(edges) = outgoing.get(id) {
                for edge in edges {
                    let target = edge.target.as_str();
                    if enclosed.insert(target) {
                        pending.push(target);
                    }
                }
            }
            if let Some(mounted) = mounts.get(id) {
                for &target in mounted {
                    if enclosed.insert(target) {
                        pending.push(target);
                    }
                }
            }
        }
        enclosed
    }

    fn finalize_boundary_deferrability(
        &mut self,
        outgoing: &HashMap<String, Vec<BoundaryGraphEdge>>,
    ) -> Result<()> {
        let shadow_records: HashSet<String> = {
            let mut shadow_seeds: HashSet<&str> = self
                .component_dom_analyses
                .iter()
                .filter(|(_, analysis)| analysis.uses_shadow_dom)
                .map(|(id, _)| id.as_str())
                .collect();
            shadow_seeds.extend(self.shadow_entered_records.iter().map(String::as_str));
            let mounts = self.route_mount_targets();
            let shadow = Self::propagate_record_scope(shadow_seeds, outgoing, &mounts);
            // Only collect IDs actually present in `fragment_records` with boundaries.
            shadow
                .into_iter()
                .filter(|id| {
                    self.fragment_records
                        .get(*id)
                        .is_some_and(|l| l.contains_boundary)
                })
                .map(str::to_owned)
                .collect()
        };

        let mut violation: Option<(u32, String, String, ExplicitDeferReason)> = None;
        for (fragment_id, list) in &mut self.fragment_records {
            if !list.contains_boundary {
                continue;
            }
            let record_in_shadow = shadow_records.contains(fragment_id);
            for fragment in &mut list.fragments {
                let Some(Fragment::Boundary(boundary)) = fragment.fragment.as_mut() else {
                    continue;
                };
                let in_shadow = record_in_shadow
                    || self
                        .shadow_authored_boundaries
                        .contains(&boundary.declaration_id);
                boundary.deferrable = !in_shadow;
                if in_shadow {
                    if let Some(&reason) =
                        self.explicit_defer_boundaries.get(&boundary.declaration_id)
                    {
                        if violation
                            .as_ref()
                            .is_none_or(|(id, _, _, _)| boundary.declaration_id < *id)
                        {
                            violation = Some((
                                boundary.declaration_id,
                                boundary.owner_fragment_id.clone(),
                                boundary.name.clone(),
                                reason,
                            ));
                        }
                    }
                }
            }
        }
        if let Some((_, owner, name, reason)) = violation {
            return Err(Self::finalize_boundary_not_deferrable_error(
                &owner, &name, reason,
            ));
        }
        Ok(())
    }

    fn finalize_component_span_signals(&mut self) {
        const START: &str = "streaming_span_start:";
        const END: &str = "streaming_span_end:";

        let spanning: HashSet<String> = self
            .fragment_records
            .iter()
            .filter_map(|(id, list)| list.contains_boundary.then_some(id.clone()))
            .collect();
        for list in self.fragment_records.values_mut() {
            let mut normalized = Vec::with_capacity(list.fragments.len());
            for fragment in list.fragments.drain(..) {
                let remove = match fragment.fragment.as_ref() {
                    Some(Fragment::Signal(signal)) => signal
                        .value
                        .strip_prefix(STRUCTURAL_SIGNAL_PREFIX)
                        .and_then(|value| {
                            value
                                .strip_prefix(START)
                                .or_else(|| value.strip_prefix(END))
                        })
                        .is_some_and(|tag| !spanning.contains(tag)),
                    _ => false,
                };
                if remove {
                    continue;
                }
                if let Some(Fragment::Raw(raw)) = fragment.fragment.as_ref() {
                    if let Some(WebUIFragment {
                        fragment: Some(Fragment::Raw(previous)),
                    }) = normalized.last_mut()
                    {
                        previous.value.push_str(&raw.value);
                        continue;
                    }
                }
                normalized.push(fragment);
            }
            list.fragments = normalized;
        }
    }

    fn boundary_graph(&self) -> (HashMap<String, Vec<BoundaryGraphEdge>>, Vec<String>) {
        let mut outgoing: HashMap<String, Vec<BoundaryGraphEdge>> =
            HashMap::with_capacity(self.fragment_records.len());
        let mut direct_boundary_records = Vec::new();

        for (fragment_id, list) in &self.fragment_records {
            let edges = outgoing.entry(fragment_id.clone()).or_default();
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(Fragment::Component(component)) => {
                        Self::push_boundary_edge(edges, &component.fragment_id);
                    }
                    Some(Fragment::ForLoop(for_loop)) => {
                        Self::push_boundary_edge(edges, &for_loop.fragment_id);
                    }
                    Some(Fragment::IfCond(if_cond)) => {
                        Self::push_boundary_edge(edges, &if_cond.fragment_id);
                    }
                    Some(Fragment::Boundary(_)) => {
                        direct_boundary_records.push(fragment_id.clone());
                    }
                    Some(Fragment::Route(route)) => {
                        Self::push_route_boundary_edges(edges, route);
                    }
                    _ => {}
                }
            }
        }
        (outgoing, direct_boundary_records)
    }

    fn push_boundary_edge(edges: &mut Vec<BoundaryGraphEdge>, target: &str) {
        if !target.is_empty() {
            edges.push(BoundaryGraphEdge {
                target: target.to_string(),
            });
        }
    }

    fn push_route_boundary_edges(edges: &mut Vec<BoundaryGraphEdge>, root: &WebUiFragmentRoute) {
        let mut pending = vec![root];
        while let Some(route) = pending.pop() {
            Self::push_boundary_edge(edges, &route.fragment_id);
            Self::push_boundary_edge(edges, &route.content_fragment_id);
            Self::push_boundary_edge(edges, &route.pending_component);
            Self::push_boundary_edge(edges, &route.error_component);
            pending.extend(route.children.iter());
        }
    }

    fn mark_boundary_records(
        &mut self,
        outgoing: &HashMap<String, Vec<BoundaryGraphEdge>>,
        direct_boundary_records: Vec<String>,
    ) {
        let mut reverse: HashMap<String, Vec<String>> = HashMap::new();
        for (parent, edges) in outgoing {
            for edge in edges {
                reverse
                    .entry(edge.target.clone())
                    .or_default()
                    .push(parent.clone());
            }
        }
        // Include runtime `<outlet />` mount edges so layout shells whose child
        // routes declare boundaries receive `contains_boundary = true` and open
        // generated component spans during streaming SSR.
        for (parent, targets) in self.route_mount_targets() {
            for target in targets {
                reverse
                    .entry(target.to_string())
                    .or_default()
                    .push(parent.to_string());
            }
        }

        for list in self.fragment_records.values_mut() {
            list.contains_boundary = false;
        }

        let mut marked = HashSet::with_capacity(self.fragment_records.len());
        let mut pending = direct_boundary_records;
        while let Some(fragment_id) = pending.pop() {
            if !marked.insert(fragment_id.clone()) {
                continue;
            }
            if let Some(list) = self.fragment_records.get_mut(&fragment_id) {
                list.contains_boundary = true;
            }
            if let Some(parents) = reverse.get(&fragment_id) {
                pending.extend(parents.iter().cloned());
            }
        }
    }

    fn boundary_occurrence_counts(
        &self,
        outgoing: &HashMap<String, Vec<BoundaryGraphEdge>>,
    ) -> HashMap<String, u8> {
        let mut incoming: HashMap<&str, Vec<&str>> = HashMap::new();
        for (parent, edges) in outgoing {
            for edge in edges {
                incoming
                    .entry(edge.target.as_str())
                    .or_default()
                    .push(parent.as_str());
            }
        }

        let mut aggregate = HashMap::with_capacity(self.fragment_records.len());
        for root in &self.token_roots {
            if !self.fragment_records.contains_key(root) {
                continue;
            }
            let counts = self.boundary_occurrences_from_root(root.as_str(), outgoing, &incoming);
            for (fragment_id, count) in counts {
                let current = aggregate.entry(fragment_id).or_insert(0);
                *current = (*current).max(count);
            }
        }
        aggregate
    }

    fn boundary_occurrences_from_root(
        &self,
        root: &str,
        outgoing: &HashMap<String, Vec<BoundaryGraphEdge>>,
        incoming: &HashMap<&str, Vec<&str>>,
    ) -> HashMap<String, u8> {
        let mut counts: HashMap<String, u8> = HashMap::with_capacity(self.fragment_records.len());
        counts.insert(root.to_string(), 1);
        let mut pending = vec![root.to_string()];
        while let Some(parent) = pending.pop() {
            let Some(edges) = outgoing.get(&parent) else {
                continue;
            };
            for edge in edges {
                let next = Self::recompute_boundary_occurrences(
                    edge.target.as_str(),
                    root,
                    incoming,
                    &counts,
                );
                let current = counts.get(&edge.target).copied().unwrap_or(0);
                if next > current {
                    counts.insert(edge.target.clone(), next);
                    pending.push(edge.target.clone());
                }
            }
        }
        counts
    }

    fn recompute_boundary_occurrences(
        fragment_id: &str,
        root: &str,
        incoming: &HashMap<&str, Vec<&str>>,
        counts: &HashMap<String, u8>,
    ) -> u8 {
        let mut count = u8::from(fragment_id == root);
        let Some(parents) = incoming.get(fragment_id) else {
            return count;
        };
        for parent in parents {
            let parent_count = counts.get(*parent).copied().unwrap_or(0);
            count = count.saturating_add(parent_count).min(2);
            if count == 2 {
                break;
            }
        }
        count
    }

    /// Locate the lowest-numbered declaration a `<for>` repeat body reaches.
    ///
    /// Reachability is a single multi-source forward walk seeded with every
    /// repeat body record, so a graph with many loops still costs one pass. It
    /// follows the same component/condition/loop/route edges the presence
    /// analysis uses, plus the route-child records an enclosing route mounts at
    /// its component's `<outlet />` — the one runtime edge that has no
    /// lexical counterpart.
    fn find_repeat_reachable_boundary(&self) -> Option<RepeatBoundaryViolation> {
        let mut origin: HashMap<&str, &str> = HashMap::new();
        let mut pending: Vec<&str> = Vec::new();
        let mut repeats: HashMap<&str, RepeatSite<'_>> = HashMap::new();
        let mut seeds: Vec<(&str, RepeatSite<'_>)> = Vec::new();

        for (owner, list) in &self.fragment_records {
            for fragment in &list.fragments {
                let Some(Fragment::ForLoop(for_loop)) = fragment.fragment.as_ref() else {
                    continue;
                };
                if for_loop.fragment_id.is_empty() {
                    continue;
                }
                let body = for_loop.fragment_id.as_str();
                seeds.push((
                    body,
                    RepeatSite {
                        owner: owner.as_str(),
                        item: for_loop.item.as_str(),
                        collection: for_loop.collection.as_str(),
                    },
                ));
            }
        }
        seeds.sort_unstable_by(|(left_body, left), (right_body, right)| {
            (left.owner, left.item, left.collection, *left_body).cmp(&(
                right.owner,
                right.item,
                right.collection,
                *right_body,
            ))
        });
        for (body, site) in seeds {
            if !origin.contains_key(body) {
                repeats.insert(body, site);
                origin.insert(body, body);
                pending.push(body);
            }
        }
        // `pending` is a LIFO stack. Reverse the sorted seeds so the lowest
        // repeat site owns every shared reachable record deterministically.
        pending.reverse();
        if pending.is_empty() {
            return None;
        }

        let mounts = self.route_mount_targets();
        let mut found: Option<(u32, &str, &WebUiFragmentBoundary)> = None;
        let mut targets: Vec<&str> = Vec::new();
        while let Some(id) = pending.pop() {
            let Some(seed) = origin.get(id).copied() else {
                continue;
            };
            let Some(list) = self.fragment_records.get(id) else {
                continue;
            };
            for fragment in &list.fragments {
                if let Some(Fragment::Boundary(boundary)) = fragment.fragment.as_ref() {
                    if found
                        .as_ref()
                        .is_none_or(|(id, _, _)| boundary.declaration_id < *id)
                    {
                        found = Some((boundary.declaration_id, seed, boundary));
                    }
                }
            }
            targets.clear();
            push_child_records(list, &mut targets);
            if let Some(mounted) = mounts.get(id) {
                targets.extend(mounted.iter().copied());
            }
            for target in targets.drain(..) {
                if target.is_empty() {
                    continue;
                }
                if !origin.contains_key(target) {
                    origin.insert(target, seed);
                    pending.push(target);
                }
            }
        }

        found.map(|(_, seed, boundary)| {
            let site = repeats.get(seed);
            RepeatBoundaryViolation {
                repeat_owner: site.map_or_else(String::new, |site| site.owner.to_string()),
                each: site.map_or_else(String::new, |site| {
                    format!("{} in {}", site.item, site.collection)
                }),
                boundary_owner: boundary.owner_fragment_id.clone(),
                boundary_name: boundary.name.clone(),
            }
        })
    }

    /// Map every `<outlet />`-hosting record to the child-route records a
    /// route can mount there.
    ///
    /// `<outlet />` is the only render edge with no lexical counterpart: the
    /// mounted record is chosen from the enclosing route's children at request
    /// time. Resolving it needs the parent route's render closure, so the map
    /// is built once and reused by the repeat walk instead of being recomputed
    /// per outlet.
    fn route_mount_targets(&self) -> HashMap<&str, Vec<&str>> {
        let outlet_hosts = self.outlet_host_records();
        if outlet_hosts.is_empty() {
            return HashMap::new();
        }

        let mut mounts: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut children: Vec<&str> = Vec::new();
        let mut closure: HashSet<&str> = HashSet::new();
        let mut pending: Vec<&str> = Vec::new();
        let mut targets: Vec<&str> = Vec::new();
        for list in self.fragment_records.values() {
            for fragment in &list.fragments {
                let Some(Fragment::Route(root)) = fragment.fragment.as_ref() else {
                    continue;
                };
                let mut routes = vec![root.as_ref()];
                while let Some(route) = routes.pop() {
                    routes.extend(route.children.iter());
                    if route.children.is_empty() {
                        continue;
                    }
                    children.clear();
                    for child in &route.children {
                        push_route_records(&mut children, child);
                    }
                    closure.clear();
                    pending.clear();
                    for host in [
                        route.fragment_id.as_str(),
                        route.content_fragment_id.as_str(),
                    ] {
                        if !host.is_empty() && closure.insert(host) {
                            pending.push(host);
                        }
                    }
                    while let Some(id) = pending.pop() {
                        if outlet_hosts.contains(id) {
                            mounts
                                .entry(id)
                                .or_default()
                                .extend(children.iter().copied());
                        }
                        let Some(list) = self.fragment_records.get(id) else {
                            continue;
                        };
                        targets.clear();
                        push_child_records(list, &mut targets);
                        for target in targets.drain(..) {
                            if !target.is_empty() && closure.insert(target) {
                                pending.push(target);
                            }
                        }
                    }
                }
            }
        }
        mounts
    }

    /// Records that render an `<outlet />`.
    fn outlet_host_records(&self) -> HashSet<&str> {
        self.fragment_records
            .iter()
            .filter(|(_, list)| {
                list.fragments
                    .iter()
                    .any(|fragment| matches!(fragment.fragment.as_ref(), Some(Fragment::Outlet(_))))
            })
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// Locate the lowest-numbered declaration whose inline body reaches another
    /// boundary through a component, condition, loop, or route record.
    ///
    /// Lexical nesting is already rejected while parsing, so this only has to
    /// look at the child records referenced between a start and end marker.
    fn find_transitively_nested_boundary(&self) -> Option<(String, String)> {
        let mounts = self.route_mount_targets();
        let mut nested: Option<(u32, &str, &str)> = None;
        for (record_id, list) in &self.fragment_records {
            let mut active: Option<&WebUiFragmentBoundary> = None;
            for fragment in &list.fragments {
                let Some(boundary) = active else {
                    if let Some(Fragment::Boundary(boundary)) = fragment.fragment.as_ref() {
                        active = Some(boundary);
                    }
                    continue;
                };
                if matches!(fragment.fragment.as_ref(), Some(Fragment::BoundaryEnd(_))) {
                    active = None;
                    continue;
                }
                if !self.fragment_reaches_boundary(record_id.as_str(), fragment, &mounts) {
                    continue;
                }
                if nested
                    .as_ref()
                    .is_none_or(|(id, _, _)| boundary.declaration_id < *id)
                {
                    nested = Some((
                        boundary.declaration_id,
                        boundary.owner_fragment_id.as_str(),
                        boundary.name.as_str(),
                    ));
                }
            }
        }
        nested.map(|(_, owner, name)| (owner.to_string(), name.to_string()))
    }

    /// Whether a fragment inside a boundary body reaches a nested declaration
    /// through one of its child records or mounted `<outlet />` route targets.
    fn fragment_reaches_boundary(
        &self,
        owner_record_id: &str,
        fragment: &WebUIFragment,
        mounts: &HashMap<&str, Vec<&str>>,
    ) -> bool {
        let reaches = |id: &str| {
            !id.is_empty()
                && self
                    .fragment_records
                    .get(id)
                    .is_some_and(|list| list.contains_boundary)
        };
        match fragment.fragment.as_ref() {
            Some(Fragment::Component(component)) => reaches(&component.fragment_id),
            Some(Fragment::ForLoop(for_loop)) => reaches(&for_loop.fragment_id),
            Some(Fragment::IfCond(if_cond)) => reaches(&if_cond.fragment_id),
            Some(Fragment::Outlet(_)) => mounts
                .get(owner_record_id)
                .is_some_and(|targets| targets.iter().any(|target| reaches(target))),
            Some(Fragment::Route(route)) => {
                let mut pending = vec![route.as_ref()];
                while let Some(current) = pending.pop() {
                    if reaches(&current.fragment_id)
                        || reaches(&current.content_fragment_id)
                        || reaches(&current.pending_component)
                        || reaches(&current.error_component)
                    {
                        return true;
                    }
                    pending.extend(current.children.iter());
                }
                false
            }
            _ => false,
        }
    }

    #[cold]
    #[inline(never)]
    fn transitively_nested_boundary_error(owner: &str, name: &str) -> ParserError {
        Diagnostic::error(format!(
            "boundary \"{name}\" transitively contains another boundary"
        ))
        .code(codes::NESTED_BOUNDARY)
        .component(owner)
        .element("boundary")
        .snippet(format!("name=\"{name}\""))
        .help("remove the inner declaration or move it outside the enclosing boundary, including declarations reached through components and runtime branches")
        .into()
    }

    /// Build the error for a boundary a `<for>` repeat body reaches through a
    /// component, condition, route, or outlet.
    #[cold]
    #[inline(never)]
    fn repeat_reachable_boundary_error(violation: &RepeatBoundaryViolation) -> ParserError {
        let RepeatBoundaryViolation {
            repeat_owner,
            each,
            boundary_owner,
            boundary_name,
        } = violation;
        Diagnostic::error(format!(
            "boundary \"{boundary_name}\" in {boundary_owner} is reachable from a <for> repeat body"
        ))
        .code(codes::BOUNDARY_IN_REPEAT)
        .component(repeat_owner)
        .element("for")
        .snippet(format!("each=\"{each}\""))
        .help(
            "a repeat iteration cannot suspend: move the boundary outside the <for>, or wrap the \
             whole <for> in one <boundary> to render the list as a single independently paced \
             region — this includes declarations reached through components, runtime branches, \
             routes, and outlets",
        )
        .into()
    }

    /// `src` of every authored `<script type="module">` outside any
    /// `<boundary>`, in document order, from the most recent top-level
    /// [`HtmlParser::parse`] call.
    ///
    /// These are the page's critical module entries — the ones whose shared
    /// chunks belong in `<link rel="modulepreload">`. Island loaders placed
    /// inside a boundary are excluded, because deferring them is the point.
    ///
    /// A `src` containing `{{` is skipped: it is a binding resolved per
    /// request, so no build-time artifact can be matched to it.
    #[must_use]
    pub fn module_entry_srcs(&self) -> &[String] {
        &self.module_entry_srcs
    }

    /// Static `<script type="module" src="...">` URLs outside `<boundary>`,
    /// including `fetchpriority="low"` scripts.
    ///
    /// Unlike [`Self::module_entry_srcs`], this retains low-priority entries
    /// that the browser still executes so build-time analyses can inspect them
    /// without altering `<link rel="modulepreload">` hints.
    #[must_use]
    pub fn all_module_entry_srcs(&self) -> &[String] {
        &self.all_module_entry_srcs
    }

    /// Iterate component tags and whether each effectively uses Shadow DOM.
    ///
    /// This remains available independently of parser plugins so protocol
    /// builders can persist effective per-component ownership in plugin-free builds.
    pub fn component_shadow_dom_usage(&self) -> impl Iterator<Item = (&str, bool)> {
        self.component_dom_analyses
            .iter()
            .map(|(tag_name, analysis)| (tag_name.as_str(), analysis.uses_shadow_dom))
    }

    /// Iterate non-eager component work-policy codes.
    pub fn component_work_policies(&self) -> impl Iterator<Item = (&str, u8)> {
        self.component_registry.work_policies()
    }

    /// Take any post-parse artifacts captured by the parser plugin.
    ///
    /// # Errors
    ///
    /// Returns [`ParserError::Template`] if a tracked component contains an
    /// invalid `@event` handler or a non-braced `w-ref` binding.
    pub fn take_plugin_artifacts(&mut self) -> Result<ParserPluginArtifacts> {
        self.plugin
            .take()
            .map_or(Ok(ParserPluginArtifacts::None), |plugin| {
                plugin.finish_with_fragments(&self.fragment_records)
            })
    }

    /// Take the accumulated CSS tokens as a sorted, deduplicated `Vec`.
    ///
    /// Convenience wrapper around [`HtmlParser::token_analysis`].
    #[must_use]
    pub fn take_tokens(&mut self) -> Vec<String> {
        self.token_analysis().protocol_tokens
    }

    /// Analyze CSS token requirements from the parsed fragment/component graph.
    ///
    /// Each token candidate in a `var()` fallback chain is removed when covered
    /// by a same-block definition, selector-proven inheritance within a stylesheet,
    /// or an unconditional root/host default in the current fragment or an
    /// ancestor component/root. The returned list is
    /// sorted and deduplicated from the remaining unresolved candidates.
    #[must_use]
    pub fn token_analysis(&self) -> CssTokenAnalysis {
        let (fallback_chains, token_sites) = self.collect_unresolved_fallback_chains();
        let mut protocol_token_set = HashSet::new();
        for chain in &fallback_chains {
            for token in &chain.tokens {
                protocol_token_set.insert(token.as_str());
            }
        }
        let mut protocol_tokens: Vec<String> =
            protocol_token_set.into_iter().map(str::to_owned).collect();
        protocol_tokens.sort();
        CssTokenAnalysis {
            protocol_tokens,
            fallback_chains,
            token_sites,
        }
    }

    fn collect_unresolved_fallback_chains(
        &self,
    ) -> (Vec<CssFallbackChain>, HashMap<String, TokenSite>) {
        let mut out = UnresolvedTokens::default();
        let mut available_counts: HashMap<&str, usize> = HashMap::new();
        let mut ops: Vec<TokenGraphOp<'_>> = Vec::with_capacity(self.token_roots.len());
        let mut active_fragments = HashSet::new();
        let mut visits =
            (!self.named_for_fragment_ids.is_empty()).then(scoped_visits::ScopedVisits::default);
        for root in self.token_roots.iter().rev() {
            ops.push(TokenGraphOp::EnterFragment(root.as_str()));
        }

        while let Some(op) = ops.pop() {
            match op {
                TokenGraphOp::EnterFragment(fragment_id) => {
                    if let Some(visits) = &mut visits {
                        if active_fragments.contains(fragment_id)
                            || !visits.insert(fragment_id, available_counts.keys().copied())
                        {
                            continue;
                        }
                        active_fragments.insert(fragment_id);
                        ops.push(TokenGraphOp::ExitFragment(fragment_id));
                    }
                    self.enter_token_fragment(
                        fragment_id,
                        &mut available_counts,
                        &mut out,
                        &mut ops,
                    );
                }
                TokenGraphOp::ExitFragment(fragment_id) => {
                    active_fragments.remove(fragment_id);
                }
                TokenGraphOp::EnterComponent(tag_name) => {
                    self.enter_token_component(tag_name, &mut available_counts, &mut out, &mut ops);
                }
                TokenGraphOp::EnterRoute(route) => {
                    self.enter_token_route(route, &mut available_counts, &mut out, &mut ops);
                }
                TokenGraphOp::ExitDefinitions(definitions) => {
                    remove_token_definitions(definitions, &mut available_counts);
                }
            }
        }

        (out.chains, out.sites)
    }

    fn enter_token_fragment<'a>(
        &'a self,
        fragment_id: &'a str,
        available_counts: &mut HashMap<&'a str, usize>,
        out: &mut UnresolvedTokens,
        ops: &mut Vec<TokenGraphOp<'a>>,
    ) {
        if let Some(css) = self.fragment_css_tokens.get(fragment_id) {
            add_token_definitions(&css.definitions, available_counts);
            // Inline `<style>` tokens record their owning fragment (the entry
            // file). A fragment may carry several `<style>` blocks, so an
            // offset into one body is ambiguous — record the owner only.
            record_unresolved_requirements(
                &css.fallback_chains,
                available_counts,
                fragment_id,
                None,
                out,
            );
            ops.push(TokenGraphOp::ExitDefinitions(&css.definitions));
        }

        let Some(fragments) = self.fragment_records.get(fragment_id) else {
            return;
        };
        let inlined_styles = self
            .inlined_style_deps
            .get(fragment_id)
            .map_or(&[][..], Vec::as_slice);
        let mut style_cursor = inlined_styles.len();
        for (frag_index, fragment) in fragments.fragments.iter().enumerate().rev() {
            while style_cursor > 0 && inlined_styles[style_cursor - 1].0 > frag_index {
                style_cursor -= 1;
                ops.push(TokenGraphOp::EnterComponent(
                    inlined_styles[style_cursor].1.as_str(),
                ));
            }
            match fragment.fragment.as_ref() {
                Some(web_ui_fragment::Fragment::Component(component)) => {
                    ops.push(TokenGraphOp::EnterComponent(component.fragment_id.as_str()));
                }
                Some(web_ui_fragment::Fragment::ForLoop(for_loop)) => {
                    ops.push(TokenGraphOp::EnterFragment(for_loop.fragment_id.as_str()));
                }
                Some(web_ui_fragment::Fragment::IfCond(if_cond)) => {
                    ops.push(TokenGraphOp::EnterFragment(if_cond.fragment_id.as_str()));
                }
                Some(web_ui_fragment::Fragment::Route(route)) => {
                    ops.push(TokenGraphOp::EnterRoute(route));
                }
                Some(web_ui_fragment::Fragment::Boundary(boundary))
                    if !boundary.fallback_fragment_id.is_empty() =>
                {
                    ops.push(TokenGraphOp::EnterFragment(
                        boundary.fallback_fragment_id.as_str(),
                    ));
                }
                _ => {}
            }
            while style_cursor > 0 && inlined_styles[style_cursor - 1].0 == frag_index {
                style_cursor -= 1;
                ops.push(TokenGraphOp::EnterComponent(
                    inlined_styles[style_cursor].1.as_str(),
                ));
            }
        }
        while style_cursor > 0 {
            style_cursor -= 1;
            ops.push(TokenGraphOp::EnterComponent(
                inlined_styles[style_cursor].1.as_str(),
            ));
        }
    }

    fn enter_token_component<'a>(
        &'a self,
        tag_name: &'a str,
        available_counts: &mut HashMap<&'a str, usize>,
        out: &mut UnresolvedTokens,
        ops: &mut Vec<TokenGraphOp<'a>>,
    ) {
        let Some(component) = self.component_registry.get(tag_name) else {
            return;
        };
        add_token_definitions(&component.css_definitions, available_counts);
        record_unresolved_requirements(
            &component.css_fallback_chains,
            available_counts,
            &css_owner_label(tag_name),
            self.component_registry.diagnostic_css_content(tag_name),
            out,
        );
        ops.push(TokenGraphOp::ExitDefinitions(&component.css_definitions));
        ops.push(TokenGraphOp::EnterFragment(tag_name));
    }

    fn enter_token_route<'a>(
        &'a self,
        route: &'a WebUiFragmentRoute,
        available_counts: &mut HashMap<&'a str, usize>,
        out: &mut UnresolvedTokens,
        ops: &mut Vec<TokenGraphOp<'a>>,
    ) {
        if !route.content_fragment_id.is_empty() {
            ops.push(TokenGraphOp::EnterFragment(
                route.content_fragment_id.as_str(),
            ));
        }
        let Some(component) = self.component_registry.get(&route.fragment_id) else {
            return;
        };
        add_token_definitions(&component.css_definitions, available_counts);
        record_unresolved_requirements(
            &component.css_fallback_chains,
            available_counts,
            &css_owner_label(&route.fragment_id),
            self.component_registry
                .diagnostic_css_content(&route.fragment_id),
            out,
        );
        ops.push(TokenGraphOp::ExitDefinitions(&component.css_definitions));
        if !route.error_component.is_empty() {
            ops.push(TokenGraphOp::EnterComponent(route.error_component.as_str()));
        }
        if !route.pending_component.is_empty() {
            ops.push(TokenGraphOp::EnterComponent(
                route.pending_component.as_str(),
            ));
        }
        for child in route.children.iter().rev() {
            ops.push(TokenGraphOp::EnterRoute(child));
        }
        ops.push(TokenGraphOp::EnterFragment(route.fragment_id.as_str()));
    }

    fn record_fragment_css_tokens(
        &mut self,
        definitions: HashSet<String>,
        fallback_chains: Vec<CssFallbackChain>,
    ) {
        let css = self
            .fragment_css_tokens
            .entry(self.current_fragment_id.clone())
            .or_default();
        css.definitions.extend(definitions);
        css.definitions.sort();
        css.definitions.dedup();
        css.fallback_chains.extend(fallback_chains);
    }

    /// Parse HTML content to generate WebUI fragments.
    pub fn parse(&mut self, fragment_id: &str, html_content: &str) -> Result<()> {
        if self.options.css_strategy == CssStrategy::Link
            || self
                .component_registry
                .has_css_strategy_override(CssStrategy::Link)
        {
            self.options.css_link_options.validate()?;
        }
        self.parse_source(fragment_id, html_content, false)
    }

    fn parse_component_ssr(
        &mut self,
        tag_name: &str,
        ssr_html: &str,
        inlined_host_offsets: Vec<usize>,
        inlined_style_sites: Vec<(usize, String)>,
    ) -> Result<()> {
        let prev_offsets =
            std::mem::replace(&mut self.current_inlined_host_offsets, inlined_host_offsets);
        let prev_sites =
            std::mem::replace(&mut self.current_inlined_style_sites, inlined_style_sites);
        let prev_frag_styles = std::mem::take(&mut self.current_fragment_inlined_styles);
        let prev_saved_styles = std::mem::take(&mut self.saved_fragment_inlined_styles);
        let result = self.parse_source(tag_name, ssr_html, true);
        self.current_inlined_host_offsets = prev_offsets;
        self.current_inlined_style_sites = prev_sites;
        self.current_fragment_inlined_styles = prev_frag_styles;
        self.saved_fragment_inlined_styles = prev_saved_styles;
        result
    }

    #[cold]
    #[inline(never)]
    fn reserved_named_for_source_collision_error(fragment_id: &str) -> ParserError {
        Diagnostic::error("fragment id conflicts with a named <for> fragment")
            .code(codes::INVALID_FOR_ID)
            .component(fragment_id)
            .element("for")
            .help(format!(
                "choose a different id; the fragment name '{fragment_id}' is already reserved by a named <for>"
            ))
            .into()
    }

    fn parse_source(
        &mut self,
        fragment_id: &str,
        html_content: &str,
        is_transformed_component: bool,
    ) -> Result<()> {
        if self.named_for_fragment_ids.contains(fragment_id) {
            return Err(Self::reserved_named_for_source_collision_error(fragment_id));
        }
        let fragment_key = fragment_id.to_string();
        let is_token_root = self.in_progress_fragments.is_empty();
        struct SavedRootInlineState {
            hosts: Vec<usize>,
            sites: Vec<(usize, String)>,
            frag_styles: Vec<(usize, String)>,
        }
        let mut expanded_root_html: Option<String> = None;
        let mut root_style_prev: Option<SavedRootInlineState> = None;
        if is_token_root {
            self.module_entry_srcs.clear();
            self.all_module_entry_srcs.clear();
            if !self.component_registry.is_empty() && self.fragment_plan.is_none() {
                self.fragment_plan = Some(inline_light_dom::fragment::FragmentPlan::build(
                    &self.component_registry,
                    self.options.dom_strategy,
                    &self.component_asset_roots,
                    &self.external_client_owned_tags,
                )?);
            }
            if let Some(fp) = self.fragment_plan.as_ref().filter(|fp| !fp.is_empty()) {
                if !self.component_registry.contains(fragment_id) {
                    if let Some(exp) = fp.expand_caller(
                        fragment_id,
                        html_content,
                        Some(html_content),
                        &self.condition_parser,
                    )? {
                        self.emit_inlined_native_control_warnings(&exp.inlined_tags);
                        let hosts = std::mem::replace(
                            &mut self.current_inlined_host_offsets,
                            exp.host_offsets,
                        );
                        let sites = std::mem::replace(
                            &mut self.current_inlined_style_sites,
                            exp.style_sites,
                        );
                        let frag_styles = std::mem::take(&mut self.current_fragment_inlined_styles);
                        root_style_prev = Some(SavedRootInlineState {
                            hosts,
                            sites,
                            frag_styles,
                        });
                        expanded_root_html = Some(exp.html);
                    }
                }
            }
            let effective_entry_html = expanded_root_html.as_deref().unwrap_or(html_content);
            if self.inline_scriptless_light_dom
                && !self.component_registry.is_empty()
                && self.inline_plan.is_none()
                && self.fragment_records.is_empty()
            {
                self.inline_plan = Some(inline_light_dom::InlinePlan::build(
                    inline_light_dom::InlinePlanInput {
                        registry: &self.component_registry,
                        dom_strategy: self.options.dom_strategy,
                        entry_id: fragment_id,
                        entry_html: effective_entry_html,
                        component_asset_roots: &self.component_asset_roots,
                        external_client_owned: &self.external_client_owned_tags,
                        already_materialized: &self.fragment_records,
                        allow_late_manifests: self.allow_late_manifests,
                        fragment_plan: self.fragment_plan.as_ref(),
                    },
                ));
            } else if !self.inline_scriptless_light_dom {
                self.inline_plan = None;
            }
        }
        let html_content = expanded_root_html.as_deref().unwrap_or(html_content);
        self.boundary_names_by_owner.remove(&fragment_key);
        // Save the caller's fragment id and restore it before returning. A
        // component parse recurses through `enter_component_directive`
        // (`self.parse(child, …)`); without restoring, the parent would keep
        // parsing with `current_fragment_id` pointing at the child, so a later
        // diagnostic in the parent would be attributed to the wrong owner.
        let previous_fragment_id =
            std::mem::replace(&mut self.current_fragment_id, fragment_key.clone());
        if !self.in_progress_fragments.insert(fragment_key.clone()) {
            let err = self
                .authoring_error(
                    codes::RECURSIVE_TEMPLATE,
                    format!("recursive template reference while parsing <{fragment_id}>"),
                )
                .help(
                    "move the recursive usage behind runtime data, or split the component graph \
                     so templates do not reference themselves at build time",
                )
                .into();
            self.current_fragment_id = previous_fragment_id;
            return Err(err);
        }
        if is_token_root && !self.token_roots.contains(&fragment_key) {
            self.token_roots.push(fragment_key.clone());
        }

        // Lexical directive/HTML context belongs to one authored template.
        // Component parsing may recurse while its callsite is inside a loop or
        // boundary, but those callsite properties are computed later by the
        // fragment graph analysis rather than leaking into the component's
        // authored syntax.
        let previous_in_boundary = std::mem::replace(&mut self.in_boundary, false);
        let previous_active_boundary = self.active_boundary.take();
        let previous_in_fallback = std::mem::replace(&mut self.in_fallback, false);
        let previous_shadow_template_depth = std::mem::replace(&mut self.shadow_template_depth, 0);
        let previous_boundary_ancestor_depth = self.boundary_ancestor_depth;
        if previous_in_boundary {
            self.boundary_ancestor_depth += 1;
        }
        let previous_body_depth = std::mem::replace(&mut self.body_depth, 0);
        let previous_for_depth = std::mem::replace(&mut self.for_depth, 0);
        let previous_virtual_for_depth = std::mem::replace(&mut self.virtual_for_depth, 0);
        let previous_open_elements = std::mem::take(&mut self.open_elements);
        let previous_track_open_elements = std::mem::replace(
            &mut self.track_open_elements,
            html_content.contains("virtual-"),
        );
        let previous_route_depth = std::mem::replace(&mut self.route_depth, 0);
        let previous_foster_depth = std::mem::replace(&mut self.foster_context_depth, 0);
        let previous_parent_scope = self.boundary_parent_scope.take();
        let previous_style_scope = std::mem::take(&mut self.opaque_style_source_scope);
        let previous_in_interactive_select =
            std::mem::replace(&mut self.in_interactive_select, false);
        let previous_preserve_whitespace = std::mem::replace(&mut self.preserve_whitespace, false);
        let previous_markup_namespace = std::mem::replace(
            &mut self.markup_namespace,
            plugin::webui::MarkupNamespace::Html,
        );
        let previous_named_for_ws_variants = std::mem::take(&mut self.named_for_ws_variants);
        let previous_named_for_ws_index = std::mem::take(&mut self.named_for_ws_index);
        let previous_specializing_named_for_ws =
            std::mem::replace(&mut self.specializing_named_for_ws, false);
        let previous_warning_cursor = std::mem::take(&mut self.warning_line_cursor);
        let previous_parsing_transformed = std::mem::replace(
            &mut self.parsing_transformed_component,
            is_transformed_component,
        );
        let previous_component_warning =
            std::mem::replace(&mut self.component_native_control_warning, false);
        let previous_authored_condition_offset =
            std::mem::replace(&mut self.authored_condition_warning_offset, 0);
        let previous_named_for_loops = std::mem::take(&mut self.named_for_loops);
        let owner_index = self.loop_owner_indices.len() + 1;
        self.loop_owner_indices
            .entry(fragment_key.clone())
            .or_insert(owner_index);

        let previous_lazy_ordinal = std::mem::replace(&mut self.lazy_ordinal, 0);
        let mut result = self.parse_inner(fragment_id, html_content);
        self.lazy_ordinal = previous_lazy_ordinal;
        if is_token_root && result.is_ok() {
            result = self.finalize_boundary_metadata();
            if result.is_ok() {
                self.finalize_outlet_warnings();
                if !self.virtual_owners.is_empty() {
                    self.attach_shadow_virtual_style_hooks();
                }
            }
        }

        self.in_boundary = previous_in_boundary;
        self.active_boundary = previous_active_boundary;
        self.in_fallback = previous_in_fallback;
        self.shadow_template_depth = previous_shadow_template_depth;
        self.boundary_ancestor_depth = previous_boundary_ancestor_depth;
        self.body_depth = previous_body_depth;
        self.for_depth = previous_for_depth;
        self.virtual_for_depth = previous_virtual_for_depth;
        self.open_elements = previous_open_elements;
        self.track_open_elements = previous_track_open_elements;
        self.route_depth = previous_route_depth;
        self.foster_context_depth = previous_foster_depth;
        self.boundary_parent_scope = previous_parent_scope;
        self.opaque_style_source_scope = previous_style_scope;
        self.in_interactive_select = previous_in_interactive_select;
        self.preserve_whitespace = previous_preserve_whitespace;
        self.markup_namespace = previous_markup_namespace;
        self.named_for_ws_variants = previous_named_for_ws_variants;
        self.named_for_ws_index = previous_named_for_ws_index;
        self.specializing_named_for_ws = previous_specializing_named_for_ws;
        self.warning_line_cursor = previous_warning_cursor;
        self.parsing_transformed_component = previous_parsing_transformed;
        self.component_native_control_warning = previous_component_warning;
        self.authored_condition_warning_offset = previous_authored_condition_offset;
        self.named_for_loops = previous_named_for_loops;
        if let Some(saved) = root_style_prev {
            self.current_inlined_host_offsets = saved.hosts;
            self.current_inlined_style_sites = saved.sites;
            self.current_fragment_inlined_styles = saved.frag_styles;
        }
        self.in_progress_fragments.remove(&fragment_key);
        self.current_fragment_id = previous_fragment_id;
        result
    }

    fn parse_inner(&mut self, fragment_id: &str, html_content: &str) -> Result<()> {
        if html_content.len() > MAX_TEMPLATE_BYTES {
            return Err(ParserError::Html(format!(
                "Template '{fragment_id}' is {} bytes, which exceeds the {MAX_TEMPLATE_BYTES} byte parser limit. Split very large templates into components or reduce generated markup before build.",
                html_content.len()
            )));
        }

        // Reset sub-fragments for new parse
        self.raw_buffer.clear();
        if let Some(ref mut plugin) = self.plugin {
            plugin.begin_fragment(FragmentContext { id: fragment_id });
        }

        let mut entry_fragment: Vec<WebUIFragment> = Vec::new();
        self.parse_range(html_content, 0..html_content.len(), &mut entry_fragment, 0)?;
        self.named_for_loops.validate(fragment_id, html_content)?;
        self.build_missing_named_for_ws_variants(html_content, &mut entry_fragment)?;
        if self.parsing_transformed_component && self.component_native_control_warning {
            if let Some(component) = self.component_registry.get(fragment_id) {
                native_control_warnings::collect_authored_warnings(
                    fragment_id,
                    &component.html_content,
                    &mut self.warnings,
                );
            }
        }

        self.flush_raw_buffer(&mut entry_fragment);

        let frag_styles = std::mem::take(&mut self.current_fragment_inlined_styles);
        if !frag_styles.is_empty() {
            self.inlined_style_deps
                .insert(fragment_id.to_string(), frag_styles);
        }

        self.fragment_records.insert(
            fragment_id.to_string(),
            FragmentList {
                fragments: entry_fragment,
                contains_boundary: false,
            },
        );

        Ok(())
    }

    /// Add raw content to the buffer
    fn add_raw_fragment(&mut self, content: &str) {
        if !content.is_empty() {
            self.raw_buffer.push_str(content);
        }
    }

    /// Add a for fragment, flushing raw buffer first
    fn add_for_fragment(
        &mut self,
        loop_spec: (String, String, String),
        virtual_config: Option<webui_protocol::VirtualRepeatConfig>,
        fragments: &mut Vec<WebUIFragment>,
    ) {
        self.flush_raw_buffer(fragments);
        let (item, collection, fragment_id) = loop_spec;
        fragments.push(WebUIFragment::for_loop_with_virtual(
            item,
            collection,
            fragment_id,
            virtual_config,
        ));
    }

    /// Add an if fragment, flushing raw buffer first
    fn add_if_fragment(
        &mut self,
        condition: ConditionExpr,
        fragment_id: String,
        fragments: &mut Vec<WebUIFragment>,
        lazy: bool,
    ) {
        self.flush_raw_buffer(fragments);
        fragments.push(if lazy {
            WebUIFragment::lazy_if(condition, fragment_id)
        } else {
            WebUIFragment::if_cond(condition, fragment_id)
        });
    }

    /// Add a non-raw fragment, flushing the raw buffer first if needed
    fn add_fragment(&mut self, fragment: WebUIFragment, fragments: &mut Vec<WebUIFragment>) {
        self.flush_raw_buffer(fragments);
        fragments.push(fragment);
    }

    /// Flush the raw buffer into fragments if not empty
    fn flush_raw_buffer(&mut self, fragments: &mut Vec<WebUIFragment>) {
        if !self.raw_buffer.is_empty() {
            fragments.push(WebUIFragment::raw(std::mem::take(&mut self.raw_buffer)));
        }
    }

    /// Returns true when a text node should be emitted into the fragment stream.
    ///
    /// Pure formatting runs that contain line breaks are dropped outside
    /// whitespace-preserving elements (`<pre>`, `<textarea>`, `<listing>`,
    /// `<script>`, `<style>`, inert `<template>`, `<xmp>`, `<plaintext>`).
    /// Inline whitespace-only separators such as the spaces around `&gt;` in
    /// `{{sectionName}} &gt; {{topicName}}` are always preserved.
    fn should_emit_text_content(&self, content: &str) -> bool {
        !content.is_empty() && (self.preserve_whitespace || !is_formatting_whitespace(content))
    }

    fn compute_named_for_sensitivity(
        &self,
        html_content: &str,
        predicate: impl Fn(&str) -> bool,
    ) -> Vec<bool> {
        let count = self.named_for_ws_variants.len();
        let mut sensitive: Vec<bool> = self
            .named_for_ws_variants
            .iter()
            .map(|variant| {
                variant
                    .def_range
                    .as_ref()
                    .is_some_and(|(range, _, _, _)| predicate(&html_content[range.clone()]))
            })
            .collect();

        // Collect direct named-repeat callees from each primary built fragment graph
        // iteratively with cycle protection.
        let mut calls: Vec<Vec<usize>> = Vec::with_capacity(count);
        for (idx, variant) in self.named_for_ws_variants.iter().enumerate() {
            let mut callees = Vec::new();
            if !sensitive[idx] {
                if let Some((_, _, def_ns, def_ws)) = variant.def_range {
                    let root_id = named_for_variant_id(&variant.base_scoped_id, def_ns, def_ws);
                    let mut stack = vec![root_id];
                    let mut visited = HashSet::new();
                    while let Some(frag_id) = stack.pop() {
                        if !visited.insert(frag_id.clone()) {
                            continue;
                        }
                        let Some(record) = self.fragment_records.get(&frag_id) else {
                            continue;
                        };
                        for frag in &record.fragments {
                            match frag.fragment.as_ref() {
                                Some(Fragment::IfCond(cond)) => {
                                    stack.push(cond.fragment_id.clone());
                                }
                                Some(Fragment::ForLoop(repeat)) => {
                                    let base = repeat
                                        .fragment_id
                                        .split_once("~c")
                                        .map_or(repeat.fragment_id.as_str(), |(b, _)| b);
                                    if let Some(&callee) = self.named_for_ws_index.get(base) {
                                        if !callees.contains(&callee) {
                                            callees.push(callee);
                                        }
                                    } else {
                                        stack.push(repeat.fragment_id.clone());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            calls.push(callees);
        }

        propagate_callee_sensitivity(&mut sensitive, &calls);
        sensitive
    }

    fn reserve_named_for_fragment_id(
        &mut self,
        id: &str,
        element: Option<&Element<'_>>,
    ) -> Result<()> {
        if !self.named_for_fragment_ids.contains(id) {
            if self.id_counter.has_generated(id)
                || self.fragment_records.contains_key(id)
                || self.component_registry.contains(id)
                || self.in_progress_fragments.contains(id)
            {
                return Err(if let Some(el) = element {
                    self.for_id_collision_error(el, id)
                } else {
                    Diagnostic::error("named <for> id conflicts with an existing fragment")
                        .code(codes::INVALID_FOR_ID)
                        .component(&self.current_fragment_id)
                        .element("for")
                        .help(format!(
                            "choose a different id; the fragment name '{id}' is already in use"
                        ))
                        .into()
                });
            }
            self.named_for_fragment_ids.insert(id.to_owned());
        }
        Ok(())
    }

    fn build_missing_named_for_ws_variants(
        &mut self,
        html_content: &str,
        entry_fragment: &mut [WebUIFragment],
    ) -> Result<()> {
        use plugin::webui::MarkupNamespace;

        if self.named_for_ws_variants.is_empty() {
            return Ok(());
        }
        let has_cross_namespace = self.named_for_ws_variants.iter().any(|variant| {
            variant
                .def_range
                .as_ref()
                .is_some_and(|&(_, _, def_ns, _)| {
                    let def_ns_mask = 0b11u16 << (def_ns.index() * 2);
                    (variant.used_contexts & !def_ns_mask) != 0
                })
        });
        let has_cross_whitespace = self.named_for_ws_variants.iter().any(|variant| {
            variant
                .def_range
                .as_ref()
                .is_some_and(|&(_, _, _, def_ws)| {
                    let def_ws_mask = if def_ws {
                        0b10_10_10_10_10u16
                    } else {
                        0b01_01_01_01_01u16
                    };
                    (variant.used_contexts & !def_ws_mask) != 0
                })
        });
        let ns_sensitive = if has_cross_namespace {
            self.compute_named_for_sensitivity(
                html_content,
                plugin::webui::is_namespace_sensitive_markup,
            )
        } else {
            vec![false; self.named_for_ws_variants.len()]
        };
        let ws_sensitive = if has_cross_whitespace {
            self.compute_named_for_sensitivity(html_content, contains_line_break)
        } else {
            vec![false; self.named_for_ws_variants.len()]
        };

        if ns_sensitive.iter().any(|&flag| flag) || ws_sensitive.iter().any(|&flag| flag) {
            let saved_raw = std::mem::take(&mut self.raw_buffer);
            let saved_preserve = self.preserve_whitespace;
            let saved_ns = self.markup_namespace;
            let saved_style_scope = self.opaque_style_source_scope;
            let saved_for_depth = std::mem::replace(&mut self.for_depth, 1);
            // Keep `current_inlined_style_sites` intact so rebuilt variants replay
            // their source CSS leaf dependencies into isolated fragment accumulators.
            let saved_frag_styles = std::mem::take(&mut self.current_fragment_inlined_styles);
            let saved_style_stack = std::mem::take(&mut self.saved_fragment_inlined_styles);
            self.specializing_named_for_ws = true;
            let mut idx = 0usize;
            let mut result = Ok(());
            // Mirror `CompileBlocks::rewrite_specialized_repeats` canonical
            // `(named_id, ns, preserve_ws)` order so SSR and client emit 1:1 `::lazy:@N` IDs.
            while idx < self.named_for_ws_variants.len() {
                let mut built_any = false;
                let Some((range, depth, def_ns, def_ws)) =
                    self.named_for_ws_variants[idx].def_range.clone()
                else {
                    idx += 1;
                    continue;
                };
                let used_contexts = self.named_for_ws_variants[idx].used_contexts;
                for ns in MarkupNamespace::ALL {
                    let target_ns = if ns_sensitive[idx] { ns } else { def_ns };
                    for preserve_ws in [false, true] {
                        if (used_contexts & ns.context_bit(preserve_ws)) == 0 {
                            continue;
                        }
                        let target_ws = if ws_sensitive[idx] {
                            preserve_ws
                        } else {
                            def_ws
                        };
                        let target_bit = target_ns.context_bit(target_ws);
                        if (self.named_for_ws_variants[idx].built_contexts & target_bit) != 0 {
                            continue;
                        }
                        self.named_for_ws_variants[idx].built_contexts |= target_bit;
                        let variant_id = named_for_variant_id(
                            &self.named_for_ws_variants[idx].base_scoped_id,
                            target_ns,
                            target_ws,
                        );
                        if let Err(err) = self.reserve_named_for_fragment_id(&variant_id, None) {
                            result = Err(err);
                            break;
                        }
                        self.markup_namespace = target_ns;
                        self.preserve_whitespace = target_ws;
                        self.opaque_style_source_scope = true;
                        self.raw_buffer.clear();
                        self.current_fragment_inlined_styles.clear();
                        let mut variant_fragments = Vec::new();
                        if let Err(err) = self.parse_range(
                            html_content,
                            range.clone(),
                            &mut variant_fragments,
                            depth,
                        ) {
                            result = Err(err);
                            break;
                        }
                        self.flush_raw_buffer(&mut variant_fragments);
                        let variant_styles =
                            std::mem::take(&mut self.current_fragment_inlined_styles);
                        if !variant_styles.is_empty() {
                            self.inlined_style_deps
                                .insert(variant_id.clone(), variant_styles);
                        }
                        self.fragment_records.insert(
                            variant_id,
                            FragmentList {
                                fragments: variant_fragments,
                                contains_boundary: false,
                            },
                        );
                        built_any = true;
                    }
                    if result.is_err() {
                        break;
                    }
                }
                if result.is_err() {
                    break;
                }
                if built_any {
                    idx = 0;
                } else {
                    idx += 1;
                }
            }
            self.specializing_named_for_ws = false;
            self.preserve_whitespace = saved_preserve;
            self.markup_namespace = saved_ns;
            self.opaque_style_source_scope = saved_style_scope;
            self.for_depth = saved_for_depth;
            self.current_fragment_inlined_styles = saved_frag_styles;
            self.saved_fragment_inlined_styles = saved_style_stack;
            self.raw_buffer = saved_raw;
            result?;
        }

        // Collapse single-variant records back to `base_scoped_id` (moving
        // `inlined_style_deps` alongside the record) and rewrite any unbuilt
        // insensitive callsite IDs to their canonical built target ID.
        let mut rewrites: Vec<(String, String)> = Vec::new();
        for (idx, variant) in self.named_for_ws_variants.iter().enumerate() {
            let Some((_, _, def_ns, def_ws)) = variant.def_range else {
                continue;
            };
            let single_variant = variant.built_contexts.count_ones() == 1;
            if single_variant {
                let primary_id = named_for_variant_id(&variant.base_scoped_id, def_ns, def_ws);
                if primary_id != variant.base_scoped_id {
                    if let Some(record) = self.fragment_records.remove(&primary_id) {
                        self.fragment_records
                            .insert(variant.base_scoped_id.clone(), record);
                    }
                    if let Some(deps) = self.inlined_style_deps.remove(&primary_id) {
                        self.inlined_style_deps
                            .insert(variant.base_scoped_id.clone(), deps);
                    }
                }
                for ns in MarkupNamespace::ALL {
                    for preserve_ws in [false, true] {
                        if (variant.used_contexts & ns.context_bit(preserve_ws)) == 0 {
                            continue;
                        }
                        let raw_id = named_for_variant_id(&variant.base_scoped_id, ns, preserve_ws);
                        if raw_id != variant.base_scoped_id {
                            rewrites.push((raw_id, variant.base_scoped_id.clone()));
                        }
                    }
                }
            } else {
                for ns in MarkupNamespace::ALL {
                    let target_ns = if ns_sensitive[idx] { ns } else { def_ns };
                    for preserve_ws in [false, true] {
                        if (variant.used_contexts & ns.context_bit(preserve_ws)) == 0 {
                            continue;
                        }
                        let target_ws = if ws_sensitive[idx] {
                            preserve_ws
                        } else {
                            def_ws
                        };
                        let raw_id = named_for_variant_id(&variant.base_scoped_id, ns, preserve_ws);
                        let target_id =
                            named_for_variant_id(&variant.base_scoped_id, target_ns, target_ws);
                        if raw_id != target_id {
                            rewrites.push((raw_id, target_id));
                        }
                    }
                }
            }
        }
        if !rewrites.is_empty() {
            rewrite_for_loop_ids(entry_fragment, &rewrites);
            for record in self.fragment_records.values_mut() {
                rewrite_for_loop_ids(&mut record.fragments, &rewrites);
            }
        }
        Ok(())
    }

    fn push_scoped_parse(&self, ops: &mut Vec<ParseOp<'_>>, range: Range<usize>, depth: usize) {
        if !self.current_inlined_style_sites.is_empty() {
            ops.push(ParseOp::FlushStyleSites(range.end));
        }
        ops.push(ParseOp::Parse { range, depth });
    }

    fn parse_range(
        &mut self,
        source: &str,
        range: Range<usize>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
    ) -> Result<()> {
        let mut ops = Vec::with_capacity(2);
        self.push_scoped_parse(&mut ops, range, depth);
        let mut outlet_seen = false;

        while let Some(op) = ops.pop() {
            match op {
                ParseOp::FlushStyleSites(offset) => {
                    self.record_inlined_style_sites_in_span(offset, offset, fragments.len());
                }
                ParseOp::Parse { range, depth } => {
                    if depth > MAX_TEMPLATE_DEPTH {
                        return Err(self
                            .html_error(
                                codes::EXCESSIVE_NESTING,
                                format!(
                                    "template nesting exceeds the {MAX_TEMPLATE_DEPTH}-level limit"
                                ),
                                source,
                                range.start,
                            )
                            .help(
                                "split deeply nested markup into components, or reduce generated nesting",
                            )
                            .into());
                    }

                    let end = range.end;
                    let mut index = range.start;
                    while index < end {
                        let remaining = &source[index..end];
                        if remaining.starts_with("<!--") {
                            if !self.current_inlined_style_sites.is_empty() {
                                self.record_inlined_style_sites_in_span(
                                    index,
                                    index,
                                    fragments.len(),
                                );
                            }
                            let Some(close) = html::find_comment_close(remaining) else {
                                return Err(self
                                    .html_error(
                                        codes::UNTERMINATED_HTML_COMMENT,
                                        "unterminated HTML comment",
                                        source,
                                        index,
                                    )
                                    .help("close the comment with `-->`")
                                    .into());
                            };
                            index += close;
                            continue;
                        }

                        if !self.markup_namespace.is_html_context()
                            && remaining.starts_with("<![CDATA[")
                        {
                            if !self.current_inlined_style_sites.is_empty() {
                                self.record_inlined_style_sites_in_span(
                                    index,
                                    index,
                                    fragments.len(),
                                );
                            }
                            let close =
                                webui_protocol::html_scan::find_cdata_end(remaining.as_bytes(), 9);
                            self.add_raw_fragment(&remaining[..close]);
                            index += close;
                            continue;
                        }

                        if remaining.starts_with("<!") {
                            if !self.current_inlined_style_sites.is_empty() {
                                self.record_inlined_style_sites_in_span(
                                    index,
                                    index,
                                    fragments.len(),
                                );
                            }
                            let Some(close) = html::find_declaration_close(remaining) else {
                                return Err(self
                                    .html_error(
                                        codes::UNTERMINATED_HTML_DECLARATION,
                                        "unterminated HTML declaration",
                                        source,
                                        index,
                                    )
                                    .help("close the declaration with `>`")
                                    .into());
                            };
                            self.add_raw_fragment(&remaining[..close]);
                            index += close;
                            continue;
                        }

                        if remaining.starts_with('<') {
                            let Some(tag) = html::parse_tag(remaining) else {
                                return Err(self
                                    .html_error(
                                        codes::MALFORMED_HTML_TAG,
                                        "malformed HTML tag",
                                        source,
                                        index,
                                    )
                                    .help(
                                        "close the tag with `>`, or escape a literal `<` as `&lt;`",
                                    )
                                    .into());
                            };
                            if tag.closing {
                                return Err(self
                                    .html_error(
                                        codes::UNEXPECTED_CLOSING_TAG,
                                        format!("unexpected closing tag </{}>", tag.name),
                                        source,
                                        index,
                                    )
                                    .help("remove it, or add the matching opening tag before it")
                                    .into());
                            }

                            let content_start = index + tag.close + 1;
                            let is_html_ns = self.markup_namespace.is_html_context();
                            let (content_end, close_end) = if tag.self_closing
                                || (is_html_ns && html::is_void_element(tag.name))
                            {
                                (content_start, content_start)
                            } else if is_html_ns && tag.name.eq_ignore_ascii_case("plaintext") {
                                (end, end)
                            } else if is_html_ns && is_html_text_only_tag(tag.name) {
                                if let Some((close_start, close_end)) =
                                    html::find_raw_text_tag_bounds(
                                        remaining,
                                        tag.name,
                                        tag.close + 1,
                                    )
                                {
                                    (index + close_start, index + close_end)
                                } else {
                                    return Err(self
                                        .html_error(
                                            codes::UNCLOSED_HTML_TAG,
                                            format!("unclosed <{}> tag", tag.name),
                                            source,
                                            index,
                                        )
                                        .help(format!(
                                            "add the matching </{}> closing tag, or make the element self-closing",
                                            tag.name
                                        ))
                                        .into());
                                }
                            } else if let Some((close_start, close_end)) = {
                                let child_ns = if matches!(
                                    tag.name,
                                    "if" | "for" | "outlet" | "boundary" | "route"
                                ) {
                                    self.markup_namespace
                                } else {
                                    self.markup_namespace.child_for_element(
                                        tag.name,
                                        tag.attrs().map(|attr| (attr.name, attr.value)),
                                    )
                                };
                                html::find_matching_end_in_namespace(
                                    remaining,
                                    tag.name,
                                    tag.close + 1,
                                    child_ns,
                                )
                            } {
                                (index + close_start, index + close_end)
                            } else {
                                return Err(self
                                    .html_error(
                                        codes::UNCLOSED_HTML_TAG,
                                        format!("unclosed <{}> tag", tag.name),
                                        source,
                                        index,
                                    )
                                    .help(format!(
                                        "add the matching </{}> closing tag, or make the element self-closing",
                                        tag.name
                                    ))
                                    .into());
                            };

                            let element = Element {
                                source,
                                start: index,
                                tag,
                                content_start,
                                content_end,
                                close_end,
                            };
                            if close_end < end {
                                ops.push(ParseOp::Parse {
                                    range: close_end..end,
                                    depth,
                                });
                            }

                            if !self.current_inlined_style_sites.is_empty() {
                                self.record_inlined_style_sites_in_span(
                                    element.start,
                                    element.start,
                                    fragments.len(),
                                );
                            }

                            match element.name() {
                                "for" => {
                                    self.enter_for_directive(&element, fragments, depth, &mut ops)?;
                                }
                                "if" => {
                                    self.enter_if_directive(&element, fragments, depth, &mut ops)?;
                                }
                                "route" => {
                                    self.process_route_directive(&element, fragments, depth)?;
                                }
                                "outlet" => {
                                    if self.in_fallback {
                                        return Err(self.invalid_boundary_fallback_error(
                                            &element,
                                            "<outlet> is not allowed inside <fallback>",
                                            "keep <fallback> to static HTML, {{bindings}}, <if>, and <for>; move <outlet> outside <fallback>",
                                        ));
                                    }
                                    if outlet_seen {
                                        self.warnings.push(self.multiple_outlets_warning(&element));
                                    }
                                    outlet_seen = true;
                                    let markers = self
                                        .plugin
                                        .as_deref()
                                        .and_then(ParserPlugin::outlet_markers);
                                    if let Some((start, _)) = markers {
                                        self.raw_buffer.push_str(start);
                                    }
                                    self.add_fragment(
                                        WebUIFragment::outlet_with_style_source(
                                            self.current_style_source_eligible(),
                                        ),
                                        fragments,
                                    );
                                    if let Some((_, end)) = markers {
                                        self.raw_buffer.push_str(end);
                                    }
                                }
                                "boundary" => {
                                    self.enter_boundary_directive(
                                        &element, fragments, depth, &mut ops,
                                    )?;
                                }
                                "fallback" => {
                                    self.enter_boundary_fallback_directive(
                                        &element, fragments, depth, &mut ops,
                                    )?;
                                }
                                name if name.eq_ignore_ascii_case("body") => {
                                    self.enter_body_element(&element, fragments, depth, &mut ops)?;
                                }
                                name if name.eq_ignore_ascii_case("head") => {
                                    self.enter_head_element(&element, fragments, depth, &mut ops)?;
                                }
                                name if name.eq_ignore_ascii_case("webui-hydrate") => {
                                    return Err(self.authored_webui_hydrate_error(&element));
                                }
                                name if name.eq_ignore_ascii_case("style") => {
                                    self.process_style_element(&element, fragments)?;
                                }
                                _ if !self.current_inlined_host_offsets.is_empty()
                                    && self
                                        .current_inlined_host_offsets
                                        .binary_search(&element.start)
                                        .is_ok() =>
                                {
                                    self.enter_regular_element(
                                        &element, fragments, depth, &mut ops,
                                    )?;
                                }
                                _ if self.component_registry.contains(element.name()) => {
                                    self.enter_component_directive(
                                        &element, fragments, depth, &mut ops,
                                    )?;
                                }
                                _ => {
                                    self.check_component_typo(&element)?;
                                    self.enter_regular_element(
                                        &element, fragments, depth, &mut ops,
                                    )?;
                                }
                            }

                            break;
                        }

                        let next = remaining.find('<').unwrap_or(remaining.len());
                        let text_end = if next == 0 {
                            remaining
                                .chars()
                                .next()
                                .map_or(remaining.len(), char::len_utf8)
                        } else {
                            next
                        };
                        if !self.current_inlined_style_sites.is_empty() && text_end > 0 {
                            self.record_inlined_style_sites_in_span(
                                index,
                                index + text_end - 1,
                                fragments.len(),
                            );
                        }
                        self.process_text(source, index, &remaining[..text_end], fragments)?;
                        index += text_end;
                    }
                }
                ParseOp::EmitClose(name) => {
                    self.add_raw_fragment("</");
                    self.add_raw_fragment(name);
                    self.add_raw_fragment(">");
                }
                ParseOp::EndComponent(name) => {
                    self.add_raw_fragment("</");
                    self.add_raw_fragment(name);
                    self.add_raw_fragment(">");
                    self.flush_raw_buffer(fragments);
                    fragments.push(structural_signal(format!("streaming_span_end:{name}")));
                }
                ParseOp::EndHead(name) => {
                    self.flush_raw_buffer(fragments);
                    fragments.push(structural_signal("head_end"));
                    self.add_raw_fragment("</");
                    self.add_raw_fragment(name);
                    self.add_raw_fragment(">");
                }
                ParseOp::EndBody(name) => {
                    self.flush_raw_buffer(fragments);
                    fragments.push(structural_signal("body_end"));
                    self.add_raw_fragment("</");
                    self.add_raw_fragment(name);
                    self.add_raw_fragment(">");
                    self.body_depth = self.body_depth.saturating_sub(1);
                }
                ParseOp::CompleteBoundary { boundary } => {
                    self.flush_raw_buffer(fragments);
                    fragments.push(WebUIFragment::boundary_end(boundary.declaration_id));
                    self.in_boundary = false;
                    self.active_boundary = None;
                }
                ParseOp::CompleteBoundaryFallback {
                    parent,
                    fragment_id,
                } => {
                    self.in_fallback = false;
                    self.flush_raw_buffer(fragments);
                    let fallback_fragments = std::mem::take(fragments);
                    *fragments = parent.fragments;
                    self.raw_buffer = parent.raw_buffer;
                    self.fragment_records.insert(
                        fragment_id.clone(),
                        FragmentList {
                            fragments: fallback_fragments,
                            contains_boundary: false,
                        },
                    );
                    if let Some(active) = self.active_boundary.as_ref() {
                        if let Some(WebUIFragment {
                            fragment: Some(Fragment::Boundary(boundary)),
                        }) = fragments.get_mut(active.start_fragment_index)
                        {
                            boundary.fallback_fragment_id = fragment_id;
                        }
                    }
                }
                ParseOp::RestoreFosterDepth(previous) => {
                    self.foster_context_depth = previous;
                }
                ParseOp::RestoreBoundaryParentScope(previous) => {
                    self.boundary_parent_scope = previous;
                }
                ParseOp::RestoreShadowTemplateDepth(previous) => {
                    self.shadow_template_depth = previous;
                }
                ParseOp::RestoreStyleSourceScope => self.opaque_style_source_scope = false,
                ParseOp::RestoreInteractiveSelect(previous) => {
                    self.in_interactive_select = previous;
                }
                ParseOp::RestorePreserveWhitespace(previous) => {
                    self.preserve_whitespace = previous;
                }
                ParseOp::RestoreNamespace(previous) => {
                    self.markup_namespace = previous;
                }
                ParseOp::PopOpenElement => {
                    self.open_elements.pop();
                }
                ParseOp::CompleteFor {
                    parent,
                    item,
                    collection,
                    fragment_id,
                    named_definition,
                    previous_for_depth,
                    previous_virtual_for_depth,
                    virtual_config,
                } => {
                    self.for_depth = previous_for_depth;
                    self.virtual_for_depth = previous_virtual_for_depth;
                    self.flush_raw_buffer(fragments);
                    let for_fragment = std::mem::take(fragments);
                    *fragments = parent.fragments;
                    self.raw_buffer = parent.raw_buffer;
                    let for_styles = if !self.current_inlined_style_sites.is_empty() {
                        let styles = std::mem::take(&mut self.current_fragment_inlined_styles);
                        self.current_fragment_inlined_styles =
                            self.saved_fragment_inlined_styles.pop().unwrap_or_default();
                        styles
                    } else {
                        Vec::new()
                    };

                    if !for_fragment.is_empty() || !for_styles.is_empty() || named_definition {
                        if !for_styles.is_empty() {
                            self.inlined_style_deps
                                .insert(fragment_id.clone(), for_styles);
                        }
                        self.fragment_records.insert(
                            fragment_id.clone(),
                            FragmentList {
                                fragments: for_fragment,
                                contains_boundary: false,
                            },
                        );
                    } else {
                        continue;
                    }

                    self.add_for_fragment(
                        (item, collection, fragment_id),
                        virtual_config.map(|cfg| *cfg),
                        fragments,
                    );
                }
                ParseOp::CompleteIf {
                    parent,
                    condition,
                    fragment_id,
                    lazy,
                } => {
                    self.flush_raw_buffer(fragments);
                    let if_fragment = std::mem::take(fragments);
                    *fragments = parent.fragments;
                    self.raw_buffer = parent.raw_buffer;
                    if !self.current_inlined_style_sites.is_empty() {
                        let if_styles = std::mem::take(&mut self.current_fragment_inlined_styles);
                        self.current_fragment_inlined_styles =
                            self.saved_fragment_inlined_styles.pop().unwrap_or_default();
                        if !if_styles.is_empty() {
                            self.inlined_style_deps
                                .insert(fragment_id.clone(), if_styles);
                        }
                    }
                    self.fragment_records.insert(
                        fragment_id.clone(),
                        FragmentList {
                            fragments: if_fragment,
                            contains_boundary: false,
                        },
                    );
                    self.add_if_fragment(condition, fragment_id, fragments, lazy);
                }
            }
        }

        Ok(())
    }

    fn enter_regular_element<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if !self.in_boundary
            && self.boundary_ancestor_depth == 0
            && element.name().eq_ignore_ascii_case("script")
        {
            self.record_module_entry(element);
        }
        self.add_raw_fragment("<");
        self.add_raw_fragment(element.name());

        let tag_attrs = self.process_tag_attributes(element, fragments, false)?;
        if let Some(ref mut p) = self.plugin {
            if let Some(data) = p.finish_opening_tag(ElementStartContext {
                tag_name: element.name(),
                binding_count: tag_attrs.binding_count,
            }) {
                self.add_fragment(WebUIFragment::plugin(data), fragments);
            }
        }

        if element.self_closing() && tag_attrs.textarea_value.is_some() {
            return Err(self.self_closing_textarea_value_error(element).into());
        }

        let is_template = element.name().eq_ignore_ascii_case("template");
        if element.self_closing() && is_template && self.markup_namespace.is_html_context() {
            return Err(self.self_closing_html_template_error(element).into());
        }

        if let Some(control) = native_control_warnings::classify_native_control(element.name()) {
            self.enter_native_control(element, control, ops);
        }

        if element.self_closing() {
            self.add_raw_fragment("/>");
            return Ok(());
        }

        let is_html_void = self.markup_namespace.is_html_context() && element.is_void();
        if self.track_open_elements && !is_html_void && !is_template {
            let inner_html = &element.source()[element.inner()];
            if virtual_repeat::has_direct_virtual_for(inner_html)
                && !element
                    .attrs()
                    .any(|attr| attr.name.eq_ignore_ascii_case("data-wv-list"))
            {
                self.add_raw_fragment(" data-wv-list");
            }
            if element.name().eq_ignore_ascii_case("table")
                && virtual_repeat::has_virtual_table_body(inner_html)
                && !element
                    .attrs()
                    .any(|attr| attr.name.eq_ignore_ascii_case("data-wv-table"))
            {
                self.add_raw_fragment(" data-wv-table");
            }
        }

        self.add_raw_fragment(">");
        let shadow_style_hook = is_template
            && element
                .attrs()
                .find(|attr| attr.name.eq_ignore_ascii_case("shadowrootmode"))
                .and_then(|attr| attr.value)
                .is_some_and(|mode| mode.eq_ignore_ascii_case("open"))
            && self
                .component_dom_analyses
                .get(&self.current_fragment_id)
                .is_some_and(|analysis| analysis.uses_shadow_dom);
        if shadow_style_hook {
            // This compiler-owned no-DOM hook lets the server install the
            // complete tree-local style closure before hydratable children.
            // It is a protocol fragment rather than an HTML marker, so client
            // ordinal paths are unchanged.
            self.flush_raw_buffer(fragments);
            fragments.push(structural_signal(format!(
                "shadow_styles:{}",
                self.current_fragment_id
            )));
        }
        if !is_html_void {
            if element.close_end() > element.content_end() {
                ops.push(ParseOp::EmitClose(element.name()));
            }
            if shadow_style_hook
                && !self
                    .shadow_template_owners
                    .contains(&self.current_fragment_id)
            {
                self.shadow_template_owners
                    .push(self.current_fragment_id.clone());
            }
            if self.track_open_elements {
                let static_id = element
                    .attr("id")
                    .filter(|v| !v.is_empty() && !v.contains("{{"))
                    .map(str::to_owned);
                let static_role = element
                    .attr("role")
                    .filter(|v| !v.is_empty() && !v.contains("{{"))
                    .map(str::to_owned);
                let table_inner_range = element
                    .name()
                    .eq_ignore_ascii_case("table")
                    .then(|| element.inner());
                self.open_elements.push(virtual_repeat::OpenElementInfo {
                    tag_name: element.name().to_string(),
                    static_id,
                    static_role,
                    table_inner_range,
                });
                ops.push(ParseOp::PopOpenElement);
            }
            self.enter_foster_context(element.name(), ops);
            self.enter_boundary_parent_scope(element, ops);
            if is_template && self.in_interactive_select {
                ops.push(ParseOp::RestoreInteractiveSelect(true));
                self.in_interactive_select = false;
            }
            if !self.preserve_whitespace
                && preserves_whitespace_tag(element.name())
                && !(is_template
                    && element
                        .attrs()
                        .any(|attr| attr.name.eq_ignore_ascii_case("shadowrootmode")))
            {
                ops.push(ParseOp::RestorePreserveWhitespace(false));
                self.preserve_whitespace = true;
            }
            let parent_is_html = self.markup_namespace.is_html_context();
            let next_namespace = self.markup_namespace.child_for_element(
                element.name(),
                element.attrs().map(|attr| (attr.name, attr.value)),
            );
            if next_namespace != self.markup_namespace {
                ops.push(ParseOp::RestoreNamespace(self.markup_namespace));
                self.markup_namespace = next_namespace;
            }
            if self.has_any_style_strategy()
                && ((is_template && !(shadow_style_hook && depth == 0))
                    || element.name().eq_ignore_ascii_case("svg")
                    || element.name().eq_ignore_ascii_case("math")
                    || element.name().eq_ignore_ascii_case("select"))
            {
                self.enter_opaque_style_source_scope(ops);
            }
            if let Some(textarea_signal) = tag_attrs.textarea_value {
                // HTML5 strips one leading LF immediately after `<textarea>`,
                // so emit a static `\n` before the signal to preserve any
                // leading newline in the bound value.
                self.add_raw_fragment("\n");
                self.add_fragment(WebUIFragment::signal(&textarea_signal, false), fragments);
            } else if parent_is_html && is_html_text_only_tag(element.name()) {
                let inner = element.inner();
                if let Some(boundary_rel) =
                    find_boundary_tag_offset(&element.source()[inner.clone()])
                {
                    let scope = self
                        .boundary_parent_scope
                        .unwrap_or("<textarea> text content");
                    return Err(self
                        .authoring_error(
                            codes::BOUNDARY_CROSSES_SCOPE,
                            format!("<boundary> cannot appear inside {scope}"),
                        )
                        .at_offset(element.source(), inner.start + boundary_rel)
                        .element("boundary")
                        .help("move the <boundary> outside this raw, inert, or component-host content scope")
                        .into());
                }
                self.process_text(
                    element.source(),
                    inner.start,
                    &element.source()[inner],
                    fragments,
                )?;
            } else {
                self.push_scoped_parse(ops, element.inner(), depth + 1);
            }
        }
        Ok(())
    }

    /// Record an authored `<script type="module" src="...">` as a critical
    /// module entry, so the build can preload the chunks it statically imports.
    ///
    /// Only bare, static `src` values qualify. A `{{binding}}` resolves per
    /// request and cannot be matched to a build artifact, and a script without
    /// `type="module"` has no ES module graph to preload. Both are skipped
    /// silently rather than diagnosed, because either is a perfectly valid
    /// thing to author — they just carry no preload information.
    ///
    /// The caller has already excluded scripts inside a `<boundary>`.
    #[cold]
    #[inline(never)]
    fn record_module_entry(&mut self, element: &Element<'_>) {
        let Some(src) = element.attr("src") else {
            return;
        };
        if src.is_empty() || src.contains("{{") {
            return;
        }
        if !element
            .attr("type")
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("module"))
        {
            return;
        }
        // Document order is meaningful and duplicates are near-impossible, so
        // this stays a `Vec` scan rather than paying for a set.
        if !self.all_module_entry_srcs.iter().any(|seen| seen == src) {
            self.all_module_entry_srcs.push(src.to_string());
        }
        if element
            .attrs()
            .find(|attr| attr.name.eq_ignore_ascii_case("fetchpriority"))
            .and_then(|attr| attr.value)
            .is_some_and(|priority| priority.eq_ignore_ascii_case("low"))
        {
            return;
        }
        if self.module_entry_srcs.iter().any(|seen| seen == src) {
            return;
        }
        self.module_entry_srcs.push(src.to_string());
    }

    fn enter_head_element<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if element.name() == "head" {
            // Preserve the lowercase legacy protocol shape exactly: authored
            // attributes on `<head>` were ignored and the opening was emitted
            // as the literal `<head>`.
            self.add_raw_fragment("<head>");
        } else {
            // origin/main treated mixed-case native tags as ordinary elements.
            // Keep their authored name and attributes while adding only the
            // separate case-insensitive streaming structure.
            self.add_raw_fragment("<");
            self.add_raw_fragment(element.name());
            let binding_count = self
                .process_tag_attributes(element, fragments, false)?
                .binding_count;
            if let Some(ref mut p) = self.plugin {
                if let Some(data) = p.finish_opening_tag(ElementStartContext {
                    tag_name: element.name(),
                    binding_count,
                }) {
                    self.add_fragment(WebUIFragment::plugin(data), fragments);
                }
            }
            self.add_raw_fragment(">");
        }
        self.flush_raw_buffer(fragments);
        // Mirrors `body_start`: emitted immediately after the raw opening
        // `<head>` fragment and before any child content (including
        // authored async scripts), so `render_streaming` can preflight on it.
        // Raw signals unknown to the legacy (non-streaming) handler are
        // ignored there, so this is a no-op for existing output.
        fragments.push(structural_signal("head_start"));
        ops.push(ParseOp::EndHead(element.name()));
        self.push_scoped_parse(ops, element.inner(), depth + 1);
        Ok(())
    }

    fn enter_body_element<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        self.add_raw_fragment("<");
        self.add_raw_fragment(element.name());
        let binding_count = self
            .process_tag_attributes(element, fragments, false)?
            .binding_count;
        if let Some(ref mut p) = self.plugin {
            if let Some(data) = p.finish_opening_tag(ElementStartContext {
                tag_name: element.name(),
                binding_count,
            }) {
                self.add_fragment(WebUIFragment::plugin(data), fragments);
            }
        }
        self.add_raw_fragment(">");
        self.flush_raw_buffer(fragments);
        fragments.push(structural_signal("body_start"));
        self.body_depth += 1;
        ops.push(ParseOp::EndBody(element.name()));
        self.push_scoped_parse(ops, element.inner(), depth + 1);
        Ok(())
    }

    /// Start an authoring [`Diagnostic`] for the template currently being
    /// parsed, naming the owning fragment (entry file or component tag) when
    /// known. `code` is the stable machine-readable [`code`](crate::diagnostic::codes).
    ///
    /// Marked `#[cold]`/`#[inline(never)]`: this only runs while *building* a
    /// build error, so keeping it out-of-line preserves hot parse-path layout.
    #[cold]
    #[inline(never)]
    fn authoring_error(&self, code: &'static str, title: impl Into<String>) -> Diagnostic {
        let diag = Diagnostic::error(title).code(code);
        if self.current_fragment_id.is_empty() {
            diag
        } else {
            diag.component(self.current_fragment_id.clone())
        }
    }

    /// Like [`HtmlParser::authoring_error`], but also records the source
    /// position (line/column) of `element` so the diagnostic can point at the
    /// exact spot in the template.
    #[cold]
    #[inline(never)]
    fn authoring_error_at(
        &self,
        code: &'static str,
        title: impl Into<String>,
        element: &Element<'_>,
    ) -> Diagnostic {
        self.authoring_error(code, title)
            .at_offset(element.source(), element.start)
    }

    /// Build a positioned [`Diagnostic`] for a structural HTML well-formedness
    /// error (unclosed/malformed tag, unterminated comment, …), naming the
    /// owning fragment and the source position from a byte `offset`.
    #[cold]
    #[inline(never)]
    fn html_error(
        &self,
        code: &'static str,
        title: impl Into<String>,
        source: &str,
        offset: usize,
    ) -> Diagnostic {
        self.authoring_error(code, title).at_offset(source, offset)
    }

    /// Build the warning for a second `<outlet>` at one parsed route level.
    #[cold]
    #[inline(never)]
    fn multiple_outlets_warning(&self, element: &Element<'_>) -> Diagnostic {
        outlet_warnings::multiple_outlets_warning(&self.current_fragment_id)
            .at_offset(element.source(), element.start)
    }

    /// Build the `help:` line for an unknown component `<name>`.
    ///
    /// Offers the closest registered component as a "did you mean …?" fix when
    /// one is a near typo; otherwise falls back to the generic registration
    /// hint.
    #[cold]
    #[inline(never)]
    fn unknown_component_help(&self, name: &str) -> String {
        match suggest::closest_match(name, self.component_registry.names()) {
            Some(suggestion) => format!(
                "did you mean <{suggestion}>? otherwise register the component by adding a \
                 matching .html file"
            ),
            None => "register the component (add a matching .html file) or check the tag name \
                     for a typo"
                .to_string(),
        }
    }

    /// Suggest a registered component that an unregistered custom-element `tag`
    /// likely mistypes.
    ///
    /// Only same-namespace candidates are considered — the text before the
    /// first `-` must match exactly — so a genuine third-party custom element
    /// (`<md-button>` when `<mp-button>` is registered) is never flagged, while
    /// an in-namespace slip (`<mp-buton>` → `<mp-button>`) is. Returns `None`
    /// for non-hyphenated (native) tags and when no near match exists.
    fn suggest_component(&self, tag: &str) -> Option<&str> {
        let (prefix, _) = tag.split_once('-')?;
        let same_namespace = self
            .component_registry
            .names()
            .filter(|name| name.split_once('-').map(|(p, _)| p) == Some(prefix));
        suggest::closest_match(tag, same_namespace)
    }

    /// Error with a "did you mean …?" hint when `element` is an unregistered
    /// custom-element tag that closely matches a registered component in the
    /// same namespace. Genuine external custom elements pass through as raw
    /// HTML (returns `Ok`).
    fn check_component_typo(&self, element: &Element<'_>) -> Result<()> {
        if let Some(suggestion) = self.suggest_component(element.name()) {
            return Err(self
                .authoring_error_at(
                    codes::UNKNOWN_COMPONENT,
                    format!("unknown component <{}>", element.name()),
                    element,
                )
                .help(format!(
                    "did you mean <{suggestion}>? otherwise register <{}> by adding a matching \
                     .html file",
                    element.name()
                ))
                .into());
        }
        Ok(())
    }

    /// Name of an attribute on `element` that looks like a typo of `expected`
    /// (close edit distance, not an exact match), if any. Used to suggest the
    /// intended directive attribute (e.g. `eahc` → `each`).
    #[cold]
    #[inline(never)]
    fn attr_typo_suggestion<'a>(element: &Element<'a>, expected: &str) -> Option<&'a str> {
        suggest::closest_match(expected, element.attrs().map(|attr| attr.name))
            .filter(|&name| name != expected)
    }

    /// Promote a standalone [`ParserError::Css`] into a structured authoring
    /// [`Diagnostic`] (code [`codes::INVALID_CSS`], owning fragment), so CSS
    /// mistakes render and serialize like every other authoring error. The
    /// message already carries the in-`<style>` line/column. Non-CSS errors
    /// pass through unchanged.
    #[cold]
    #[inline(never)]
    fn css_diagnostic(&self, err: ParserError) -> ParserError {
        match err {
            ParserError::Css(message) => self.authoring_error(codes::INVALID_CSS, message).into(),
            other => other,
        }
    }

    /// Build the error for a `<for>` missing its `each` attribute (cold path).
    #[cold]
    #[inline(never)]
    fn for_each_missing_error(&self, element: &Element<'_>) -> ParserError {
        let diag = self
            .authoring_error_at(
                codes::MISSING_FOR_EACH,
                "missing each attribute on <for>",
                element,
            )
            .element("for");
        match Self::attr_typo_suggestion(element, "each") {
            Some(typo) => diag.help(format!(
                "found `{typo}` \u{2014} did you mean each=\"item in collection\"?"
            )),
            None => diag.help("add each=\"item in collection\", e.g. <for each=\"todo in todos\">"),
        }
        .into()
    }

    fn enter_for_directive<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if let Some(attr) = element
            .attrs()
            .find(|attr| lazy::is_global_event_attr(attr.name))
        {
            return Err(self.for_global_event_error(element, attr.name));
        }
        let each = element
            .attr("each")
            .ok_or_else(|| self.for_each_missing_error(element))?;
        let (item, collection) = parse_for_each(&self.current_fragment_id, each)
            .map_err(|error| locate_for_error(error, element))?;

        let named_id = validate_for_id(&self.current_fragment_id, &element.tag)
            .map_err(|error| locate_for_error(error, element))?;
        let is_reference = named_id.is_some() && element.self_closing();
        let for_key =
            parse_for_tag_key(&self.current_fragment_id, item, &element.tag, is_reference)
                .map_err(|error| locate_for_error(error, element))?;
        let virtual_attrs =
            virtual_repeat::parse_virtual_for_attrs(&self.current_fragment_id, &element.tag)
                .map_err(|error| virtual_repeat::locate_virtual_error(error, element))?;
        let virtual_config = if let Some(attrs) = virtual_attrs {
            let is_page_template = self.body_depth > 0
                || self.route_depth > 0
                || !self.current_fragment_id.contains('-')
                || ((self.plugin.is_some() || !self.component_registry.is_empty())
                    && !self.component_registry.contains(&self.current_fragment_id));
            if is_page_template {
                return Err(virtual_repeat::locate_virtual_error(
                    virtual_repeat::page_level_virtual_error(&self.current_fragment_id).into(),
                    element,
                ));
            }
            if self.for_depth > 0 || named_id.is_some() || element.self_closing() {
                return Err(virtual_repeat::locate_virtual_error(
                    virtual_repeat::invalid_virtual_nesting_error(&self.current_fragment_id).into(),
                    element,
                ));
            }
            let body_html = &element.source()[element.inner()];
            let row_table_cols = virtual_repeat::count_first_tr_cells(body_html);
            let (container_kind, table_cols, is_aria_grid) =
                virtual_repeat::classify_container_and_scroll_root(
                    &self.current_fragment_id,
                    &attrs,
                    &self.open_elements,
                    element.source(),
                    row_table_cols,
                )
                .map_err(|error| virtual_repeat::locate_virtual_error(error, element))?;
            let analysis = virtual_repeat::analyze_virtual_body(
                &self.current_fragment_id,
                item,
                body_html,
                &virtual_repeat::VirtualBodyContext {
                    container_kind,
                    attrs: &attrs,
                    for_key_path: for_key.as_deref(),
                },
            )
            .map_err(|error| virtual_repeat::locate_virtual_error(error, element))?;
            self.virtual_owners.insert(self.current_fragment_id.clone());
            Some(Box::new(virtual_repeat::build_virtual_proto_config(
                &attrs,
                &analysis,
                container_kind,
                table_cols,
                is_aria_grid,
            )))
        } else {
            if for_key.is_some() {
                plugin::webui::reject_duplicate_for_and_child_key_in_namespace(
                    &self.current_fragment_id,
                    &element.source()[element.inner()],
                    self.markup_namespace,
                )
                .map_err(|error| locate_for_error(error, element))?;
            }
            None
        };
        let fragment_id = if let Some(id) = named_id {
            let scoped_id = format!(
                "{id}-{}",
                self.loop_owner_indices[&self.current_fragment_id]
            );
            let variant_id =
                named_for_variant_id(&scoped_id, self.markup_namespace, self.preserve_whitespace);
            if !self.specializing_named_for_ws {
                self.named_for_loops
                    .register(
                        &self.current_fragment_id,
                        id,
                        item,
                        (!element.self_closing(), element.start),
                    )
                    .map_err(|error| locate_for_error(error, element))?;
                self.reserve_named_for_fragment_id(&scoped_id, Some(element))?;
                if variant_id != scoped_id {
                    self.reserve_named_for_fragment_id(&variant_id, Some(element))?;
                }
            }
            let ctx_bit = self.markup_namespace.context_bit(self.preserve_whitespace);
            let variant_idx = if let Some(&idx) = self.named_for_ws_index.get(&scoped_id) {
                idx
            } else {
                let idx = self.named_for_ws_variants.len();
                self.named_for_ws_index.insert(scoped_id.clone(), idx);
                self.named_for_ws_variants.push(NamedForWsVariant {
                    base_scoped_id: scoped_id.clone(),
                    def_range: None,
                    used_contexts: 0,
                    built_contexts: 0,
                });
                idx
            };
            let variant = &mut self.named_for_ws_variants[variant_idx];
            variant.used_contexts |= ctx_bit;
            if !element.self_closing() && !self.specializing_named_for_ws {
                variant.def_range = Some((
                    element.inner(),
                    depth + 1,
                    self.markup_namespace,
                    self.preserve_whitespace,
                ));
                variant.built_contexts |= ctx_bit;
            }
            variant_id
        } else {
            self.next_fragment_id("for")
        };
        if named_id.is_some() && (element.self_closing() || self.specializing_named_for_ws) {
            self.add_for_fragment(
                (item.to_string(), collection.to_string(), fragment_id),
                None,
                fragments,
            );
            return Ok(());
        }
        let parent = ParseContext {
            fragments: std::mem::take(fragments),
            raw_buffer: std::mem::take(&mut self.raw_buffer),
        };
        if !self.current_inlined_style_sites.is_empty() {
            self.saved_fragment_inlined_styles
                .push(std::mem::take(&mut self.current_fragment_inlined_styles));
        }

        let previous_for_depth = self.for_depth;
        let previous_virtual_for_depth = self.virtual_for_depth;
        self.for_depth += 1;
        if virtual_config.is_some() {
            self.virtual_for_depth += 1;
        }
        ops.push(ParseOp::CompleteFor {
            parent,
            item: item.to_string(),
            collection: collection.to_string(),
            fragment_id,
            named_definition: named_id.is_some(),
            previous_for_depth,
            previous_virtual_for_depth,
            virtual_config,
        });
        if named_id.is_some() {
            // A reference can render this body in a different HTML placement.
            self.enter_opaque_style_source_scope(ops);
        }
        self.push_scoped_parse(ops, element.inner(), depth + 1);
        Ok(())
    }

    fn next_fragment_id(&mut self, prefix: &str) -> String {
        loop {
            let id = self.id_counter.next_id(prefix);
            if !self.named_for_fragment_ids.contains(&id) {
                return id;
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn for_id_collision_error(&self, element: &Element<'_>, id: &str) -> ParserError {
        self.authoring_error_at(
            codes::INVALID_FOR_ID,
            "named <for> id conflicts with an existing fragment",
            element,
        )
        .element("for")
        .help(format!(
            "choose a different id; the fragment name '{id}' is already in use"
        ))
        .into()
    }

    /// Build the error for an `<if>` missing its `condition` attribute (cold
    /// path).
    #[cold]
    #[inline(never)]
    fn if_condition_missing_error(&self, element: &Element<'_>) -> ParserError {
        let diag = self
            .authoring_error_at(
                codes::MISSING_IF_CONDITION,
                "missing condition attribute on <if>",
                element,
            )
            .element("if");
        match Self::attr_typo_suggestion(element, "condition") {
            Some(typo) => diag.help(format!(
                "found `{typo}` \u{2014} did you mean condition=\"expression\"?"
            )),
            None => diag.help("add condition=\"expression\", e.g. <if condition=\"isActive\">"),
        }
        .into()
    }

    /// Build the error for a malformed `<if condition>` expression (cold path).
    #[cold]
    #[inline(never)]
    fn if_condition_invalid_error(&self, element: &Element<'_>, condition: &str) -> ParserError {
        self.authoring_error_at(
            codes::INVALID_IF_CONDITION,
            "invalid <if> condition expression",
            element,
        )
        .element("if")
        .snippet(format!("condition=\"{condition}\""))
        .help("use a simple expression like \"isActive\", \"count > 0\", or \"!hidden\"")
        .into()
    }

    fn enter_if_directive<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if let Some(error) = lazy::if_attribute_error(&element.tag) {
            return Err(error
                .component(&self.current_fragment_id)
                .at_offset(element.source(), element.start)
                .into());
        }
        if element
            .attrs()
            .any(|attr| lazy::is_global_event_attr(attr.name))
        {
            self.validate_if_global_events(element)?;
        }
        let condition_str = element
            .attr("condition")
            .ok_or_else(|| self.if_condition_missing_error(element))?;

        let condition = self
            .condition_parser
            .parse(strip_condition_braces(condition_str))
            .map_err(|_| self.if_condition_invalid_error(element, condition_str))?;
        self.check_condition_operators(
            &condition,
            element,
            &format!("condition=\"{condition_str}\""),
            element.start,
        );

        let lazy = element.has_attr("lazy");
        if lazy {
            if self.in_fallback {
                return Err(self.invalid_boundary_fallback_error(
                    element,
                    "<if lazy> is not allowed inside <fallback>",
                    "remove `lazy` inside <fallback>; fallbacks are transient server-rendered placeholders",
                ));
            }
            self.validate_lazy_condition(element)?;
        }
        self.flush_raw_buffer(fragments);
        let parent = ParseContext {
            fragments: std::mem::take(fragments),
            raw_buffer: std::mem::take(&mut self.raw_buffer),
        };
        if !self.current_inlined_style_sites.is_empty() {
            self.saved_fragment_inlined_styles
                .push(std::mem::take(&mut self.current_fragment_inlined_styles));
        }
        let fragment_id = if lazy {
            let id = lazy::fragment_id(&self.current_fragment_id, self.lazy_ordinal);
            self.lazy_ordinal += 1;
            id
        } else {
            self.next_fragment_id("if")
        };

        ops.push(ParseOp::CompleteIf {
            parent,
            condition,
            fragment_id,
            lazy,
        });
        self.push_scoped_parse(ops, element.inner(), depth + 1);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn for_global_event_error(&self, element: &Element<'_>, attr_name: &str) -> ParserError {
        self.authoring_error_at(
            codes::INVALID_GLOBAL_EVENT,
            format!("global event listener `{attr_name}` is not supported on <for>"),
            element,
        )
        .element("for")
        .help(
            "attach `@window:*` or `@document:*` on the component root `<template>` or an `<if>` block instead (for example `<if condition=\"item.open\" @document:keydown=\"{onKey(e)}\">`)",
        )
        .into()
    }

    #[cold]
    #[inline(never)]
    fn validate_if_global_events(&self, element: &Element<'_>) -> Result<()> {
        let is_page_template = self.body_depth > 0
            || self.route_depth > 0
            || !self.current_fragment_id.contains('-')
            || ((self.plugin.is_some() || !self.component_registry.is_empty())
                && !self.component_registry.contains(&self.current_fragment_id));
        if is_page_template {
            return Err(self
                .authoring_error_at(
                    codes::INVALID_GLOBAL_EVENT,
                    "global `@window:*` / `@document:*` listener on `<if>` requires a component",
                    element,
                )
                .element("if")
                .help(
                    "move the conditional global listener into an interactive custom-element component with a paired `.ts`/`.js` class",
                )
                .into());
        }
        if self
            .plugin
            .as_ref()
            .is_some_and(|plugin| !plugin.supports_global_events())
        {
            return Err(self
                .authoring_error_at(
                    codes::INVALID_GLOBAL_EVENT,
                    "the selected client plugin does not support `@window:*` / `@document:*` global listeners",
                    element,
                )
                .element("if")
                .help("use the WebUI client plugin (`--plugin webui`), or remove the global listener")
                .into());
        }
        for attr in element.attrs() {
            if lazy::is_global_event_attr(attr.name) {
                plugin::webui::validate_global_event_attr(
                    &self.current_fragment_id,
                    "if",
                    attr.name,
                    attr.value,
                )
                .map_err(|err| match err {
                    ParserError::Template(diag) => (*diag)
                        .at_offset(element.source(), element.start + attr.raw_range.start)
                        .into(),
                    other => other,
                })?;
            }
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn validate_lazy_condition(&mut self, element: &Element<'_>) -> Result<()> {
        let trigger = element.attr("lazy");
        if lazy::Trigger::parse(trigger).is_none() {
            return Err(lazy::invalid_trigger(trigger.unwrap_or_default())
                .component(&self.current_fragment_id)
                .at_offset(element.source(), element.start)
                .into());
        }
        if self
            .plugin
            .as_ref()
            .is_some_and(|plugin| !plugin.supports_lazy_fragments())
        {
            return Err(self
                .authoring_error_at(
                    codes::UNSUPPORTED_LAZY_PLUGIN,
                    "the selected client plugin does not support lazy template bodies",
                    element,
                )
                .element("if")
                .help("select a client plugin with lazy fragment support, or remove lazy")
                .into());
        }
        Ok(())
    }

    /// Track whether `name` opens (or shields from) an HTML insertion mode
    /// that foster-parents unknown elements, pushing a restore op when the
    /// depth changes.
    ///
    /// Called for every regular element, so the common `Transparent` case
    /// does no work beyond the classification compare — no op is pushed and
    /// no field is written.
    #[inline]
    fn enter_foster_context<'a>(&mut self, name: &str, ops: &mut Vec<ParseOp<'a>>) {
        match foster_context_of(name) {
            FosterContext::Transparent => {}
            FosterContext::Hostile => {
                ops.push(ParseOp::RestoreFosterDepth(self.foster_context_depth));
                self.foster_context_depth += 1;
            }
            FosterContext::Barrier => {
                if self.foster_context_depth != 0 {
                    ops.push(ParseOp::RestoreFosterDepth(self.foster_context_depth));
                    self.foster_context_depth = 0;
                }
            }
        }
    }

    #[inline]
    fn enter_boundary_parent_scope<'a>(
        &mut self,
        element: &Element<'a>,
        ops: &mut Vec<ParseOp<'a>>,
    ) {
        if element.name().eq_ignore_ascii_case("template") && element.has_attr("shadowrootmode") {
            ops.push(ParseOp::RestoreShadowTemplateDepth(
                self.shadow_template_depth,
            ));
            self.shadow_template_depth += 1;
            return;
        }
        let Some(scope) = boundary_parent_scope(element.name()) else {
            return;
        };
        ops.push(ParseOp::RestoreBoundaryParentScope(
            self.boundary_parent_scope,
        ));
        self.boundary_parent_scope = Some(scope);
    }

    #[inline]
    fn enter_component_content_scope<'a>(&mut self, ops: &mut Vec<ParseOp<'a>>) {
        ops.push(ParseOp::RestoreBoundaryParentScope(
            self.boundary_parent_scope,
        ));
        if is_html_text_only_scope(self.boundary_parent_scope) {
            self.enter_opaque_style_source_scope(ops);
        }
        self.boundary_parent_scope = Some("component host content");
    }

    #[inline]
    fn has_any_style_strategy(&self) -> bool {
        self.options.css_strategy == CssStrategy::Style
            || self
                .component_registry
                .has_css_strategy_override(CssStrategy::Style)
    }

    #[inline]
    fn effective_css_strategy(&self, tag_name: &str) -> CssStrategy {
        self.component_registry
            .css_strategy_override(tag_name)
            .unwrap_or(self.options.css_strategy)
    }

    #[inline]
    fn current_style_source_eligible(&self) -> bool {
        self.has_any_style_strategy()
            && !self.opaque_style_source_scope
            && self.foster_context_depth == 0
            && !is_html_text_only_scope(self.boundary_parent_scope)
    }

    fn enter_opaque_style_source_scope(&mut self, ops: &mut Vec<ParseOp<'_>>) {
        if self.has_any_style_strategy() && !self.opaque_style_source_scope {
            ops.push(ParseOp::RestoreStyleSourceScope);
            self.opaque_style_source_scope = true;
        }
    }

    /// Enter a `<boundary name="…">` directive.
    ///
    /// `<boundary>` is a reserved, compile-time-only directive (see
    /// "Progressive Streaming Hydration" in `DESIGN.md`): it emits no wrapper
    /// element. Its children stay inline in the owner's record, bracketed by a
    /// [`BoundaryPhase::Start`]/[`BoundaryPhase::End`] fragment pair.
    ///
    /// # Errors
    ///
    /// Returns [`ParserError::Template`] when:
    /// - the boundary is nested inside another open boundary
    ///   ([`codes::NESTED_BOUNDARY`]);
    /// - the boundary is outside an open `<body>`
    ///   ([`codes::BOUNDARY_OUTSIDE_BODY`]);
    /// - the boundary sits in an HTML foster-parenting context such as
    ///   `<table>`/`<tbody>`/`<tr>`/`<select>`
    ///   ([`codes::BOUNDARY_IN_FOSTER_CONTEXT`]);
    /// - the boundary would cut through component host content or native
    ///   raw/inert content ([`codes::BOUNDARY_CROSSES_SCOPE`]);
    /// - `name` is missing/empty ([`codes::MISSING_BOUNDARY_NAME`]), dynamic
    ///   ([`codes::INVALID_BOUNDARY_NAME`]), or a duplicate within its owner
    ///   ([`codes::DUPLICATE_BOUNDARY_NAME`]).
    /// - the boundary sits inside a `<for>` repeat body
    ///   ([`codes::BOUNDARY_IN_REPEAT`]), or an authored key is malformed
    ///   ([`codes::INVALID_BOUNDARY_KEY`]).
    fn enter_boundary_directive<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if let Some(scope) = self.boundary_parent_scope {
            return Err(self.boundary_scope_error(element, scope));
        }
        if self.in_boundary {
            return Err(self.nested_boundary_error(element));
        }
        if self.virtual_for_depth != 0 {
            return Err(virtual_repeat::locate_virtual_error(
                virtual_repeat::invalid_virtual_nesting_error(&self.current_fragment_id).into(),
                element,
            ));
        }
        if self.for_depth != 0 {
            return Err(self.boundary_in_repeat_error(element));
        }
        let owner_fragment_id = self.current_fragment_id.clone();
        let owner_is_component = self.component_registry.contains(&owner_fragment_id);
        if !owner_is_component && self.body_depth == 0 && self.route_depth == 0 {
            return Err(self.boundary_outside_body_error(element));
        }
        if self.foster_context_depth != 0 {
            return Err(self.boundary_in_foster_context_error(element));
        }

        let name = self.validate_boundary_name(element)?;
        let defer_explicit = self.validate_boundary_attributes(element)?;
        let in_shadow = self.is_in_shadow_root_for_owner(&owner_fragment_id);
        if defer_explicit && in_shadow {
            return Err(self.boundary_not_deferrable_error(
                element,
                &name,
                ExplicitDeferReason::DeferAttr,
            ));
        }
        let inserted = self
            .boundary_names_by_owner
            .entry(owner_fragment_id.clone())
            .or_default()
            .insert(name.clone());
        if !inserted {
            return Err(self.duplicate_boundary_name_error(element, &name));
        }
        let key = self.validate_boundary_key(element)?;
        let declaration_id = self.allocate_boundary_declaration_id(element)?;
        if in_shadow {
            self.shadow_authored_boundaries.insert(declaration_id);
        }
        if defer_explicit {
            self.explicit_defer_boundaries
                .insert(declaration_id, ExplicitDeferReason::DeferAttr);
        }
        self.in_boundary = true;
        self.add_fragment(
            WebUIFragment {
                fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                    declaration_id,
                    owner_fragment_id,
                    name,
                    key,
                    may_repeat: false,
                    fallback_fragment_id: String::new(),
                    deferrable: !in_shadow,
                }))),
            },
            fragments,
        );
        self.active_boundary = Some(ActiveBoundaryParse {
            declaration_id,
            start_fragment_index: fragments.len() - 1,
            body_depth: depth + 1,
            has_fallback: false,
        });

        ops.push(ParseOp::CompleteBoundary {
            boundary: PendingBoundary { declaration_id },
        });
        self.push_scoped_parse(ops, element.inner(), depth + 1);
        Ok(())
    }

    fn validate_boundary_attributes(&self, element: &Element<'_>) -> Result<bool> {
        let mut defer_explicit = false;
        for attr in element.attrs() {
            match attr.name {
                "name" | "key" => {}
                "defer" => {
                    if let Some(value) = attr.value {
                        if !value.is_empty() && !value.eq_ignore_ascii_case("defer") {
                            return Err(self.invalid_boundary_attribute_error(
                                element,
                                attr.name,
                                Some(value),
                            ));
                        }
                    }
                    defer_explicit = true;
                }
                other => {
                    return Err(self.invalid_boundary_attribute_error(element, other, attr.value));
                }
            }
        }
        Ok(defer_explicit)
    }

    fn enter_boundary_fallback_directive<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if self.in_fallback {
            return Err(self.invalid_boundary_fallback_error(
                element,
                "nested <fallback> is not allowed",
                "remove the inner <fallback>; a <boundary> accepts a single direct <fallback> child",
            ));
        }
        let Some(active) = self.active_boundary.as_ref() else {
            return Err(self.invalid_boundary_fallback_error(
                element,
                "<fallback> is only valid as a direct child of <boundary>",
                "place <fallback> directly inside <boundary name=\"...\">...</boundary>",
            ));
        };
        let (declaration_id, start_fragment_index, body_depth, has_fallback) = (
            active.declaration_id,
            active.start_fragment_index,
            active.body_depth,
            active.has_fallback,
        );
        if depth != body_depth {
            return Err(self.invalid_boundary_fallback_error(
                element,
                "<fallback> must be a direct child of <boundary>",
                "move <fallback> directly under the enclosing <boundary> element",
            ));
        }
        if has_fallback {
            return Err(self.invalid_boundary_fallback_error(
                element,
                "duplicate <fallback> inside <boundary>",
                "keep at most one <fallback> child per <boundary>",
            ));
        }
        if element.attrs().next().is_some() {
            return Err(self.invalid_boundary_fallback_error(
                element,
                "<fallback> does not accept attributes",
                "remove attributes from <fallback> and place them on an HTML element inside it",
            ));
        }
        let (boundary_owner, boundary_name) = fragments
            .get(start_fragment_index)
            .and_then(|f| match f.fragment.as_ref() {
                Some(Fragment::Boundary(b)) => Some((b.owner_fragment_id.clone(), b.name.clone())),
                _ => None,
            })
            .unwrap_or_else(|| (self.current_fragment_id.clone(), String::new()));
        if self.is_in_shadow_root_for_owner(&boundary_owner) {
            return Err(self.boundary_not_deferrable_error(
                element,
                &boundary_name,
                ExplicitDeferReason::Fallback,
            ));
        }
        if let Some(active) = self.active_boundary.as_mut() {
            active.has_fallback = true;
        }
        self.explicit_defer_boundaries
            .insert(declaration_id, ExplicitDeferReason::Fallback);
        self.flush_raw_buffer(fragments);
        let parent = ParseContext {
            fragments: std::mem::take(fragments),
            raw_buffer: std::mem::take(&mut self.raw_buffer),
        };
        let fragment_id = self.next_fragment_id("boundary_fallback");
        self.in_fallback = true;
        ops.push(ParseOp::CompleteBoundaryFallback {
            parent,
            fragment_id,
        });
        self.push_scoped_parse(ops, element.inner(), depth + 1);
        Ok(())
    }

    /// Validate `<boundary name>`: required, non-empty, and static (no
    /// `{{binding}}`).
    fn validate_boundary_name(&self, element: &Element<'_>) -> Result<String> {
        let name = element.attr("name").unwrap_or_default();
        if name.trim().is_empty() {
            return Err(self.missing_boundary_name_error(element));
        }
        if name.contains("{{") {
            return Err(self.invalid_boundary_name_error(element, name));
        }
        Ok(name.to_string())
    }

    fn validate_boundary_key(&self, element: &Element<'_>) -> Result<Option<String>> {
        if !element.has_attr("key") {
            return Ok(None);
        }
        let Some(raw) = element.attr("key") else {
            return Err(self.invalid_boundary_key_error(element, ""));
        };
        let trimmed = raw.trim();
        let braced = trimmed.starts_with("{{") || trimmed.ends_with("}}");
        let normalized = if braced {
            trimmed
                .strip_prefix("{{")
                .and_then(|value| value.strip_suffix("}}"))
                .filter(|value| !value.starts_with('{') && !value.ends_with('}'))
                .map(str::trim)
                .filter(|value| !value.is_empty())
        } else {
            (!trimmed.is_empty()).then_some(trimmed)
        };
        let Some(normalized) = normalized else {
            return Err(self.invalid_boundary_key_error(element, raw));
        };
        Ok(Some(normalized.to_string()))
    }

    fn allocate_boundary_declaration_id(&mut self, element: &Element<'_>) -> Result<u32> {
        let declaration_id = self.next_boundary_declaration_id;
        let Some(next) = declaration_id.checked_add(1) else {
            return Err(self.too_many_boundaries_error(element));
        };
        self.next_boundary_declaration_id = next;
        Ok(declaration_id)
    }

    /// Build the error for a `<boundary>` missing its `name` attribute
    /// (cold path).
    #[cold]
    #[inline(never)]
    fn missing_boundary_name_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::MISSING_BOUNDARY_NAME,
            "missing name attribute on <boundary>",
            element,
        )
        .element("boundary")
        .help("add a unique static name, e.g. <boundary name=\"counter-ready\">")
        .into()
    }

    /// Build the error for a `<boundary name>` that is not a static
    /// string literal (cold path).
    #[cold]
    #[inline(never)]
    fn invalid_boundary_name_error(&self, element: &Element<'_>, name: &str) -> ParserError {
        self.authoring_error_at(
            codes::INVALID_BOUNDARY_NAME,
            "invalid name attribute on <boundary>",
            element,
        )
        .element("boundary")
        .snippet(format!("name=\"{name}\""))
        .help("boundary names must be a static string literal, e.g. name=\"counter-ready\"")
        .into()
    }

    /// Build the error for a duplicate `<boundary name>` within one owner.
    #[cold]
    #[inline(never)]
    fn duplicate_boundary_name_error(&self, element: &Element<'_>, name: &str) -> ParserError {
        self.authoring_error_at(
            codes::DUPLICATE_BOUNDARY_NAME,
            format!("duplicate <boundary> name \"{name}\""),
            element,
        )
        .element("boundary")
        .help("boundary names must be unique within their entry or component template; rename one of the declarations")
        .into()
    }

    #[cold]
    #[inline(never)]
    fn missing_boundary_key_error(owner: &str, name: &str) -> ParserError {
        Diagnostic::error(format!(
            "boundary \"{name}\" renders more than once and has no key"
        ))
        .code(codes::MISSING_BOUNDARY_KEY)
        .component(owner)
        .element("boundary")
        .snippet(format!("name=\"{name}\""))
        .help(
            "the owning template is rendered from more than one callsite, so every occurrence \
             needs a distinct key, e.g. key=\"{{sectionId}}\" — or render the declaration from a \
             single callsite",
        )
        .into()
    }

    /// Build the error for a `<boundary>` authored directly inside `<for>`.
    #[cold]
    #[inline(never)]
    fn boundary_in_repeat_error(&self, element: &Element<'_>) -> ParserError {
        let name = element.attr("name").unwrap_or_default();
        self.authoring_error_at(
            codes::BOUNDARY_IN_REPEAT,
            "<boundary> is not valid inside a <for> repeat",
            element,
        )
        .element("boundary")
        .snippet(format!("name=\"{name}\""))
        .help(
            "a repeat iteration cannot suspend: move the boundary outside the <for>, or wrap the \
             whole <for> in one <boundary> to render the list as a single independently paced \
             region",
        )
        .into()
    }

    #[cold]
    #[inline(never)]
    fn invalid_boundary_key_error(&self, element: &Element<'_>, key: &str) -> ParserError {
        self.authoring_error_at(
            codes::INVALID_BOUNDARY_KEY,
            "invalid key expression on <boundary>",
            element,
        )
        .element("boundary")
        .snippet(format!("key=\"{key}\""))
        .help("use a non-empty expression such as key=\"item.id\" or key=\"{{item.id}}\"")
        .into()
    }

    #[cold]
    #[inline(never)]
    fn too_many_boundaries_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::TOO_MANY_BOUNDARIES,
            "too many boundary declarations",
            element,
        )
        .element("boundary")
        .help("split this build into smaller protocols so each declaration has a unique u32 ID")
        .into()
    }

    /// Build the error for a `<boundary>` nested inside another open
    /// boundary (cold path).
    #[cold]
    #[inline(never)]
    fn nested_boundary_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::NESTED_BOUNDARY,
            "nested <boundary> is not allowed",
            element,
        )
        .element("boundary")
        .help("boundaries cannot be nested; close the enclosing <boundary> before opening another")
        .into()
    }

    /// Build the error for a `<boundary>` that would cut through a native
    /// raw/inert scope or component host content.
    #[cold]
    #[inline(never)]
    fn boundary_scope_error(&self, element: &Element<'_>, scope: &str) -> ParserError {
        self.authoring_error_at(
            codes::BOUNDARY_CROSSES_SCOPE,
            format!("<boundary> cannot appear inside {scope}"),
            element,
        )
        .element("boundary")
        .help("move the <boundary> outside this raw, inert, or component-host content scope")
        .into()
    }

    /// Build the error for a `<boundary>` outside an open body.
    #[cold]
    #[inline(never)]
    fn boundary_outside_body_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::BOUNDARY_OUTSIDE_BODY,
            "<boundary> must appear inside <body>",
            element,
        )
        .element("boundary")
        .help("move the <boundary> between the opening <body> and its matching </body>")
        .into()
    }

    /// Build the error for a `<boundary>` inside an HTML
    /// foster-parenting insertion mode (cold path).
    ///
    /// The browser would move the generated `<webui-hydrate>` sentinel out of
    /// the table while leaving its payload `<script>` behind, so the
    /// coordinator could not pair them and would halt hydration for the whole
    /// page. Rejecting at build time keeps that failure impossible.
    #[cold]
    #[inline(never)]
    fn boundary_in_foster_context_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::BOUNDARY_IN_FOSTER_CONTEXT,
            "<boundary> cannot appear inside a table or select context",
            element,
        )
        .element("boundary")
        .help(
            "the HTML parser moves unknown elements out of <table>/<tbody>/<tr>/<select>, which would split the hydration sentinel from its payload; wrap the whole <table> in the boundary, or move it inside a <td>, <th>, or <caption>",
        )
        .into()
    }

    #[cold]
    #[inline(never)]
    fn route_boundary_placement_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::INVALID_ROUTE_BOUNDARY_PLACEMENT,
            "route boundary must be a direct <route> child",
            element,
        )
        .element("boundary")
        .help("move the <boundary> directly under <route>, or place it in the route component template")
        .into()
    }

    /// Build the error for an authored `<webui-hydrate>` (cold path).
    /// `<webui-hydrate>` is reserved for the compiler/handler-generated
    /// runtime hydration sentinel and must never appear in authored markup.
    #[cold]
    #[inline(never)]
    fn invalid_boundary_attribute_error(
        &self,
        element: &Element<'_>,
        attr: &str,
        value: Option<&str>,
    ) -> ParserError {
        let snippet = match value {
            Some(v) => format!("{attr}=\"{v}\""),
            None => attr.to_string(),
        };
        let help = if attr == "defer" {
            "use the boolean `defer` attribute without a value, e.g. <boundary name=\"hero\" defer>"
                .to_string()
        } else {
            format!(
                "unsupported attribute `{attr}` on <boundary>; supported attributes are `name`, `key`, and `defer`"
            )
        };
        self.authoring_error_at(
            codes::INVALID_BOUNDARY_ATTRIBUTE,
            "invalid attribute on <boundary>",
            element,
        )
        .element("boundary")
        .snippet(snippet)
        .help(help)
        .into()
    }

    #[cold]
    #[inline(never)]
    fn invalid_boundary_fallback_error(
        &self,
        element: &Element<'_>,
        title: &str,
        help: &str,
    ) -> ParserError {
        self.authoring_error_at(codes::INVALID_BOUNDARY_FALLBACK, title, element)
            .element("fallback")
            .help(help)
            .into()
    }

    #[inline]
    fn is_in_shadow_root_for_owner(&self, owner: &str) -> bool {
        self.shadow_template_depth > 0
            || self
                .component_dom_analyses
                .get(owner)
                .is_some_and(|analysis| analysis.uses_shadow_dom)
    }

    #[cold]
    #[inline(never)]
    fn boundary_not_deferrable_error(
        &self,
        element: &Element<'_>,
        name: &str,
        reason: ExplicitDeferReason,
    ) -> ParserError {
        let feature = match reason {
            ExplicitDeferReason::DeferAttr => "`defer`",
            ExplicitDeferReason::Fallback => "`<fallback>`",
        };
        let message = format!("boundary \"{name}\" uses {feature} inside a ShadowRoot");
        let help = "out-of-order `<template for>` patches in `<body>` can only target Document \
                    TreeScope (Light DOM) HTML parents; move the `<boundary>` out of the \
                    ShadowRoot, or remove `defer`/`<fallback>` to stream this boundary in order";
        self.authoring_error_at(codes::BOUNDARY_NOT_DEFERRABLE, message, element)
            .element("boundary")
            .snippet(format!("name=\"{name}\""))
            .help(help)
            .into()
    }

    #[cold]
    #[inline(never)]
    fn finalize_boundary_not_deferrable_error(
        owner: &str,
        name: &str,
        reason: ExplicitDeferReason,
    ) -> ParserError {
        let feature = match reason {
            ExplicitDeferReason::DeferAttr => "`defer`",
            ExplicitDeferReason::Fallback => "`<fallback>`",
        };
        let message = format!(
            "boundary \"{name}\" uses {feature} in a template rendered inside a ShadowRoot"
        );
        let help = "out-of-order `<template for>` patches in `<body>` can only target Document \
                    TreeScope (Light DOM) HTML parents; move the `<boundary>` out of the \
                    ShadowRoot, or remove `defer`/`<fallback>` to stream in order";
        Diagnostic::error(message)
            .code(codes::BOUNDARY_NOT_DEFERRABLE)
            .component(owner)
            .element("boundary")
            .snippet(format!("name=\"{name}\""))
            .help(help)
            .into()
    }

    #[cold]
    #[inline(never)]
    fn authored_webui_hydrate_error(&self, element: &Element<'_>) -> ParserError {
        self.authoring_error_at(
            codes::AUTHORED_WEBUI_HYDRATE,
            "<webui-hydrate> is reserved for the generated runtime sentinel",
            element,
        )
        .element("webui-hydrate")
        .help("remove <webui-hydrate>; it is emitted only by the compiler/handler, never authored")
        .into()
    }

    fn enter_component_directive<'a>(
        &mut self,
        element: &Element<'a>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
        ops: &mut Vec<ParseOp<'a>>,
    ) -> Result<()> {
        if self.in_fallback {
            return Err(self.invalid_boundary_fallback_error(
                element,
                &format!(
                    "component <{}> is not allowed inside <fallback>",
                    element.name()
                ),
                "keep <fallback> to static HTML, {{bindings}}, <if>, and <for>; component hosts belong in the boundary body",
            ));
        }
        if self.shadow_template_depth > 0 {
            self.shadow_entered_records
                .insert(element.name().to_string());
        }
        if !self.inlined_parents_by_leaf.is_empty() {
            let saved_raw = std::mem::take(&mut self.raw_buffer);
            let res = self.dematerialize_inlined_leaf(element.name());
            self.raw_buffer = saved_raw;
            res?;
        }
        let needs_template_build = !self.fragment_records.contains_key(element.name());
        let cached_dom_analysis = self.component_dom_analyses.get(element.name()).copied();
        let has_plugin_artifact = self
            .component_registry
            .component_artifact_source(element.name())
            .is_some();
        let authored_html = if needs_template_build || cached_dom_analysis.is_none() {
            self.component_registry
                .component_authored_source(element.name())
        } else {
            None
        };
        let (dom_analysis, template_source) = {
            let component = self.component_registry.get(element.name()).ok_or_else(|| {
                self.authoring_error_at(
                    codes::UNKNOWN_COMPONENT,
                    format!("unknown component <{}>", element.name()),
                    element,
                )
                .help(self.unknown_component_help(element.name()))
            })?;
            (
                cached_dom_analysis.map_or_else(
                    || {
                        let fast_html = (has_plugin_artifact
                            && self.options.dom_strategy == DomStrategy::Shadow)
                            .then(|| {
                                Self::append_shadow_mode_if_missing(component.html_content.clone())
                            });
                        analyze_component_dom_with_diagnostic_source(
                            element.name(),
                            fast_html.as_deref().unwrap_or(&component.html_content),
                            self.options.dom_strategy,
                            authored_html.as_deref(),
                        )
                    },
                    Ok,
                )?,
                needs_template_build.then(|| {
                    (
                        component.html_content.clone(),
                        component.css_content.clone(),
                    )
                }),
            )
        };
        if cached_dom_analysis.is_none() {
            self.component_dom_analyses
                .insert(element.name().to_string(), dom_analysis);
        }

        self.flush_raw_buffer(fragments);
        fragments.push(structural_signal(format!(
            "streaming_span_start:{}",
            element.name()
        )));
        self.add_raw_fragment("<");
        self.add_raw_fragment(element.name());
        if self
            .component_registry
            .render_policy(element.name())
            .is_some_and(ComponentRenderPolicy::is_interaction_hydration)
        {
            self.add_raw_fragment(" data-webui-interaction");
        }

        let binding_count = self
            .process_tag_attributes(element, fragments, true)?
            .binding_count;
        if let Some(ref mut p) = self.plugin {
            if let Some(data) = p.finish_opening_tag(ElementStartContext {
                tag_name: element.name(),
                binding_count,
            }) {
                self.add_fragment(WebUIFragment::plugin(data), fragments);
            }
        }

        if !dom_analysis.uses_shadow_dom
            && self
                .component_registry
                .get(element.name())
                .is_some_and(|c| {
                    virtual_repeat::light_component_has_root_virtual_for(&c.html_content)
                })
            && !element
                .attrs()
                .any(|attr| attr.name.eq_ignore_ascii_case("data-wv-list"))
        {
            self.add_raw_fragment(" data-wv-list");
        }

        // Emit a compiler-owned streamed SSR root signal immediately before the
        // component opening tag closes. Ordinary rendering ignores it byte-for-byte;
        // streaming rendering consumes it to inject ` data-ws` inside the opening tag
        // (so the marker exists before custom-element upgrade). Placing the signal
        // between the attribute run and the closing `>` is required because an
        // attribute cannot be injected once `>` has already been flushed.
        self.flush_raw_buffer(fragments);
        fragments.push(structural_signal(format!(
            "streaming_root:{}",
            element.name()
        )));

        if element.self_closing() {
            self.add_raw_fragment("/>");
        } else {
            self.add_raw_fragment(">");
        }

        self.flush_raw_buffer(fragments);

        if let Some((html_content, css_content)) = template_source {
            self.compile_and_parse_component(
                element.name(),
                &html_content,
                css_content.as_deref(),
                authored_html.as_deref(),
            )?;
        }

        let mut component = WebUIFragment::component(element.name());
        if self.current_style_source_eligible() {
            if let Some(web_ui_fragment::Fragment::Component(component)) =
                component.fragment.as_mut()
            {
                component.streaming_style_source = true;
            }
        }
        fragments.push(component);

        if element.self_closing() {
            fragments.push(structural_signal(format!(
                "streaming_span_end:{}",
                element.name()
            )));
        } else {
            ops.push(ParseOp::EndComponent(element.name()));
            self.enter_component_content_scope(ops);
            self.push_scoped_parse(ops, element.inner(), depth + 1);
        }

        Ok(())
    }

    fn analyze_component_dom(
        &mut self,
        tag_name: &str,
        source: &str,
        authored_source: Option<&str>,
    ) -> Result<ComponentDomAnalysis> {
        if let Some(analysis) = self.component_dom_analyses.get(tag_name) {
            return Ok(*analysis);
        }
        let analysis = analyze_component_dom_with_diagnostic_source(
            tag_name,
            source,
            self.options.dom_strategy,
            authored_source,
        )?;
        self.component_dom_analyses
            .insert(tag_name.to_string(), analysis);
        Ok(analysis)
    }

    fn process_text(
        &mut self,
        source: &str,
        text_offset: usize,
        content: &str,
        fragments: &mut Vec<WebUIFragment>,
    ) -> Result<()> {
        if !self.should_emit_text_content(content) {
            return Ok(());
        }

        let parsed_fragments = self
            .handlebars_parser
            .parse(content)
            .map_err(|err| self.enrich_text_diagnostic(err, source, text_offset, content))?;
        for fragment in parsed_fragments {
            if let Some(Fragment::Raw(raw)) = fragment.fragment.as_ref() {
                // Whitespace inside an emitted text run is part of the binding,
                // not inter-element formatting. Client text parts retain it too.
                self.add_raw_fragment(&raw.value);
            } else if let Some(Fragment::Signal(signal)) = fragment.fragment.as_ref() {
                if !is_valid_binding_path(&signal.value) {
                    return Err(self
                        .invalid_text_binding_error(source, (text_offset, content), signal)
                        .into());
                }
                if signal.raw && is_html_text_only_scope(self.boundary_parent_scope) {
                    self.add_fragment(
                        WebUIFragment::raw_text_signal(signal.value.as_str(), true),
                        fragments,
                    );
                } else {
                    self.add_fragment(fragment, fragments);
                }
            } else if let Some(Fragment::Message(message)) = fragment.fragment.as_ref() {
                self.validate_text_message(source, (text_offset, content), message)?;
                self.add_fragment(fragment, fragments);
            } else {
                self.add_fragment(fragment, fragments);
            }
        }
        Ok(())
    }

    #[inline]
    fn validate_text_message(
        &self,
        source: &str,
        location: (usize, &str),
        message: &webui_protocol::i18n::MessageUse,
    ) -> Result<()> {
        let disallowed_scope = self
            .boundary_parent_scope
            .filter(|scope| is_disallowed_message_text_scope(scope));
        if disallowed_scope.is_some()
            || self
                .plugin
                .as_ref()
                .is_some_and(|plugin| !plugin.supports_messages())
        {
            return Err(self
                .unsupported_message_text_error(source, location, message, disallowed_scope)
                .into());
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn enrich_text_diagnostic(
        &self,
        err: ParserError,
        source: &str,
        text_offset: usize,
        content: &str,
    ) -> ParserError {
        let ParserError::Template(mut diag) = err else {
            return err;
        };
        let offset = diag
            .snippet_text()
            .and_then(|snippet| content.find(snippet))
            .map_or(text_offset, |rel| text_offset + rel);
        if diag.component_name().is_none() && !self.current_fragment_id.is_empty() {
            diag = Box::new(diag.component(self.current_fragment_id.clone()));
        }
        if diag.position_line_column().is_none() {
            diag = Box::new(diag.at_offset(source, offset));
        }
        ParserError::Template(diag)
    }

    #[cold]
    #[inline(never)]
    fn unsupported_message_text_error(
        &self,
        source: &str,
        (text_offset, content): (usize, &str),
        message: &webui_protocol::i18n::MessageUse,
        disallowed_scope: Option<&str>,
    ) -> Diagnostic {
        let mut snippet = String::new();
        i18n::format_marker_for_quote(message, None, &mut snippet);
        let needle = format!("@{}", message.key);
        let offset = content
            .find(&needle)
            .map_or(text_offset, |rel| text_offset + rel);
        let diagnostic = if let Some(scope) = disallowed_scope {
            self.authoring_error(
                codes::UNSUPPORTED_MESSAGE_CONTEXT,
                format!("localized messages are not allowed inside {scope}"),
            )
            .help("use localized `{{@key}}` markers only in ordinary HTML text or allowed inert text attributes")
        } else {
            self.unsupported_message_plugin_error()
        };
        diagnostic.at_offset(source, offset).snippet(snippet)
    }

    #[cold]
    #[inline(never)]
    fn unsupported_message_plugin_error(&self) -> Diagnostic {
        self.authoring_error(
            codes::UNSUPPORTED_MESSAGE_PLUGIN,
            "the selected client plugin does not support localized `{{@key}}` messages",
        )
        .help("use the WebUI client plugin (or pure SSR without a legacy client plugin) for `{{@key}}` messages")
    }

    fn process_style_content(
        &mut self,
        css: &str,
        comments: &[crate::css_parser::CssComment],
        fragments: &mut Vec<WebUIFragment>,
    ) {
        let mut last_end = 0usize;

        for comment in comments {
            if comment.start_byte < last_end {
                if comment.end_byte > last_end {
                    last_end = comment.end_byte;
                }
                continue;
            }

            self.add_raw_fragment(&css[last_end..comment.start_byte]);
            let comment_text = &css[comment.start_byte..comment.end_byte];
            if let Some(fragment) = self.css_signal_comment_fragment(comment_text) {
                self.add_fragment(fragment, fragments);
            } else if comment.preserve {
                self.add_raw_fragment(comment_text);
            }
            last_end = comment.end_byte;
        }

        self.add_raw_fragment(&css[last_end..]);
    }

    fn process_minified_style_content(&mut self, css: &str, fragments: &mut Vec<WebUIFragment>) {
        let bytes = css.as_bytes();
        let mut index = 0usize;
        let mut last_end = 0usize;

        while index < bytes.len() {
            match bytes[index] {
                b'"' | b'\'' => {
                    index = css_scan::quoted_end(css, index);
                }
                b'\\' => {
                    index = css_scan::css_escape_end(bytes, index, bytes.len());
                }
                b'u' | b'U' => {
                    if let Some(url_end) = css_scan::unquoted_url_end(bytes, index) {
                        index = url_end;
                    } else {
                        index = css_scan::ident_end(bytes, index, bytes.len());
                    }
                }
                b'/' if bytes.get(index + 1) == Some(&b'*') => {
                    let end = css_scan::block_comment_end(css, index);
                    let comment_text = &css[index..end];
                    if let Some(fragment) = self.css_signal_comment_fragment(comment_text) {
                        self.add_raw_fragment(&css[last_end..index]);
                        self.add_fragment(fragment, fragments);
                        last_end = end;
                    }
                    index = end;
                }
                _ => {
                    index = css_scan::next_char_boundary(css, index);
                }
            }
        }

        self.add_raw_fragment(&css[last_end..]);
    }

    fn css_signal_comment_fragment(&self, comment: &str) -> Option<WebUIFragment> {
        let signal = comment_policy::parse_css_signal_comment(comment)?;
        Some(WebUIFragment::raw_text_signal(signal.path, signal.raw))
    }

    /// Check if an attribute value is a pure handlebars expression (e.g., "{{name}}" or
    /// "{{name}}" with quotes). Returns the inner expression (borrowed) if so.
    fn extract_single_handlebars(value: &str) -> Option<&str> {
        let trimmed = value.trim();
        if !trimmed.starts_with("{{") || trimmed.starts_with("{{{") {
            return None;
        }
        let end = i18n::binding_end(trimmed, 2)?;
        if end + 2 != trimmed.len() {
            return None;
        }
        let inner = trimmed[2..end].trim();
        if inner.is_empty() || (!inner.starts_with('@') && inner.contains("{{")) {
            return None;
        }
        Some(inner)
    }

    /// Check if an attribute value is an empty handlebars expression (e.g., `{{}}`).
    fn is_empty_handlebars(value: &str) -> bool {
        let trimmed = value.trim();
        trimmed
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            .is_some_and(|inner| !trimmed.starts_with("{{{") && inner.trim().is_empty())
    }

    #[inline]
    fn validate_attr_binding_path(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        path: &str,
    ) -> Result<()> {
        if is_valid_binding_path(path) {
            return Ok(());
        }
        Err(self.invalid_attr_binding_error(element, attr, path).into())
    }

    /// Check if an attribute value contains any handlebars expressions.
    fn contains_handlebars(value: &str) -> bool {
        value.contains("{{")
    }

    fn process_tag_attributes(
        &mut self,
        element: &Element<'_>,
        fragments: &mut Vec<WebUIFragment>,
        is_component: bool,
    ) -> Result<TagAttributesResult> {
        let mut first_dynamic_emitted = false;
        let mut result = TagAttributesResult {
            binding_count: 0,
            textarea_value: None,
        };
        for attr in element.attrs() {
            let attr_name = attr.name;
            let attr_value = attr.value;
            if attr_name == "virtual-sticky" {
                if self.virtual_for_depth == 0 {
                    return Err(virtual_repeat::invalid_virtual_sticky_error(
                        &self.current_fragment_id,
                    )
                    .into());
                }
                self.add_raw_fragment(" data-wv-sticky");
                continue;
            }
            if attr_name.starts_with('@') && attr_value.is_some_and(i18n::contains_message_marker) {
                return Err(self.unsupported_message_attr_error(element, &attr).into());
            }

            let is_property_binding = attr_name.starts_with(':')
                && attr_value
                    .and_then(Self::extract_single_handlebars)
                    .is_some();

            // `:property="{{expr}}"` is WebUI-owned syntax. Plugins may classify
            // FAST's single-brace `:property="{expr}"`, but cannot discard the
            // server-side scope transfer before parser-core processes it.
            if !is_property_binding {
                if let Some(ref mut p) = self.plugin {
                    match p.process_attribute(AttributeContext { name: attr_name }) {
                        AttributeAction::Keep => {}
                        AttributeAction::Skip => continue,
                        AttributeAction::SkipAndCountBinding => {
                            result.binding_count += 1;
                            continue;
                        }
                    }
                }
            }

            if let Some(bool_name) = attr_name.strip_prefix('?') {
                if let Some(condition) = self.parse_boolean_condition(element, &attr)? {
                    self.check_condition_operators(
                        &condition,
                        element,
                        attr.raw,
                        element.start + attr.raw_range.start,
                    );
                    let mut frag = WebUIFragment::attribute_boolean(bool_name, condition);
                    if is_component {
                        frag = Self::maybe_mark_attr_start(frag, &mut first_dynamic_emitted);
                    }
                    self.add_fragment(frag, fragments);
                    result.binding_count += 1;
                }
            } else if let Some(prop_name) = attr_name.strip_prefix(':') {
                let is_custom_element = is_component || element.name().contains('-');
                if !is_custom_element {
                    self.process_native_property_attribute(element, &attr, fragments, &mut result)?;
                    result.binding_count += 1;
                    continue;
                }
                if Self::is_blocked_complex_property(prop_name) {
                    return Err(ParserError::Parse(format!(
                        ":{prop_name} is not allowed as a complex attribute binding \
                         because it enables arbitrary HTML injection. \
                         Use {{{{{{expr}}}}}} (triple-brace) syntax for raw HTML."
                    )));
                }
                if let Some(val) = attr_value {
                    if i18n::contains_message_marker(val) {
                        return Err(self.unsupported_message_attr_error(element, &attr).into());
                    }
                    if let Some(signal_name) = Self::extract_single_handlebars(val) {
                        self.validate_attr_binding_path(element, &attr, signal_name)?;
                        if is_component {
                            let frag = Self::maybe_mark_attr_start(
                                WebUIFragment::attribute_complex(attr_name, signal_name),
                                &mut first_dynamic_emitted,
                            );
                            self.add_fragment(frag, fragments);
                        }
                        result.binding_count += 1;
                    }
                }
            } else if is_component && Self::is_skipped_attribute(attr_name) {
                if let Some(val) = attr_value {
                    if let Some(signal_name) =
                        Self::extract_single_handlebars(val).filter(|s| !s.starts_with('@'))
                    {
                        self.validate_attr_binding_path(element, &attr, signal_name)?;
                        let frag = WebUIFragment {
                            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                                WebUIFragmentAttribute {
                                    name: attr_name.to_string(),
                                    value: signal_name.to_string(),
                                    attr_skip: true,
                                    ..Default::default()
                                },
                            ))),
                        };
                        self.add_fragment(frag, fragments);
                        result.binding_count += 1;
                    } else if Self::contains_handlebars(val) {
                        let template_id = self.next_fragment_id("attr");
                        let parsed = self.parse_attribute_template(element, &attr, val)?;
                        self.fragment_records.insert(
                            template_id.clone(),
                            FragmentList {
                                fragments: parsed,
                                contains_boundary: false,
                            },
                        );
                        let frag = WebUIFragment {
                            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                                WebUIFragmentAttribute {
                                    name: attr_name.to_string(),
                                    template: template_id,
                                    attr_skip: true,
                                    ..Default::default()
                                },
                            ))),
                        };
                        self.add_fragment(frag, fragments);
                        result.binding_count += 1;
                    } else {
                        let frag = WebUIFragment {
                            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                                WebUIFragmentAttribute {
                                    name: attr_name.to_string(),
                                    value: html_escape::decode_html_entities(val).into_owned(),
                                    raw_value: true,
                                    attr_skip: true,
                                    ..Default::default()
                                },
                            ))),
                        };
                        self.add_fragment(frag, fragments);
                    }
                } else {
                    self.add_raw_fragment(" ");
                    self.add_raw_fragment(attr_name);
                }
            } else if let Some(val) = attr_value {
                if Self::contains_handlebars(val) {
                    if is_component {
                        if let Some(signal_name) =
                            Self::extract_single_handlebars(val).filter(|s| !s.starts_with('@'))
                        {
                            self.validate_attr_binding_path(element, &attr, signal_name)?;
                            let frag = Self::maybe_mark_attr_start(
                                WebUIFragment::attribute(attr_name, signal_name),
                                &mut first_dynamic_emitted,
                            );
                            self.add_fragment(frag, fragments);
                            result.binding_count += 1;
                        } else {
                            let template_id = self.next_fragment_id("attr");
                            let parsed = self.parse_attribute_template(element, &attr, val)?;
                            self.fragment_records.insert(
                                template_id.clone(),
                                FragmentList {
                                    fragments: parsed,
                                    contains_boundary: false,
                                },
                            );
                            let frag = Self::maybe_mark_attr_start(
                                WebUIFragment::attribute_template(attr_name, template_id),
                                &mut first_dynamic_emitted,
                            );
                            self.add_fragment(frag, fragments);
                            result.binding_count += 1;
                        }
                    } else {
                        self.process_dynamic_attribute(element, &attr, val, fragments)?;
                        result.binding_count += 1;
                    }
                } else if is_component {
                    let frag = Self::maybe_mark_attr_start(
                        WebUIFragment {
                            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                                WebUIFragmentAttribute {
                                    name: attr_name.to_string(),
                                    value: html_escape::decode_html_entities(val).into_owned(),
                                    raw_value: true,
                                    ..Default::default()
                                },
                            ))),
                        },
                        &mut first_dynamic_emitted,
                    );
                    self.add_fragment(frag, fragments);
                } else {
                    self.add_raw_fragment(" ");
                    self.add_raw_fragment(attr.raw);
                }
            } else if is_component {
                let fragment = Self::maybe_mark_attr_start(
                    WebUIFragment::attribute_boolean(attr_name, ConditionExpr::identifier("true")),
                    &mut first_dynamic_emitted,
                );
                self.add_fragment(fragment, fragments);
            } else {
                self.add_raw_fragment(" ");
                self.add_raw_fragment(attr_name);
            }
        }
        Ok(result)
    }

    #[inline(never)]
    fn process_native_property_attribute(
        &mut self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        fragments: &mut Vec<WebUIFragment>,
        result: &mut TagAttributesResult,
    ) -> Result<()> {
        let prop_name = attr.name.strip_prefix(':').unwrap_or(attr.name);
        let Some(spec) = native_property::resolve_native_property(element.name(), prop_name) else {
            return Err(self
                .unsupported_native_property_error(element, attr, prop_name)
                .into());
        };
        if element.name().eq_ignore_ascii_case("input") && spec.js_name == "value" {
            self.validate_native_input_value_type(element, attr)?;
        }
        if attr.value.is_some_and(i18n::contains_message_marker) {
            return Err(self.unsupported_message_attr_error(element, attr).into());
        }
        let Some(expr_str) = attr.value.and_then(Self::extract_single_handlebars) else {
            return Err(self
                .invalid_native_property_error(element, attr, prop_name)
                .into());
        };
        self.check_native_property_conflicts(element, attr, spec)?;
        let parsed_condition = if spec.kind == native_property::NativePropertyKind::Boolean {
            let cond = self.condition_parser.parse(expr_str).map_err(|err| {
                self.invalid_native_property_condition_error(element, attr, prop_name, &err)
            })?;
            self.check_condition_operators(
                &cond,
                element,
                attr.raw,
                element.start + attr.raw_range.start,
            );
            Some(cond)
        } else {
            self.validate_attr_binding_path(element, attr, expr_str)?;
            None
        };
        match spec.ssr {
            native_property::NativePropertySsr::Attribute(attr_name) => {
                self.add_fragment(WebUIFragment::attribute(attr_name, expr_str), fragments);
            }
            native_property::NativePropertySsr::BooleanAttribute(attr_name) => {
                if let Some(condition) = parsed_condition {
                    self.add_fragment(
                        WebUIFragment::attribute_boolean(attr_name, condition),
                        fragments,
                    );
                }
            }
            native_property::NativePropertySsr::TextareaContent => {
                if !element.inner().is_empty() {
                    return Err(self
                        .textarea_value_body_conflict_error(element, attr)
                        .into());
                }
                result.textarea_value = Some(expr_str.to_string());
            }
            native_property::NativePropertySsr::None => {}
        }
        Ok(())
    }

    fn validate_native_input_value_type(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
    ) -> Result<()> {
        for candidate in element.attrs() {
            if !candidate.name.eq_ignore_ascii_case("type") {
                continue;
            }
            let Some(value) = candidate.value else {
                continue;
            };
            if Self::contains_handlebars(value) {
                continue;
            }
            if html_escape::decode_html_entities(value)
                .trim()
                .eq_ignore_ascii_case("file")
            {
                return Err(self.file_input_value_error(element, attr).into());
            }
        }
        Ok(())
    }

    fn check_native_property_conflicts(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        spec: native_property::NativePropertySpec,
    ) -> Result<()> {
        for other in element.attrs() {
            if other.raw_range == attr.raw_range {
                continue;
            }
            if let Some(other_prop) = other.name.strip_prefix(':') {
                if native_property::resolve_native_property(element.name(), other_prop)
                    .is_some_and(|other_spec| other_spec.js_name == spec.js_name)
                {
                    return Err(self
                        .conflicting_native_property_error(element, attr, other.name)
                        .into());
                }
                continue;
            }
            let conflicts = match spec.ssr {
                native_property::NativePropertySsr::Attribute(html_name) => {
                    other.name.eq_ignore_ascii_case(html_name)
                }
                native_property::NativePropertySsr::BooleanAttribute(html_name) => {
                    other.name.eq_ignore_ascii_case(html_name)
                        || other
                            .name
                            .strip_prefix('?')
                            .is_some_and(|name| name.eq_ignore_ascii_case(html_name))
                }
                native_property::NativePropertySsr::TextareaContent
                | native_property::NativePropertySsr::None => false,
            };
            if conflicts {
                return Err(self
                    .conflicting_native_property_error(element, attr, other.name)
                    .into());
            }
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn unsupported_native_property_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        prop_name: &str,
    ) -> Diagnostic {
        let diag = self
            .authoring_error(
                codes::UNSUPPORTED_NATIVE_PROPERTY,
                format!(
                    ":{prop_name} property binding is not supported on <{}>",
                    element.name()
                ),
            )
            .at_offset(element.source(), attr.raw_range.start)
            .element(element.name())
            .snippet(attr.raw);
        if Self::is_blocked_complex_property(prop_name) {
            return diag.help(
                "HTML/script/prototype property bindings are blocked; use {{{expr}}} for trusted raw HTML or @event for event listeners",
            );
        }
        if element.name().eq_ignore_ascii_case("select")
            && (prop_name.eq_ignore_ascii_case("value")
                || prop_name.eq_ignore_ascii_case("selectedindex")
                || prop_name.eq_ignore_ascii_case("selected-index"))
        {
            return diag.help(
                "bind :selected=\"{{item == selected}}\" on each <option> instead so SSR and dynamic <for> option lists stay in sync",
            );
        }
        let help = match native_property::supported_properties_for_tag(element.name()) {
            Some(supported) => format!(
                "use {prop_name}=\"{{{{expr}}}}\" for an HTML attribute; supported property bindings on <{}> are {supported}",
                element.name()
            ),
            None => format!(
                "use {prop_name}=\"{{{{expr}}}}\" for an HTML attribute, or use :{prop_name} on a custom element"
            ),
        };
        diag.help(help)
    }

    #[cold]
    #[inline(never)]
    fn file_input_value_error(&self, element: &Element<'_>, attr: &html::Attr<'_>) -> Diagnostic {
        self.authoring_error(
            codes::UNSUPPORTED_NATIVE_PROPERTY,
            ":value property binding is not supported on <input type=\"file\">",
        )
        .at_offset(element.source(), attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(
            "browsers forbid assigning non-empty values to file inputs; use form.reset() to clear a file selection",
        )
    }

    #[cold]
    #[inline(never)]
    fn invalid_native_property_condition_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        prop_name: &str,
        err: &ParserError,
    ) -> Diagnostic {
        self.authoring_error(
            codes::INVALID_NATIVE_PROPERTY,
            format!("invalid condition expression in :{prop_name} binding"),
        )
        .at_offset(element.source(), attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(format!(
            "{err}; use a valid WebUI condition such as :{prop_name}=\"{{{{isActive}}}}\" or :{prop_name}=\"{{{{selected == item}}}}\""
        ))
    }

    #[cold]
    #[inline(never)]
    fn invalid_native_property_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        prop_name: &str,
    ) -> Diagnostic {
        self.authoring_error(
            codes::INVALID_NATIVE_PROPERTY,
            format!(":{prop_name} property binding requires a {{{{expr}}}} value"),
        )
        .at_offset(element.source(), attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(format!(
            "bind a state path or condition expression with double braces, e.g. :{prop_name}=\"{{{{value}}}}\""
        ))
    }

    #[cold]
    #[inline(never)]
    fn conflicting_native_property_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        other_attr: &str,
    ) -> Diagnostic {
        self.authoring_error(
            codes::CONFLICTING_NATIVE_PROPERTY,
            format!(
                "{} conflicts with {other_attr} on <{}>",
                attr.name,
                element.name()
            ),
        )
        .at_offset(element.source(), attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(format!(
            "keep either {} for the live DOM property or {other_attr} for the HTML attribute",
            attr.name
        ))
    }

    #[cold]
    #[inline(never)]
    fn textarea_value_body_conflict_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
    ) -> Diagnostic {
        self.authoring_error(
            codes::CONFLICTING_NATIVE_PROPERTY,
            ":value cannot be combined with <textarea> child content",
        )
        .at_offset(element.source(), attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help("leave <textarea :value=\"{{expr}}\"></textarea> empty, or bind <textarea>{{expr}}</textarea> as content")
    }

    #[cold]
    #[inline(never)]
    fn self_closing_textarea_value_error(&self, element: &Element<'_>) -> Diagnostic {
        self.authoring_error_at(
            codes::INVALID_NATIVE_PROPERTY,
            "<textarea> with :value must use an explicit closing tag",
            element,
        )
        .element(element.name())
        .snippet(element.opening())
        .help("write <textarea :value=\"{{expr}}\"></textarea> so SSR can emit its initial text content")
    }

    #[cold]
    #[inline(never)]
    fn self_closing_html_template_error(&self, element: &Element<'_>) -> Diagnostic {
        self.authoring_error_at(
            codes::UNCLOSED_HTML_TAG,
            "<template> cannot be self-closing in HTML",
            element,
        )
        .element(element.name())
        .snippet(element.opening())
        .help("use a paired <template></template> tag; HTML ignores `/` on non-void elements, so <template /> opens an unclosed inert template that swallows following markup")
    }

    fn parse_attribute_template(
        &mut self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        value: &str,
    ) -> Result<Vec<WebUIFragment>> {
        let mut fragments = self
            .handlebars_parser
            .parse(value)
            .map_err(|err| self.enrich_attr_diagnostic(err, element, attr))?;
        for fragment in &mut fragments {
            match &mut fragment.fragment {
                Some(web_ui_fragment::Fragment::Raw(raw)) => {
                    if let std::borrow::Cow::Owned(decoded) =
                        html_escape::decode_html_entities(&raw.value)
                    {
                        raw.value = decoded;
                    }
                }
                Some(web_ui_fragment::Fragment::Signal(sig)) => {
                    self.validate_attr_binding_path(element, attr, &sig.value)?;
                }
                Some(web_ui_fragment::Fragment::Message(_)) => {
                    if !i18n::allowed_attribute(attr.name) {
                        return Err(self.unsupported_message_attr_error(element, attr).into());
                    }
                    if self
                        .plugin
                        .as_ref()
                        .is_some_and(|plugin| !plugin.supports_messages())
                    {
                        return Err(self
                            .unsupported_message_plugin_attr_error(element, attr)
                            .into());
                    }
                }
                _ => {}
            }
        }
        Ok(fragments)
    }

    #[cold]
    #[inline(never)]
    fn enrich_attr_diagnostic(
        &self,
        err: ParserError,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
    ) -> ParserError {
        let ParserError::Template(mut diag) = err else {
            return err;
        };
        if diag.component_name().is_none() && !self.current_fragment_id.is_empty() {
            diag = Box::new(diag.component(self.current_fragment_id.clone()));
        }
        if diag.element_name().is_none() {
            diag = Box::new(diag.element(element.name()));
        }
        if diag.position_line_column().is_none() {
            diag = Box::new(diag.at_offset(element.source(), element.start + attr.raw_range.start));
        }
        diag = Box::new(diag.snippet(attr.raw));
        ParserError::Template(diag)
    }

    #[cold]
    #[inline(never)]
    fn unsupported_message_attr_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
    ) -> Diagnostic {
        self.authoring_error(
            codes::UNSUPPORTED_MESSAGE_CONTEXT,
            format!(
                "localized message is not allowed in `{}` attribute",
                attr.name
            ),
        )
        .at_offset(element.source(), element.start + attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(format!(
            "localized `{{{{@key}}}}` markers are only allowed in text content and {}",
            i18n::ALLOWED_ATTRIBUTES_HELP
        ))
    }

    #[cold]
    #[inline(never)]
    fn unsupported_message_plugin_attr_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
    ) -> Diagnostic {
        self.unsupported_message_plugin_error()
            .at_offset(element.source(), element.start + attr.raw_range.start)
            .element(element.name())
            .snippet(attr.raw)
    }

    #[cold]
    #[inline(never)]
    fn unsupported_message_style_error(
        &self,
        element: &Element<'_>,
        style_content: &str,
    ) -> Diagnostic {
        let rel = style_content.find("{{").unwrap_or(0);
        let offset = element.inner().start + rel;
        let tail = &style_content[rel..];
        self.authoring_error(
            codes::UNSUPPORTED_MESSAGE_CONTEXT,
            "localized messages are not allowed inside `<style>`",
        )
        .at_offset(element.source(), offset)
        .element(element.name())
        .snippet(i18n::bounded_snippet(tail, 120))
        .help("use localized `{{@key}}` markers only in ordinary HTML text or allowed inert text attributes")
    }

    #[cold]
    #[inline(never)]
    fn invalid_text_binding_error(
        &self,
        source: &str,
        (text_offset, content): (usize, &str),
        signal: &webui_protocol::WebUIFragmentSignal,
    ) -> Diagnostic {
        let expr = signal.value.as_str();
        let snippet = if signal.raw {
            format!("{{{{{{{expr}}}}}}}")
        } else {
            format!("{{{{{expr}}}}}")
        };
        let offset = content
            .find(&snippet)
            .or_else(|| content.find(expr))
            .map_or(text_offset, |rel| text_offset + rel);
        self.authoring_error(
            codes::INVALID_BINDING_EXPRESSION,
            "invalid binding expression",
        )
        .at_offset(source, offset)
        .snippet(snippet)
        .help(binding_expression_help(expr))
    }

    #[cold]
    #[inline(never)]
    fn invalid_attr_binding_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        expr: &str,
    ) -> Diagnostic {
        self.authoring_error(
            codes::INVALID_BINDING_EXPRESSION,
            format!("invalid binding expression in `{}` attribute", attr.name),
        )
        .at_offset(element.source(), element.start + attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(binding_expression_help(expr))
    }

    #[cold]
    #[inline(never)]
    fn invalid_boolean_condition_error(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        reason: &str,
    ) -> Diagnostic {
        let bool_name = attr.name.strip_prefix('?').unwrap_or(attr.name);
        self.authoring_error(
            codes::INVALID_BOOLEAN_CONDITION,
            format!("invalid condition expression in `{}` attribute", attr.name),
        )
        .at_offset(element.source(), element.start + attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(format!(
            "{reason}; use a valid WebUI condition like ?{bool_name}=\"{{{{isActive}}}}\" or ?{bool_name}=\"{{{{status == 'ready'}}}}\""
        ))
    }

    /// Set `attr_start = true` on the first non-skipped attribute fragment for
    /// a component element.
    fn maybe_mark_attr_start(
        mut frag: WebUIFragment,
        first_dynamic_emitted: &mut bool,
    ) -> WebUIFragment {
        if !*first_dynamic_emitted {
            if let Some(web_ui_fragment::Fragment::Attribute(ref mut a)) = frag.fragment {
                a.attr_start = true;
            }
            *first_dynamic_emitted = true;
        }
        frag
    }

    #[inline]
    fn check_condition_operators(
        &mut self,
        condition: &ConditionExpr,
        element: &Element<'_>,
        snippet: &str,
        offset: usize,
    ) {
        if matches!(
            condition.expr,
            Some(
                webui_protocol::condition_expr::Expr::Identifier(_)
                    | webui_protocol::condition_expr::Expr::Predicate(_)
            ) | None
        ) {
            return;
        }
        self.scan_compound_condition_operators(condition, element, snippet, offset);
    }

    fn scan_compound_condition_operators(
        &mut self,
        condition: &ConditionExpr,
        element: &Element<'_>,
        snippet: &str,
        offset: usize,
    ) {
        let mut inline: [Option<&ConditionExpr>; 8] = [None; 8];
        inline[0] = Some(condition);
        let mut inline_len = 1usize;
        let mut overflow: Vec<&ConditionExpr> = Vec::new();
        let mut count = 0usize;
        let mut last_op: Option<i32> = None;
        let mut has_mixed = false;

        loop {
            let next = if let Some(node) = overflow.pop() {
                Some(node)
            } else if inline_len > 0 {
                inline_len -= 1;
                inline[inline_len].take()
            } else {
                None
            };
            let Some(expr) = next else { break };
            match &expr.expr {
                Some(webui_protocol::condition_expr::Expr::Compound(c)) => {
                    count += 1;
                    if let Some(prev) = last_op {
                        if prev != c.op {
                            has_mixed = true;
                        }
                    } else {
                        last_op = Some(c.op);
                    }
                    for child in [c.right.as_deref(), c.left.as_deref()]
                        .into_iter()
                        .flatten()
                    {
                        if inline_len < inline.len() {
                            inline[inline_len] = Some(child);
                            inline_len += 1;
                        } else {
                            overflow.push(child);
                        }
                    }
                }
                Some(webui_protocol::condition_expr::Expr::Not(n)) => {
                    if let Some(inner) = n.condition.as_deref() {
                        if inline_len < inline.len() {
                            inline[inline_len] = Some(inner);
                            inline_len += 1;
                        } else {
                            overflow.push(inner);
                        }
                    }
                }
                _ => {}
            }
        }

        if has_mixed || count > 5 {
            self.push_condition_operator_warning(element, snippet, offset, (has_mixed, count));
        }
    }

    #[cold]
    #[inline(never)]
    fn push_condition_operator_warning(
        &mut self,
        element: &Element<'_>,
        snippet: &str,
        offset: usize,
        (has_mixed, op_count): (bool, usize),
    ) {
        let (title, help) = if has_mixed {
            (
                "condition mixes `&&` and `||` logical operators".to_owned(),
                "WebUI conditions do not support mixing `&&` and `||` or parentheses for grouping; split into nested `<if>` blocks or precompute a boolean in server state".to_owned(),
            )
        } else {
            (
                format!("condition has {op_count} logical operators (maximum 5)"),
                "split complex conditions into nested `<if>` blocks or precompute a boolean in server state".to_owned(),
            )
        };
        let mut diag = Diagnostic::warning(title)
            .code(codes::UNSUPPORTED_CONDITION_OPERATORS)
            .element(element.name())
            .snippet(snippet.to_owned())
            .help(help);
        if !self.current_fragment_id.is_empty() {
            diag = diag.component(self.current_fragment_id.clone());
        }
        if self.parsing_transformed_component {
            if let Some(comp) = self.component_registry.get(&self.current_fragment_id) {
                if let Some((authored_off, next_cursor)) = find_authored_condition_offset(
                    &comp.html_content,
                    element.name(),
                    snippet,
                    self.authored_condition_warning_offset,
                ) {
                    self.authored_condition_warning_offset = next_cursor;
                    diag = diag.at_offset(&comp.html_content, authored_off);
                }
            }
        } else {
            diag = diag.at_offset(element.source(), offset);
        }
        self.warnings.push(diag);
    }

    /// Process a boolean attribute (?prefix). Silently drops non-handlebars
    /// values (e.g. FAST single-brace or plain literals), and fails explicitly
    /// when a pure `{{...}}` expression is empty or malformed.
    fn parse_boolean_condition(
        &self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
    ) -> Result<Option<ConditionExpr>> {
        if let Some(val) = attr.value {
            if i18n::contains_message_marker(val) {
                return Err(self.unsupported_message_attr_error(element, attr).into());
            }
            if Self::is_empty_handlebars(val) {
                return Err(self
                    .invalid_boolean_condition_error(element, attr, "Empty condition string")
                    .into());
            }
            if let Some(expr_str) = Self::extract_single_handlebars(val) {
                return self
                    .condition_parser
                    .parse(expr_str)
                    .map(Some)
                    .map_err(|err| {
                        self.invalid_boolean_condition_error(element, attr, &err.to_string())
                            .into()
                    });
            }
        }

        Ok(None)
    }

    /// Process a dynamic attribute (regular name with handlebars in value).
    fn process_dynamic_attribute(
        &mut self,
        element: &Element<'_>,
        attr: &html::Attr<'_>,
        value: &str,
        fragments: &mut Vec<WebUIFragment>,
    ) -> Result<()> {
        if let Some(signal_name) =
            Self::extract_single_handlebars(value).filter(|s| !s.starts_with('@'))
        {
            self.validate_attr_binding_path(element, attr, signal_name)?;
            // Pure handlebars — simple attribute fragment
            self.add_fragment(WebUIFragment::attribute(attr.name, signal_name), fragments);
        } else {
            // Mixed static + dynamic, or whole-value `{{@...}}` message — decode
            // HTML entities on literal segments so `webui-handler` does not
            // double-escape them on render, and preserve `Fragment::Message`.
            let template_id = self.next_fragment_id("attr");
            let parsed = self.parse_attribute_template(element, attr, value)?;

            self.fragment_records.insert(
                template_id.clone(),
                FragmentList {
                    fragments: parsed,
                    contains_boundary: false,
                },
            );

            self.add_fragment(
                WebUIFragment::attribute_template(attr.name, template_id),
                fragments,
            );
        }
        Ok(())
    }

    fn process_style_element(
        &mut self,
        element: &Element<'_>,
        fragments: &mut Vec<WebUIFragment>,
    ) -> Result<()> {
        self.add_raw_fragment(element.opening());
        let inner = element.inner();
        let style_content = &element.source()[inner.start..inner.end];
        if i18n::contains_message_marker(style_content) {
            return Err(self
                .unsupported_message_style_error(element, style_content)
                .into());
        }
        let (defs, requirements, comments) = self
            .css_parser
            .extract_definitions_requirements_and_comments(
                style_content,
                self.options.legal_comments,
            )
            .map_err(|e| self.css_diagnostic(e))?;
        self.record_fragment_css_tokens(defs, requirements);
        if self.options.minify {
            let minified = minify_css(
                style_content,
                comment_policy::css_minify_options(self.options.legal_comments),
            );
            self.process_minified_style_content(&minified, fragments);
        } else {
            self.process_style_content(style_content, &comments, fragments);
        }
        if element.close_end() > element.content_end() {
            // Reconstruct the closing tag from the parsed name so the emitted
            // case mirrors the source (e.g. `<STYLE>` closes with `</STYLE>`),
            // matching how regular elements are closed via `ParseOp::EmitClose`.
            self.add_raw_fragment("</");
            self.add_raw_fragment(element.name());
            self.add_raw_fragment(">");
        }
        Ok(())
    }

    /// Process a `<route>` directive.
    ///
    /// Emits a `Fragment::Route` protocol fragment. The handler renders
    /// `<webui-route>` elements with server-side route matching — matched
    /// routes get `active` + component content, non-matched get `display:none`.
    fn process_route_directive(
        &mut self,
        element: &Element<'_>,
        fragments: &mut Vec<WebUIFragment>,
        depth: usize,
    ) -> Result<()> {
        if self.in_fallback {
            return Err(self.invalid_boundary_fallback_error(
                element,
                "<route> is not allowed inside <fallback>",
                "keep <fallback> to static HTML, {{bindings}}, <if>, and <for>; move <route> outside <fallback>",
            ));
        }
        self.flush_raw_buffer(fragments);
        self.validate_route_nesting_depth(element.source(), element.inner(), 1)?;
        let route_fragment =
            self.parse_route_as_fragment(element, &std::collections::HashSet::new(), depth, 0)?;
        fragments.push(WebUIFragment::route_from(route_fragment));
        Ok(())
    }

    fn parse_route_boundary_content(
        &mut self,
        route: &Element<'_>,
        depth: usize,
    ) -> Result<String> {
        let inner = route.inner();
        if !route.source()[inner.clone()].contains("<boundary") {
            return Ok(String::new());
        }
        let saved_buffer = std::mem::take(&mut self.raw_buffer);
        let previous_route_depth = self.route_depth;
        self.route_depth += 1;
        let mut content = Vec::new();
        let parse_result: Result<()> = (|| {
            for event in Walker::new_range(route.source(), inner.start, inner.end) {
                if let Event::Element(element) = event {
                    if element.name() == "boundary" {
                        self.parse_range(
                            element.source(),
                            element.start..element.close_end(),
                            &mut content,
                            depth + 1,
                        )?;
                    }
                }
            }
            self.flush_raw_buffer(&mut content);
            Ok(())
        })();
        self.route_depth = previous_route_depth;
        self.raw_buffer = saved_buffer;
        parse_result?;

        if content.is_empty() {
            return Ok(String::new());
        }
        let fragment_id = self.next_fragment_id("route-content");
        self.fragment_records.insert(
            fragment_id.clone(),
            FragmentList {
                fragments: content,
                contains_boundary: false,
            },
        );
        Ok(fragment_id)
    }

    /// Parse nested `<route>` children into route fragments.
    ///
    /// `depth` is the nesting level of the routes produced here (top-level
    /// `<route>` children are depth 1). Nested routes are validated against
    /// [`MAX_TEMPLATE_DEPTH`] so pathological route trees cannot exhaust the
    /// call stack via `parse_route_as_fragment` recursion.
    fn parse_child_routes(
        &mut self,
        source: &str,
        range: Range<usize>,
        ancestor_params: &std::collections::HashSet<String>,
        depth: usize,
    ) -> Result<Vec<WebUiFragmentRoute>> {
        if depth > MAX_TEMPLATE_DEPTH {
            return Err(self
                .html_error(
                    codes::EXCESSIVE_NESTING,
                    format!("route nesting exceeds the {MAX_TEMPLATE_DEPTH}-level limit"),
                    source,
                    range.start,
                )
                .help("flatten deeply nested <route> trees before building")
                .into());
        }

        let mut children = Vec::new();
        for event in Walker::new_range(source, range.start, range.end) {
            match event {
                Event::Element(element) => {
                    self.validate_closed_element(&element)?;
                    self.reject_boundary_or_hydrate_in_route(&element, true)?;
                    if element.name() == "route" {
                        children.push(self.parse_route_as_fragment(
                            &element,
                            ancestor_params,
                            depth,
                            depth,
                        )?);
                    } else if element.name().eq_ignore_ascii_case("style") {
                        self.validate_style_element(&element)?;
                    } else if !element.self_closing() && !element.is_void() {
                        self.validate_ignored_route_html(element.source(), element.inner(), depth)?;
                    }
                }
                Event::Text(text) => {
                    if text.contains('<') {
                        return Err(self
                            .authoring_error(
                                codes::MALFORMED_HTML_TAG,
                                "malformed HTML tag in <route>",
                            )
                            .help("close the tag with `>`, or escape a literal `<` as `&lt;`")
                            .into());
                    }
                }
                Event::Comment(comment_range) => {
                    self.validate_comment_range(source, comment_range)?;
                }
                Event::Declaration(declaration_range) => {
                    self.validate_declaration_range(source, declaration_range)?;
                }
                Event::ClosingTag(closing_range) => {
                    return Err(self.unexpected_closing_tag_error(source, closing_range));
                }
            }
        }

        Ok(children)
    }

    fn validate_route_nesting_depth(
        &self,
        source: &str,
        range: Range<usize>,
        depth: usize,
    ) -> Result<()> {
        let mut stack = vec![(range, depth)];
        while let Some((range, depth)) = stack.pop() {
            if depth > MAX_TEMPLATE_DEPTH {
                return Err(self
                    .html_error(
                        codes::EXCESSIVE_NESTING,
                        format!("route nesting exceeds the {MAX_TEMPLATE_DEPTH}-level limit"),
                        source,
                        range.start,
                    )
                    .help("flatten deeply nested <route> trees before building")
                    .into());
            }

            for event in Walker::new_range(source, range.start, range.end) {
                if let Event::Element(element) = event {
                    self.validate_closed_element(&element)?;
                    if element.name() == "route" && !element.self_closing() {
                        stack.push((element.inner(), depth + 1));
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_ignored_route_html(
        &mut self,
        source: &str,
        range: Range<usize>,
        depth: usize,
    ) -> Result<()> {
        let mut stack = vec![(range, depth)];
        while let Some((range, depth)) = stack.pop() {
            if depth > MAX_TEMPLATE_DEPTH {
                return Err(self
                    .html_error(
                        codes::EXCESSIVE_NESTING,
                        format!("template nesting exceeds the {MAX_TEMPLATE_DEPTH}-level limit"),
                        source,
                        range.start,
                    )
                    .help("split deeply nested markup into components, or reduce generated nesting")
                    .into());
            }

            for event in Walker::new_range(source, range.start, range.end) {
                match event {
                    Event::Element(element) => {
                        self.validate_closed_element(&element)?;
                        self.reject_boundary_or_hydrate_in_route(&element, false)?;
                        if element.name().eq_ignore_ascii_case("style") {
                            self.validate_style_element(&element)?;
                        } else if !element.self_closing() && !element.is_void() {
                            stack.push((element.inner(), depth + 1));
                        }
                    }
                    Event::Text(text) => {
                        if text.contains('<') {
                            return Err(self
                                .authoring_error(
                                    codes::MALFORMED_HTML_TAG,
                                    "malformed HTML tag in <route>",
                                )
                                .help("close the tag with `>`, or escape a literal `<` as `&lt;`")
                                .into());
                        }
                    }
                    Event::Comment(comment_range) => {
                        self.validate_comment_range(source, comment_range)?;
                    }
                    Event::Declaration(declaration_range) => {
                        self.validate_declaration_range(source, declaration_range)?;
                    }
                    Event::ClosingTag(closing_range) => {
                        return Err(self.unexpected_closing_tag_error(source, closing_range));
                    }
                }
            }
        }
        Ok(())
    }

    /// Reject `<webui-hydrate>` in route markup and boundaries that are not
    /// direct route children.
    ///
    /// `<route>` children are validated by a separate well-formedness walker
    /// ([`Self::parse_child_routes`]/[`Self::validate_ignored_route_html`]),
    /// not the main fragment dispatch in [`Self::parse_range`], so both
    /// reserved directives need an explicit check here to produce the same
    /// structured diagnostics as everywhere else instead of silently passing
    /// through as ignored HTML.
    fn reject_boundary_or_hydrate_in_route(
        &self,
        element: &Element<'_>,
        allow_boundary: bool,
    ) -> Result<()> {
        if element.name() == "boundary" && !allow_boundary {
            Err(self.route_boundary_placement_error(element))
        } else if element.name().eq_ignore_ascii_case("webui-hydrate") {
            Err(self.authored_webui_hydrate_error(element))
        } else {
            Ok(())
        }
    }

    fn validate_closed_element(&self, element: &Element<'_>) -> Result<()> {
        if !element.self_closing()
            && !element.is_void()
            && element.close_end() == element.content_end()
        {
            return Err(self
                .html_error(
                    codes::UNCLOSED_HTML_TAG,
                    format!("unclosed <{}> tag", element.name()),
                    element.source(),
                    element.start,
                )
                .help(format!(
                    "add the matching </{}> closing tag, or make the element self-closing",
                    element.name()
                ))
                .into());
        }
        Ok(())
    }

    fn validate_style_element(&mut self, element: &Element<'_>) -> Result<()> {
        let inner = element.inner();
        let style_content = &element.source()[inner.start..inner.end];
        self.css_parser
            .extract_definitions_requirements_and_comments(
                style_content,
                self.options.legal_comments,
            )
            .map_err(|e| self.css_diagnostic(e))?;
        Ok(())
    }

    fn validate_comment_range(&self, source: &str, range: Range<usize>) -> Result<()> {
        let start = range.start;
        if source[range].ends_with("-->") {
            return Ok(());
        }
        Err(self
            .html_error(
                codes::UNTERMINATED_HTML_COMMENT,
                "unterminated HTML comment in <route>",
                source,
                start,
            )
            .help("close the comment with `-->`")
            .into())
    }

    fn validate_declaration_range(&self, source: &str, range: Range<usize>) -> Result<()> {
        let start = range.start;
        if source[range].ends_with('>') {
            return Ok(());
        }
        Err(self
            .html_error(
                codes::UNTERMINATED_HTML_DECLARATION,
                "unterminated HTML declaration in <route>",
                source,
                start,
            )
            .help("close the declaration with `>`")
            .into())
    }

    fn unexpected_closing_tag_error(&self, source: &str, range: Range<usize>) -> ParserError {
        let start = range.start;
        let title = match html::parse_tag(&source[range]) {
            Some(tag) => format!("unexpected closing tag </{}> in <route>", tag.name),
            None => "unexpected closing tag in <route>".to_string(),
        };
        self.html_error(codes::UNEXPECTED_CLOSING_TAG, title, source, start)
            .help("remove it, or add the matching opening tag before it")
            .into()
    }

    fn route_attrs_from_element(element: &Element<'_>) -> route_parser::RouteAttributes {
        route_parser::RouteAttributes {
            path: element.attr("path").unwrap_or_default().to_string(),
            component: element.attr("component").unwrap_or_default().to_string(),
            exact: element.has_attr("exact"),
            query: element.attr("query").unwrap_or_default().to_string(),
            keep_alive: element.has_attr("keep-alive"),
            cache_tags: element
                .attr("cache-tags")
                .map(route_parser::parse_tag_list)
                .unwrap_or_default(),
            invalidates: element
                .attr("invalidates")
                .map(route_parser::parse_tag_list)
                .unwrap_or_default(),
            pending_component: element.attr("pending").unwrap_or_default().to_string(),
            error_component: element.attr("error").unwrap_or_default().to_string(),
        }
    }

    fn parse_route_as_fragment(
        &mut self,
        element: &Element<'_>,
        ancestor_params: &std::collections::HashSet<String>,
        html_depth: usize,
        route_depth: usize,
    ) -> Result<WebUiFragmentRoute> {
        let attrs = Self::route_attrs_from_element(element);
        let path = attrs.path.clone();
        let component = attrs.component.clone();

        route_parser::validate_attributes(&attrs)?;

        let own_params: std::collections::HashSet<String> =
            route_parser::extract_params(&path)?.into_iter().collect();
        let mut all_params = ancestor_params.clone();
        all_params.extend(own_params);
        if !attrs.cache_tags.is_empty() {
            route_parser::validate_tag_placeholders(
                &attrs.cache_tags,
                &all_params,
                "cache-tags",
                &path,
            )?;
        }
        if !attrs.invalidates.is_empty() {
            route_parser::validate_tag_placeholders(
                &attrs.invalidates,
                &all_params,
                "invalidates",
                &path,
            )?;
        }

        if !attrs.pending_component.is_empty() {
            self.ensure_route_component_parsed(&attrs.pending_component)?;
        }
        if !attrs.error_component.is_empty() {
            self.ensure_route_component_parsed(&attrs.error_component)?;
        }

        self.ensure_route_component_parsed(&component)?;
        let content_fragment_id = self.parse_route_boundary_content(element, html_depth)?;
        let children = self.parse_child_routes(
            element.source(),
            element.inner(),
            &all_params,
            route_depth + 1,
        )?;

        if self.shadow_template_depth > 0 {
            if !component.is_empty() {
                self.shadow_entered_records.insert(component.clone());
            }
            if !content_fragment_id.is_empty() {
                self.shadow_entered_records
                    .insert(content_fragment_id.clone());
            }
        }
        let mut route = route_parser::build_route_fragment(&attrs, component, children);
        route.content_fragment_id = content_fragment_id;
        route.streaming_style_source = self.current_style_source_eligible();
        Ok(route)
    }

    /// Ensure a route-referenced component is parsed and registered.
    fn ensure_route_component_parsed(&mut self, component: &str) -> Result<()> {
        if component.is_empty()
            || !self.component_registry.contains(component)
            || self.fragment_records.contains_key(component)
        {
            return Ok(());
        }

        let component_data = self
            .component_registry
            .get(component)
            .ok_or_else(|| {
                self.authoring_error(
                    codes::UNKNOWN_COMPONENT,
                    format!("unknown component <{component}>"),
                )
                .help(self.unknown_component_help(component))
            })?
            .clone();
        let artifact_html = self
            .component_registry
            .component_artifact_source(component)
            .map(str::to_string);
        let authored_html = self.component_registry.component_authored_source(component);

        let built = self.build_component_templates(ComponentTemplateInput {
            tag_name: component,
            html: &component_data.html_content,
            artifact_html: artifact_html.as_deref(),
            authored_html: authored_html.as_deref(),
            css_content: component_data.css_content.as_deref(),
            artifact_needed: self.plugin.is_some(),
        })?;

        if let Some(ref mut p) = self.plugin {
            let component_data = self
                .component_registry
                .get(component)
                .ok_or_else(|| {
                    ParserError::NotFound(format!(
                        "component <{component}> disappeared during CSS compilation"
                    ))
                })?
                .clone();
            p.component_built(built.plugin_context(&component_data))?;
        }

        self.emit_inlined_native_control_warnings(&built.inlined_tags);
        let saved_buffer = std::mem::take(&mut self.raw_buffer);
        self.parse_component_ssr(
            component,
            &built.ssr,
            built.inlined_host_offsets,
            built.inlined_style_sites,
        )?;
        self.raw_buffer = saved_buffer;

        Ok(())
    }

    /// Skipped attribute names for components.
    const SKIPPED_ATTRIBUTES: &[&str] = &["class", "style", "role"];
    /// Skipped attribute prefixes for components.
    const SKIPPED_ATTRIBUTE_PREFIXES: &[&str] = &["data-"];
    const ADOPTED_STYLESHEETS_ATTR: &str = "shadowrootadoptedstylesheets";

    fn is_skipped_attribute(name: &str) -> bool {
        Self::SKIPPED_ATTRIBUTES.contains(&name)
            || Self::SKIPPED_ATTRIBUTE_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
    }

    /// Properties that must never be set via `:attr` complex bindings.
    /// These enable XSS (HTML injection) or arbitrary code execution.
    fn is_blocked_complex_property(name: &str) -> bool {
        native_property::is_blocked_complex_property(name)
    }

    /// Build both SSR-facing and plugin-facing component template views.
    fn build_component_templates(
        &mut self,
        input: ComponentTemplateInput<'_>,
    ) -> Result<BuiltComponentTemplate> {
        let tag_name = input.tag_name;
        let synthesize_fast_shadow =
            input.artifact_html.is_some() && self.options.dom_strategy == DomStrategy::Shadow;
        let fast_html = synthesize_fast_shadow
            .then(|| Self::append_shadow_mode_if_missing(input.html.to_string()));
        let html = fast_html.as_deref().unwrap_or(input.html);
        let css_content = input.css_content;
        let dom_analysis = self.analyze_component_dom(tag_name, html, input.authored_html)?;
        let is_light = !dom_analysis.uses_shadow_dom;
        let mut inline_style_ranges = Vec::new();
        if is_light {
            let mut comment_ranges = Vec::new();
            Self::collect_html_comment_and_style_ranges(
                html,
                &mut comment_ranges,
                &mut inline_style_ranges,
            )?;
            if let Some(css) = css_content {
                css_light::validate_global_css(tag_name, css)?;
            }
            for (start, end) in &inline_style_ranges {
                css_light::validate_global_css(tag_name, &html[*start..*end])?;
            }
        }
        if self.component_registry.contains(tag_name) {
            self.component_registry
                .prepare_policy_css(tag_name, dom_analysis.uses_shadow_dom)?;
        }
        let css_content = self
            .component_registry
            .get(tag_name)
            .and_then(|component| component.css_content.as_deref())
            .or(css_content);
        let effective_css = self.effective_css_strategy(tag_name);
        let adopted_specifier = match effective_css {
            CssStrategy::Module if css_content.is_some() => Some(tag_name),
            _ => None,
        };
        // CSS resources are installed by the handler from the precomputed
        // tree-local closure. Keeping template serialization style-free avoids
        // duplicating Light descendants and lets repeated Shadow instances each
        // receive an exact, claimable resource set.
        //
        // The resolved delivery is reported to the plugin as build context; a
        // plugin whose client runtime builds its own roots from the captured
        // template decides for itself what to do with it. Light CSS is
        // Document/tree-owned and is installed by the precomputed closure.
        let style = if dom_analysis.uses_shadow_dom && self.plugin.is_some() {
            self.component_style_delivery(tag_name, css_content)
        } else {
            None
        };

        let runtime_attr_source = match dom_analysis.authored_shadow_root {
            Some((start, end)) => &html[start..end],
            None => html,
        };
        let artifact_source = if input.artifact_needed {
            input.artifact_html.or_else(|| {
                Self::template_has_stripped_runtime_attrs(runtime_attr_source).then_some(html)
            })
        } else {
            None
        };
        // A `w-render`/`w-hydrate` or root `@event` component authors its
        // root directives on a plain `<template>` wrapper. In Light DOM the
        // wrapper itself must be unwrapped so its contents render on the host.
        let policy_wrapper = parse_component_render_policy(tag_name, html)?.is_authored()
            || is_root_directive_template_wrapper(html);
        // Keep root runtime attributes only when the plugin processes them.
        let preserve_root_bindings = self.component_processing.process_root_template_attributes;
        // Keep CSS braces after client bindings when requested by the plugin.
        let styles_at_end = matches!(effective_css, CssStrategy::Style)
            && self.component_processing.inline_styles_after_content;
        let mut ssr = self.process_component_template_with_mode(
            html,
            ComponentStyleInjection {
                css_snippet: None,
                adopted_specifier,
            },
            dom_analysis,
            ComponentTemplateMode {
                preserve_runtime_attrs: preserve_root_bindings,
                policy_wrapper,
                styles_at_end,
            },
        )?;
        let mut artifact = match artifact_source {
            Some(source) => {
                let fast_artifact = synthesize_fast_shadow
                    .then(|| Self::append_shadow_mode_if_missing(source.to_string()));
                let source = fast_artifact.as_deref().unwrap_or(source);
                let artifact_dom_analysis = analyze_component_dom_with_diagnostic_source(
                    tag_name,
                    source,
                    self.options.dom_strategy,
                    input.authored_html,
                )?;
                Some(self.process_component_template_with_mode(
                    source,
                    ComponentStyleInjection {
                        css_snippet: None,
                        adopted_specifier,
                    },
                    artifact_dom_analysis,
                    ComponentTemplateMode {
                        // Client artifacts preserve runtime-only attributes
                        // (`@event`, `:bind`, `?cond`) for the plugin runtime.
                        preserve_runtime_attrs: true,
                        policy_wrapper,
                        styles_at_end,
                    },
                )?)
            }
            None => None,
        };
        let mut frag_host_offsets: Vec<usize> = Vec::new();
        let mut frag_style_sites: Vec<(usize, String)> = Vec::new();
        let mut frag_tags: Vec<String> = Vec::new();
        let caller_authored = input.authored_html.or(Some(html));
        if let Some(fp) = self.fragment_plan.as_ref().filter(|fp| !fp.is_empty()) {
            if let Some(exp) =
                fp.expand_caller(tag_name, &ssr, caller_authored, &self.condition_parser)?
            {
                ssr = exp.html;
                frag_host_offsets = exp.host_offsets;
                frag_style_sites = exp.style_sites;
                frag_tags = exp.inlined_tags;
            }
            if let Some(ref mut art) = artifact {
                if let Some(art_exp) =
                    fp.expand_caller(tag_name, art, caller_authored, &self.condition_parser)?
                {
                    *art = art_exp.html;
                }
            }
        }
        let parent_is_scripted = self
            .component_registry
            .get(tag_name)
            .is_some_and(|c| c.is_client_owned)
            || self.external_client_owned_tags.contains(tag_name);
        let (inlined_host_offsets, inlined_style_sites, mut inlined_tags) = if let Some(plan) =
            self.inline_plan.as_ref()
        {
            if let Some(expanded) = plan.expand_parent_template(
                tag_name,
                &ssr,
                parent_is_scripted,
                (&frag_host_offsets, &frag_style_sites),
            ) {
                ssr = expanded.html;
                if let Some(ref mut art) = artifact {
                    if let Some(art_expanded) =
                        plan.expand_parent_template(tag_name, art, parent_is_scripted, (&[], &[]))
                    {
                        *art = art_expanded.html;
                    }
                }
                (
                    expanded.inlined_host_offsets,
                    expanded.inlined_style_sites,
                    expanded.inlined_tags,
                )
            } else {
                (frag_host_offsets, frag_style_sites, Vec::new())
            }
        } else {
            (frag_host_offsets, frag_style_sites, Vec::new())
        };
        for ft in frag_tags {
            if !inlined_tags.contains(&ft) {
                inlined_tags.push(ft);
            }
        }
        Ok(BuiltComponentTemplate {
            ssr,
            artifact,
            uses_shadow_dom: dom_analysis.uses_shadow_dom,
            style,
            inlined_host_offsets,
            inlined_style_sites,
            inlined_tags,
        })
    }

    /// Resolve how a component's compiled CSS reaches the browser.
    ///
    /// Build-time only, once per component definition, and only when a plugin
    /// can observe it.
    fn component_style_delivery(
        &self,
        tag_name: &str,
        css_content: Option<&str>,
    ) -> Option<OwnedComponentStyle> {
        let css = css_content?;
        Some(match self.effective_css_strategy(tag_name) {
            CssStrategy::Link => OwnedComponentStyle::Link(
                self.options
                    .css_link_options
                    .resolve(tag_name, css)
                    .filename,
            ),
            CssStrategy::Style => OwnedComponentStyle::Inline(css.trim().to_string()),
            CssStrategy::Module => OwnedComponentStyle::Adopted(tag_name.to_string()),
        })
    }

    /// Process component template HTML for SSR output.
    ///
    /// An authored declarative Shadow DOM wrapper is the source of truth.
    ///
    /// - **Dev supplied `<template shadowrootmode="open">`:** preserved verbatim — including
    ///   `shadowrootmode`, `shadowrootadoptedstylesheets`, signal fragments,
    ///   and any other custom attributes. SSR strips runtime-only attributes
    ///   (`@event`, `:bind`, `?cond`) from the opening tag, since those are
    ///   protocol metadata and never appear in HTML output. Plugin-facing
    ///   artifacts preserve them. If a CSS snippet is supplied, it is injected
    ///   immediately inside the opening tag (before the dev's children) so
    ///   styles still apply. For `CssStrategy::Module`, the parser appends
    ///   `shadowrootadoptedstylesheets="<tag>"` when it is missing.
    ///
    /// - **Sole bare `<template>` root:** unwraps the wrapper and emits its
    ///   contents as explicit Light DOM.
    ///
    /// - **No authored root:** follows the configured fallback, generating an
    ///   open Shadow wrapper for `DomStrategy::Shadow` or emitting direct Light
    ///   DOM for `DomStrategy::Light`.
    ///
    /// Performance: zero recursion, zero regex. The dev-template path uses
    /// quote-aware scanners for opening-tag queries and pre-sizes the output
    /// buffer to avoid reallocation in the hot path.
    #[cfg(test)]
    fn process_component_template(
        &mut self,
        html: &str,
        css_snippet: Option<&str>,
        adopted_specifier: Option<&str>,
    ) -> Result<String> {
        let dom_analysis = analyze_component_dom("component", html, self.options.dom_strategy)?;
        self.process_component_template_with_mode(
            html,
            ComponentStyleInjection {
                css_snippet,
                adopted_specifier,
            },
            dom_analysis,
            ComponentTemplateMode {
                preserve_runtime_attrs: false,
                policy_wrapper: false,
                styles_at_end: false,
            },
        )
    }

    fn process_component_template_with_mode(
        &mut self,
        html: &str,
        style: ComponentStyleInjection<'_>,
        dom_analysis: ComponentDomAnalysis,
        mode: ComponentTemplateMode,
    ) -> Result<String> {
        let trimmed_end = html.trim_end();
        let (trimmed, content_start) = html::leading_content(trimmed_end);
        let snippet = style.css_snippet.unwrap_or_default();

        let processed = if let Some((root_start, root_end)) = dom_analysis.authored_shadow_root {
            let trim_start = content_start;
            let trim_end = html.trim_end().len();
            if root_start < trim_start || root_end > trim_end || root_start >= root_end {
                return Err(ParserError::Html(
                    "invalid declarative Shadow DOM source range".to_string(),
                ));
            }
            let root = &html[root_start..root_end];
            // Compiler-owned policy attributes are stripped from both views;
            // runtime attributes survive only in the captured client template.
            let base = self.strip_template_build_attrs(root, mode.preserve_runtime_attrs);
            let with_adopted = Self::append_adopted_attr_if_missing(base, style.adopted_specifier);
            let root =
                Self::inject_css_snippet_into_template(with_adopted, snippet, mode.styles_at_end);
            let mut result =
                String::with_capacity(trimmed.len() + root.len() - (root_end - root_start));
            result.push_str(&html[trim_start..root_start]);
            result.push_str(&root);
            result.push_str(&html[root_end..trim_end]);
            result
        } else if let Some((content_start, content_end)) = dom_analysis.authored_light_root {
            let base = html[content_start..content_end].to_string();
            if snippet.is_empty() {
                base
            } else {
                let mut result = String::with_capacity(snippet.len() + base.len());
                result.push_str(snippet);
                result.push_str(&base);
                result
            }
        } else if dom_analysis.uses_shadow_dom {
            if mode.policy_wrapper {
                let base = self.strip_template_build_attrs(trimmed, mode.preserve_runtime_attrs);
                let with_shadow = Self::append_shadow_mode_if_missing(base);
                let with_adopted =
                    Self::append_adopted_attr_if_missing(with_shadow, style.adopted_specifier);
                Self::inject_css_snippet_into_template(with_adopted, snippet, mode.styles_at_end)
            } else {
                let adopted = style.adopted_specifier.unwrap_or_default();
                let adopted_extra = if adopted.is_empty() {
                    0
                } else {
                    Self::adopted_attr_len(adopted)
                };
                let mut result =
                    String::with_capacity(45 + adopted_extra + snippet.len() + trimmed.len());
                result.push_str("<template shadowrootmode=\"open\"");
                if !adopted.is_empty() {
                    Self::push_adopted_attr(&mut result, adopted);
                }
                result.push('>');
                if mode.styles_at_end {
                    result.push_str(trimmed);
                    result.push_str(snippet);
                } else {
                    result.push_str(snippet);
                    result.push_str(trimmed);
                }
                result.push_str("</template>");
                result
            }
        } else {
            // A policy component authors its `w-render`/`w-hydrate` on a plain
            // `<template>` wrapper. The policy is applied to the host element
            // through generated CSS, so a Light template must drop the wrapper
            // or its contents would never render.
            let base = if mode.policy_wrapper {
                Self::unwrap_component_template(trimmed)
            } else {
                trimmed.to_string()
            };
            if snippet.is_empty() {
                base
            } else {
                let mut result = String::with_capacity(snippet.len() + base.len());
                result.push_str(snippet);
                result.push_str(&base);
                result
            }
        };

        self.strip_template_comments(processed)
    }

    fn inject_css_snippet_into_template(html: String, snippet: &str, at_end: bool) -> String {
        if snippet.is_empty() {
            return html;
        }

        // Trail the snippet after the template body (before the closing
        // `</template>`) so a client runtime that scans the body for `{`/`}`
        // bindings (FAST's declarative TemplateParser) never mistakes raw CSS
        // rule blocks for bindings. Styles apply regardless of shadow-root
        // position. Falls back to opening-tag injection when no closing tag is
        // present so styles are never silently dropped.
        if at_end {
            if let Some(close_start) = html.rfind("</template>") {
                let mut result = String::with_capacity(html.len() + snippet.len());
                result.push_str(&html[..close_start]);
                result.push_str(snippet);
                result.push_str(&html[close_start..]);
                return result;
            }
        }

        match html::find_tag_close(&html) {
            Some(open_end) => {
                let mut result = String::with_capacity(html.len() + snippet.len());
                result.push_str(&html[..=open_end]);
                result.push_str(snippet);
                result.push_str(&html[open_end + 1..]);
                result
            }
            // Malformed opening tag (no closing `>`): emit as-is rather than
            // panic. The downstream parser surfaces the error.
            None => html,
        }
    }

    fn append_adopted_attr_if_missing(html: String, adopted_specifier: Option<&str>) -> String {
        let Some(adopted) = adopted_specifier else {
            return html;
        };
        let Some(tag) = html::parse_tag(&html) else {
            return html;
        };
        if !tag.name.eq_ignore_ascii_case("template")
            || tag.closing
            || tag.attrs().any(|attr| {
                attr.name
                    .eq_ignore_ascii_case(Self::ADOPTED_STYLESHEETS_ATTR)
            })
        {
            return html;
        }

        let mut result = String::with_capacity(html.len() + Self::adopted_attr_len(adopted));
        result.push_str(&html[..tag.close]);
        Self::push_adopted_attr(&mut result, adopted);
        result.push_str(&html[tag.close..]);
        result
    }

    fn append_shadow_mode_if_missing(html: String) -> String {
        let Some(tag) = html::parse_tag(&html) else {
            return html;
        };
        if !tag.name.eq_ignore_ascii_case("template")
            || tag.closing
            || tag
                .attrs()
                .any(|attr| attr.name.eq_ignore_ascii_case("shadowrootmode"))
        {
            return html;
        }

        let mut result = String::with_capacity(html.len() + 22);
        result.push_str(&html[..tag.close]);
        result.push_str(" shadowrootmode=\"open\"");
        result.push_str(&html[tag.close..]);
        result
    }

    fn unwrap_component_template(html: &str) -> String {
        let (trimmed, offset) = html::leading_content(html);
        let Some(tag) = html::parse_tag(trimmed) else {
            return html.to_string();
        };
        let inner_start = tag.close + 1;
        if let Some((inner_end, _)) =
            html::find_matching_end_in_html(trimmed, tag.name, inner_start)
        {
            return html[offset + inner_start..offset + inner_end].to_string();
        }
        let inner_end = html.rfind("</template>").unwrap_or(html.len());
        let abs_start = offset + inner_start;
        if abs_start >= inner_end {
            return String::new();
        }
        html[abs_start..inner_end].to_string()
    }

    fn push_adopted_attr(out: &mut String, adopted: &str) {
        out.push(' ');
        out.push_str(Self::ADOPTED_STYLESHEETS_ATTR);
        out.push_str("=\"");
        out.push_str(adopted);
        out.push('"');
    }

    fn adopted_attr_len(adopted: &str) -> usize {
        4 + Self::ADOPTED_STYLESHEETS_ATTR.len() + adopted.len()
    }

    fn template_has_stripped_runtime_attrs(html: &str) -> bool {
        let (trimmed, _) = html::leading_content(html);
        let Some(tag) = html::parse_tag(trimmed) else {
            return false;
        };
        if !tag.name.eq_ignore_ascii_case("template") || tag.closing {
            return false;
        }
        tag.attrs().any(|attr| {
            attr.name.starts_with('@') || attr.name.starts_with(':') || attr.name.starts_with('?')
        })
    }

    fn strip_template_comments(&mut self, html: String) -> Result<String> {
        let mut ranges = Vec::new();
        let mut style_ranges = Vec::new();
        Self::collect_html_comment_and_style_ranges(&html, &mut ranges, &mut style_ranges)?;

        if self.options.minify {
            return self.strip_and_minify_template_styles(html, &ranges, &style_ranges);
        }

        for (style_start, style_end) in style_ranges {
            let css = &html[style_start..style_end];
            let (_defs, _requirements, comments) = self
                .css_parser
                .extract_definitions_requirements_and_comments(css, self.options.legal_comments)
                .map_err(|e| self.css_diagnostic(e))?;
            for comment in comments {
                let comment_text = &css[comment.start_byte..comment.end_byte];
                if comment.preserve || self.css_signal_comment_fragment(comment_text).is_some() {
                    continue;
                }
                ranges.push((
                    style_start + comment.start_byte,
                    style_start + comment.end_byte,
                ));
            }
        }

        if ranges.is_empty() {
            return Ok(html);
        }

        Ok(comment_policy::strip_ranges(&html, ranges.as_mut_slice()).into_owned())
    }

    fn strip_and_minify_template_styles(
        &mut self,
        html: String,
        comment_ranges: &[(usize, usize)],
        style_ranges: &[(usize, usize)],
    ) -> Result<String> {
        for &(style_start, style_end) in style_ranges {
            let css = &html[style_start..style_end];
            self.css_parser
                .extract_definitions_requirements_and_comments(css, self.options.legal_comments)
                .map_err(|e| self.css_diagnostic(e))?;
        }
        if comment_ranges.is_empty() && style_ranges.is_empty() {
            return Ok(html);
        }

        let minify_options = comment_policy::css_minify_options(self.options.legal_comments);
        let mut output = String::with_capacity(html.len());
        let mut cursor = 0usize;
        let mut c_idx = 0usize;
        let mut s_idx = 0usize;

        while c_idx < comment_ranges.len() || s_idx < style_ranges.len() {
            let take_comment = match (comment_ranges.get(c_idx), style_ranges.get(s_idx)) {
                (Some(&(cs, _)), Some(&(ss, _))) => cs <= ss,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };

            if take_comment {
                let (start, end) = comment_ranges[c_idx];
                c_idx += 1;
                if start >= cursor {
                    output.push_str(&html[cursor..start]);
                    cursor = end;
                } else if end > cursor {
                    cursor = end;
                }
            } else {
                let (start, end) = style_ranges[s_idx];
                s_idx += 1;
                if start >= cursor {
                    output.push_str(&html[cursor..start]);
                    minify_css_into(&html[start..end], minify_options, &mut output);
                    cursor = end;
                }
            }
        }

        output.push_str(&html[cursor..]);
        Ok(output)
    }

    /// Collect HTML comment ranges and `<style>` raw-text ranges in one scan.
    fn collect_html_comment_and_style_ranges(
        html: &str,
        comment_ranges: &mut Vec<(usize, usize)>,
        style_ranges: &mut Vec<(usize, usize)>,
    ) -> Result<()> {
        let mut index = 0usize;
        let mut namespaces = webui_protocol::html_scan::ForeignNamespaceStack::new();
        while index < html.len() {
            let remaining = &html[index..];
            if remaining.starts_with("<!--") {
                let Some(end) = html::find_comment_close(remaining) else {
                    return Err(Diagnostic::error("unterminated HTML comment")
                        .code(codes::UNTERMINATED_HTML_COMMENT)
                        .at_offset(html, index)
                        .help("close the comment with `-->`")
                        .into());
                };
                comment_ranges.push((index, index + end));
                index += end;
                continue;
            }

            if remaining.starts_with('<') {
                if let Some((style_start, style_end, close_end)) =
                    html::style_element_bounds(remaining)
                {
                    style_ranges.push((index + style_start, index + style_end));
                    index += close_end;
                    continue;
                }

                if let Some(tag) = html::parse_tag(remaining) {
                    let tag_end = index + tag.close + 1;
                    if tag.closing {
                        namespaces.exit_tag(tag.name);
                        index = tag_end;
                        continue;
                    }
                    let is_html = namespaces.is_html_context();
                    if !tag.self_closing && is_html && is_html_text_only_tag(tag.name) {
                        index = webui_protocol::html_scan::find_raw_text_close(
                            html.as_bytes(),
                            tag_end,
                            tag.name,
                        );
                        continue;
                    }
                    namespaces.enter_tag(tag.name, tag.raw_attrs(), tag.self_closing);
                    index = tag_end;
                    continue;
                }
            }

            let Some(ch) = remaining.chars().next() else {
                break;
            };
            index += ch.len_utf8();
        }
        Ok(())
    }

    /// Strip compiler-owned component policy attributes and, for the SSR view,
    /// runtime attributes starting with `@`, `:`, or `?` from the opening
    /// `<template>` tag.
    ///
    /// Uses the same quote-aware tag scanner as the main HTML pipeline.
    fn strip_template_build_attrs(&mut self, html: &str, preserve_runtime_attrs: bool) -> String {
        let Some(tag) = html::parse_tag(html) else {
            return html.to_string();
        };

        let mut removals: Vec<(usize, usize)> = Vec::new();
        for attr in tag.attrs() {
            let runtime_attr = attr.name.starts_with('@')
                || attr.name.starts_with(':')
                || attr.name.starts_with('?');
            let policy_attr = matches!(
                attr.name,
                COMPONENT_RENDER_ATTR | COMPONENT_HYDRATE_ATTR | COMPONENT_RESERVE_BLOCK_SIZE_ATTR
            );
            if policy_attr || (!preserve_runtime_attrs && runtime_attr) {
                let mut start = attr.raw_range.start;
                while start > 0 && html.as_bytes()[start - 1].is_ascii_whitespace() {
                    start -= 1;
                }
                removals.push((start, attr.raw_range.end));
            }
        }

        if removals.is_empty() {
            return html.to_string();
        }

        // Rebuild the string, skipping removed ranges
        let mut result = String::with_capacity(html.len());
        let mut pos = 0;
        for (start, end) in &removals {
            result.push_str(&html[pos..*start]);
            pos = *end;
        }
        result.push_str(&html[pos..]);
        result
    }
}

#[cold]
#[inline(never)]
fn find_authored_condition_offset(
    html: &str,
    elem_name: &str,
    snippet: &str,
    from_offset: usize,
) -> Option<(usize, usize)> {
    let mut stack = Vec::with_capacity(4);
    stack.push(0..html.len());
    while let Some(range) = stack.pop() {
        let mut children = Vec::new();
        for event in html::Walker::new_range(html, range.start, range.end) {
            let html::Event::Element(el) = event else {
                continue;
            };
            if el.close_end <= from_offset {
                continue;
            }
            if el.name().eq_ignore_ascii_case(elem_name) {
                if let Some(found) = match_element_condition_attr(&el, snippet, from_offset) {
                    return Some(found);
                }
            }
            if el.content_start < el.content_end {
                children.push(el.content_start..el.content_end);
            }
        }
        // Push children in reverse so document order is preserved on LIFO stack.
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn match_element_condition_attr(
    el: &Element<'_>,
    snippet: &str,
    from_offset: usize,
) -> Option<(usize, usize)> {
    let cond_val = snippet
        .strip_prefix("condition=\"")
        .and_then(|s| s.strip_suffix('"'));
    for attr in el.attrs() {
        let attr_start = el.start + attr.raw_range.start;
        if attr_start < from_offset {
            continue;
        }
        let is_if_cond = cond_val.is_some()
            && attr.name.eq_ignore_ascii_case("condition")
            && attr.value == cond_val;
        if attr.raw == snippet || is_if_cond {
            let diag_off = if is_if_cond { el.start } else { attr_start };
            return Some((diag_off, el.start + attr.raw_range.end));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use webui_test_utils::*;

    use super::*;

    #[derive(Default)]
    struct ContextArtifactPlugin {
        artifacts: Vec<crate::plugin::ComponentTemplateArtifact>,
    }

    impl ParserPlugin for ContextArtifactPlugin {
        fn component_built(&mut self, context: ComponentBuildContext<'_>) -> Result<()> {
            self.artifacts
                .push(crate::plugin::ComponentTemplateArtifact::template(
                    context.component.tag_name.clone(),
                    context.template.to_string(),
                    context.uses_shadow_dom,
                ));
            Ok(())
        }

        fn finish(self: Box<Self>) -> Result<ParserPluginArtifacts> {
            Ok(ParserPluginArtifacts::ComponentTemplates(self.artifacts))
        }
    }

    fn structural_matcher(value: &str) -> FragmentMatcher {
        signal_raw(&format!("{STRUCTURAL_SIGNAL_PREFIX}{value}"))
    }

    mod fast_parser;

    fn boundary_matcher(name: &str, declaration: u32) -> FragmentMatcher {
        webui_test_utils::boundary(name, declaration)
    }

    fn boundary_end_matcher(declaration: u32) -> FragmentMatcher {
        webui_test_utils::boundary_end(declaration)
    }

    #[test]
    fn unwrapped_component_uses_configured_dom_strategy() {
        assert!(
            analyze_component_dom("x-card", "<div>content</div>", DomStrategy::Shadow)
                .expect("valid component")
                .uses_shadow_dom
        );
        assert!(
            !analyze_component_dom("x-card", "<div>content</div>", DomStrategy::Light)
                .expect("valid component")
                .uses_shadow_dom
        );
    }

    #[test]
    fn bare_template_explicitly_selects_light_dom_over_shadow_fallback() {
        let analysis = analyze_component_dom(
            "x-card",
            "<template><div>content</div></template>",
            DomStrategy::Shadow,
        )
        .expect("valid explicit Light wrapper");
        assert!(!analysis.uses_shadow_dom);
        assert!(analysis.authored_light_root.is_some());

        let attributed = analyze_component_dom(
            "x-card",
            r#"<template data-purpose="content"><div>content</div></template>"#,
            DomStrategy::Shadow,
        )
        .expect("ordinary template remains valid");
        assert!(attributed.uses_shadow_dom);
        assert!(attributed.authored_light_root.is_none());
    }

    #[test]
    fn plugin_artifacts_preserve_resolved_shadow_mode() {
        let component_html = r#"<template shadowrootmode="open"><p>shadow</p></template>"#;
        {
            let mut parser = HtmlParser::with_plugin_options(
                Box::new(ContextArtifactPlugin::default()),
                CssStrategy::Style,
            );
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(
                    "x-card",
                    component_html,
                    None,
                    false,
                ))
                .expect("register component");
            parser
                .parse("index.html", "<x-card></x-card>")
                .expect("parse component");

            let ParserPluginArtifacts::ComponentTemplates(artifacts) =
                parser.take_plugin_artifacts().expect("consume artifacts")
            else {
                panic!("expected component artifacts");
            };
            assert!(artifacts[0].uses_shadow_dom);
        }
    }

    #[test]
    fn open_shadow_wrapper_marks_component_shadow() {
        let html =
            "<!-- lead --><template shadowrootmode='open'><slot></slot></template><!-- tail -->";
        assert!(
            analyze_component_dom("x-card", html, DomStrategy::Light)
                .expect("valid Shadow wrapper")
                .uses_shadow_dom
        );
    }

    #[test]
    fn closed_shadow_wrapper_is_rejected() {
        let error = analyze_component_dom(
            "x-card",
            "<template shadowrootmode=\"closed\"><p>content</p></template>",
            DomStrategy::Shadow,
        )
        .expect_err("closed mode must fail");
        assert!(matches!(
            error,
            ParserError::Template(ref diagnostic)
                if diagnostic.error_code() == Some(codes::INVALID_SHADOW_ROOT_MODE)
                    && diagnostic.component_name() == Some("x-card")
        ));
    }

    #[test]
    fn shadow_wrapper_must_be_the_only_top_level_element() {
        let error = analyze_component_dom(
            "x-card",
            "<template shadowrootmode=\"open\"><p>content</p></template><span>extra</span>",
            DomStrategy::Light,
        )
        .expect_err("multiple roots must fail");
        assert!(matches!(
            error,
            ParserError::Template(ref diagnostic)
                if diagnostic.error_code() == Some(codes::INVALID_SHADOW_ROOT_MODE)
        ));
    }

    #[test]
    fn shadowrootmode_rejects_invalid_value_and_placement() {
        for html in [
            "<template shadowrootmode=\"invalid\"><p>content</p></template>",
            "<template shadowrootmode=\" open \"><p>content</p></template>",
            "<template :shadowrootmode=\"{{mode}}\"><p>content</p></template>",
            "<template shadowrootmode=\"{{mode}}\"><p>content</p></template>",
            "<template shadowrootmode=\"open\" />",
            "<div><template shadowrootmode=\"open\"><p>content</p></template></div>",
            "<div shadowrootmode=\"open\">content</div>",
        ] {
            let error = analyze_component_dom("x-card", html, DomStrategy::Shadow)
                .expect_err("invalid shadowrootmode must fail");
            assert!(matches!(
                error,
                ParserError::Template(ref diagnostic)
                    if diagnostic.error_code() == Some(codes::INVALID_SHADOW_ROOT_MODE)
                        && diagnostic.component_name() == Some("x-card")
                        && diagnostic.help_text().is_some()
                        && diagnostic.snippet_text().is_some()
            ));
        }
    }

    #[test]
    fn shadowroot_options_preserve_static_ssr_and_emit_metadata() {
        let component_html = concat!(
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus "#,
            r#"shadowrootclonable shadowrootserializable "#,
            r#"shadowrootreferencetarget="inner-input" @click="{onHostClick()}">"#,
            r#"<input id="inner-input" type="text"></template>"#,
        );
        let mut parser = HtmlParser::with_plugin_options(
            Box::new(crate::plugin::webui::WebUIParserPlugin::new()),
            ParserOptions {
                dom_strategy: DomStrategy::Light,
                css_strategy: CssStrategy::Style,
                ..ParserOptions::default()
            },
        );
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "x-field",
                component_html,
                Some(":host { display: block; }"),
                true,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<x-field></x-field>")
            .expect("parse component");

        let ParserPluginArtifacts::ComponentTemplates(templates) =
            parser.take_plugin_artifacts().expect("consume artifacts")
        else {
            panic!("expected component templates");
        };
        let records = parser.into_fragment_records();

        let ssr_raw: String = records
            .get("x-field")
            .expect("x-field SSR record")
            .fragments
            .iter()
            .filter_map(|frag| match &frag.fragment {
                Some(web_ui_fragment::Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            ssr_raw.contains(
                r#"<template shadowrootmode="open" shadowrootdelegatesfocus shadowrootclonable shadowrootserializable shadowrootreferencetarget="inner-input">"#
            ),
            "SSR must preserve shadowroot options verbatim, got: {ssr_raw}"
        );
        assert!(
            !ssr_raw.contains("@click"),
            "SSR must still strip runtime event attrs: {ssr_raw}"
        );

        assert_eq!(templates.len(), 1);
        assert!(templates[0].uses_shadow_dom);
        assert!(
            templates[0].template_json.contains(
                r#","sd":{"mode":"open","delegatesFocus":true,"clonable":true,"serializable":true,"referenceTarget":"inner-input"}"#
            ),
            "shadow options must emit pre-compiled ShadowRootInit: {}",
            templates[0].template_json
        );
        assert!(
            templates[0]
                .template_json
                .contains(r#","re":[["click","onHostClick",[]]]"#),
            "root events must still emit alongside shadow options: {}",
            templates[0].template_json
        );
    }

    #[test]
    fn shadowroot_options_accept_valid_static_forms() {
        for html in [
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus=""><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus="shadowrootdelegatesfocus"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootclonable><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootclonable=""><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootclonable="shadowrootclonable"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootserializable><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootserializable=""><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootserializable="shadowrootserializable"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="inner-input"><input id="inner-input"></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="a&amp;b"><input id="a&amp;b"></template>"#,
            r#"<TEMPLATE SHADOWROOTMODE="OPEN" SHADOWROOTDELEGATESFOCUS SHADOWROOTCLONABLE SHADOWROOTSERIALIZABLE SHADOWROOTREFERENCETARGET="ctrl"><input id="ctrl"></TEMPLATE>"#,
        ] {
            let analysis = analyze_component_dom("x-field", html, DomStrategy::Shadow)
                .unwrap_or_else(|err| panic!("expected valid template `{html}`, got: {err}"));
            assert!(analysis.uses_shadow_dom);
            assert!(analysis.authored_shadow_root.is_some());
        }
    }

    #[test]
    fn shadowroot_options_reject_dynamic_invalid_duplicate_and_misplaced() {
        for html in [
            // Dynamic bindings on boolean shadow options
            r#"<template shadowrootmode="open" :shadowrootdelegatesfocus="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" ?shadowrootdelegatesfocus="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" :shadowrootclonable="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" ?shadowrootclonable="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootclonable="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" :shadowrootserializable="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" ?shadowrootserializable="{{flag}}"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootserializable="{{flag}}"><input></template>"#,
            // Dynamic bindings on shadowrootreferencetarget
            r#"<template shadowrootmode="open" :shadowrootreferencetarget="{{id}}"><input></template>"#,
            r#"<template shadowrootmode="open" ?shadowrootreferencetarget="{{id}}"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="{{id}}"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="prefix-{{id}}"><input></template>"#,
            // Invalid boolean values
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus="false"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus="true"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootclonable="false"><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootserializable="true"><input></template>"#,
            // Empty or whitespace shadowrootreferencetarget
            r#"<template shadowrootmode="open" shadowrootreferencetarget><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget=""><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="   "><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="a b"><input></template>"#,
            // Duplicate options
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus shadowrootdelegatesfocus><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootclonable shadowrootclonable><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootserializable shadowrootserializable><input></template>"#,
            r#"<template shadowrootmode="open" shadowrootreferencetarget="a" shadowrootreferencetarget="b"><input></template>"#,
            // Misplaced options (missing shadowrootmode, non-template, nested template)
            r#"<template shadowrootdelegatesfocus><input></template>"#,
            r#"<template shadowrootclonable><input></template>"#,
            r#"<template shadowrootserializable><input></template>"#,
            r#"<template shadowrootreferencetarget="inner"><input></template>"#,
            r#"<div shadowrootdelegatesfocus><input></div>"#,
            r#"<div shadowrootclonable><input></div>"#,
            r#"<div shadowrootserializable><input></div>"#,
            r#"<div shadowrootreferencetarget="inner"><input></div>"#,
            r#"<template shadowrootmode="open"><template shadowrootdelegatesfocus></template></template>"#,
            r#"<template shadowrootmode="open"><template shadowrootclonable></template></template>"#,
            r#"<template shadowrootmode="open"><template shadowrootserializable></template></template>"#,
            r#"<template shadowrootmode="open"><template shadowrootreferencetarget="inner"></template></template>"#,
        ] {
            let error = analyze_component_dom("x-field", html, DomStrategy::Shadow)
                .expect_err(&format!("invalid shadow option must fail: {html}"));
            assert!(
                matches!(
                    error,
                    ParserError::Template(ref diagnostic)
                        if diagnostic.error_code() == Some(codes::INVALID_SHADOW_ROOT_OPTION)
                            && diagnostic.component_name() == Some("x-field")
                            && diagnostic.help_text().is_some()
                            && diagnostic.snippet_text().is_some()
                ),
                "unexpected diagnostic for `{html}`: {error}"
            );
        }
    }

    #[test]
    fn light_component_slot_is_rejected() {
        let source = "<div><slot name=\"label\"></slot></div>";
        let error = analyze_component_dom("x-card", source, DomStrategy::Light)
            .expect_err("Light slot must fail");
        assert!(matches!(
            error,
            ParserError::Template(ref diagnostic)
                if diagnostic.error_code() == Some(codes::LIGHT_DOM_SLOT)
                    && diagnostic.help_text().is_some_and(|help| help.contains("shadowrootmode"))
        ));
        assert!(
            analyze_component_dom("x-card", source, DomStrategy::Shadow)
                .expect("implicit Shadow components support slots")
                .uses_shadow_dom
        );

        let explicit_light = "<template><slot name=\"label\"></slot></template>";
        let error = analyze_component_dom("x-card", explicit_light, DomStrategy::Shadow)
            .expect_err("bare template explicitly selects Light");
        assert!(matches!(
            error,
            ParserError::Template(ref diagnostic)
                if diagnostic.error_code() == Some(codes::LIGHT_DOM_SLOT)
        ));
    }

    #[test]
    fn webui_plugin_records_authored_shadow_wrapper() {
        let mut parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "x-card",
                "<!-- lead --><template shadowrootmode=\"open\" @click=\"{onClick()}\"><slot></slot></template><!-- tail -->",
                None,
                true,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<x-card>projected</x-card>")
            .expect("parse component");

        let ParserPluginArtifacts::ComponentTemplates(templates) =
            parser.take_plugin_artifacts().expect("plugin artifacts")
        else {
            panic!("expected component templates");
        };
        assert!(templates[0].uses_shadow_dom);
        assert!(templates[0].template_json.contains("\"sd\":1"));
        assert!(templates[0]
            .template_json
            .contains(r#""re":[["click","onClick",[]]]"#));
    }

    /// Records the build context so tests can assert what the parser reports
    /// without asserting how any particular plugin reacts to it.
    struct StyleContextPlugin {
        captured: std::rc::Rc<std::cell::RefCell<Vec<(bool, Option<String>, String)>>>,
    }

    impl crate::plugin::ParserPlugin for StyleContextPlugin {
        fn component_built(&mut self, context: ComponentBuildContext<'_>) -> Result<()> {
            self.captured.borrow_mut().push((
                context.uses_shadow_dom,
                context.style.map(|style| format!("{style:?}")),
                context.template.to_string(),
            ));
            Ok(())
        }
    }

    fn capture_style_context(
        strategy: CssStrategy,
        dom_strategy: DomStrategy,
        template: &str,
        css: Option<&str>,
    ) -> (bool, Option<String>, String) {
        let captured = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut parser = HtmlParser::with_plugin_options(
            Box::new(StyleContextPlugin {
                captured: std::rc::Rc::clone(&captured),
            }),
            ParserOptions {
                css_strategy: strategy,
                dom_strategy,
                ..ParserOptions::default()
            },
        );
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new("x-card", template, css, true))
            .expect("register component");
        parser
            .parse("index.html", "<x-card></x-card>")
            .expect("parse component");
        let captured = captured.borrow();
        captured.first().cloned().expect("component registered")
    }

    /// The parser reports the resolved delivery as data and injects nothing:
    /// a plugin that ignores `context.style` gets a style-free template even
    /// for an authored Shadow component.
    #[test]
    fn parser_reports_shadow_style_delivery_without_injecting_it() {
        for (strategy, expected) in [
            (CssStrategy::Link, "Link { href: \"x-card.css\" }"),
            (CssStrategy::Style, "Inline { css: \".card{color:red}\" }"),
            (CssStrategy::Module, "Adopted { specifier: \"x-card\" }"),
        ] {
            let (uses_shadow_dom, style, template) = capture_style_context(
                strategy,
                DomStrategy::Shadow,
                "<template shadowrootmode=\"open\" shadowrootadoptedstylesheets=\"x-card\"><div class=\"card\"></div></template>",
                Some(".card{color:red}"),
            );
            assert!(uses_shadow_dom, "{strategy:?} should be shadow");
            assert_eq!(style.as_deref(), Some(expected), "{strategy:?} delivery");
            assert!(
                !template.contains("<style>") && !template.contains("<link"),
                "{strategy:?} template must stay injection-free: {template}"
            );
        }
    }

    /// Light CSS belongs to the owning CSS tree, so there is nothing for a
    /// plugin to place inside a runtime-created root.
    #[test]
    fn parser_reports_no_style_delivery_for_light_components() {
        let (uses_shadow_dom, style, _) = capture_style_context(
            CssStrategy::Style,
            DomStrategy::Light,
            "<div class=\"card\"></div>",
            Some(".card{color:red}"),
        );
        assert!(!uses_shadow_dom);
        assert_eq!(style, None);
    }

    /// A component without CSS reports no delivery at all.
    #[test]
    fn parser_reports_no_style_delivery_without_css() {
        let (uses_shadow_dom, style, _) = capture_style_context(
            CssStrategy::Style,
            DomStrategy::Shadow,
            "<template shadowrootmode=\"open\"><div></div></template>",
            None,
        );
        assert!(uses_shadow_dom);
        assert_eq!(style, None);
    }

    #[test]
    fn test_plugin_display_names() {
        assert_eq!(Plugin::Fast.to_string(), "fast");
        assert_eq!(Plugin::FastV2.to_string(), "fast-v2");
        assert_eq!(Plugin::FastV3.to_string(), "fast-v3");
        assert_eq!(Plugin::WebUI.to_string(), "webui");
    }

    #[test]
    fn test_plugin_from_str_names() {
        assert_eq!("fast".parse::<Plugin>(), Ok(Plugin::Fast));
        assert_eq!("fast-v2".parse::<Plugin>(), Ok(Plugin::FastV2));
        assert_eq!("fast-v3".parse::<Plugin>(), Ok(Plugin::FastV3));
        assert_eq!("webui".parse::<Plugin>(), Ok(Plugin::WebUI));
    }

    #[test]
    fn test_plugin_from_str_unknown_mentions_supported_names() {
        let err = "legacy".parse::<Plugin>().unwrap_err();
        assert!(
            err.contains("fast-v3"),
            "error should mention fast-v3: {err}"
        );
        assert!(
            err.contains("fast-v2"),
            "error should mention fast-v2: {err}"
        );
        assert!(err.contains("fast"), "error should mention fast: {err}");
    }

    #[test]
    fn test_parse_raw_signal() {
        let mut parser = HtmlParser::new();
        let html = "Hello, {{{html_content}}}!";
        let result = parser.parse("test.html", html);

        assert!(result.is_ok());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [raw("Hello, "), signal_raw("html_content"), raw("!"),]
        );
    }

    #[test]
    fn test_parse_preserves_inline_spaces_around_entity_between_bindings() {
        let mut parser = HtmlParser::new();
        let html = "<nav>{{sectionName}} &gt; {{topicName}}</nav>";
        let result = parser.parse("test.html", html);

        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<nav>"),
                signal("sectionName"),
                raw(" &gt; "),
                signal("topicName"),
                raw("</nav>"),
            ]
        );
    }

    #[test]
    fn test_parse_preserves_whitespace_inside_bound_text_runs() -> Result<()> {
        let mut parser = HtmlParser::new();
        parser.parse(
            "test.html",
            "\n  <button>\n    {{title}}\n  </button>\n  <pre>  {{details}}\n  </pre>\n",
        )?;
        let records = parser.into_fragment_records();
        assert_stream!(
            records,
            "test.html",
            [
                raw("<button>\n    "),
                signal("title"),
                raw("\n  </button><pre>  "),
                signal("details"),
                raw("\n  </pre>"),
            ]
        );
        Ok(())
    }

    #[test]
    fn test_invalid_for_each_is_template_diagnostic() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "index.html",
                "<div>\n  <for each=\"person inpeople\"><p>x</p></for>\n</div>",
            )
            .expect_err("invalid for-each must error");
        assert!(matches!(err, ParserError::Template(_)));
        let msg = err.to_string();
        assert!(msg.contains("invalid <for> each expression"), "{msg}");
        assert!(msg.contains(r#"each="person inpeople""#), "{msg}");
        // The <for> sits on line 2, column 3 (after the two-space indent),
        // reported rustc-style as `--> index.html:2:3`.
        assert!(
            msg.contains("--> index.html:2:3"),
            "missing line:column — {msg}"
        );
        assert!(msg.contains("help:"), "{msg}");
    }

    #[test]
    fn test_invalid_if_condition_is_template_diagnostic() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse("index.html", r#"<if condition="a +"><p>x</p></if>"#)
            .expect_err("invalid condition must error");
        assert!(matches!(err, ParserError::Template(_)));
        let msg = err.to_string();
        assert!(msg.contains("invalid <if> condition expression"), "{msg}");
        assert!(
            msg.contains("--> index.html:1:1"),
            "missing line:column — {msg}"
        );
    }

    #[test]
    fn test_component_directive() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-component",
                "<div>My Component</div>",
                Some("div { color: blue; }"),
                true,
            ))
            .expect("Failed to register component");

        let result = parser.parse("test.html", "<my-component></my-component>");
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();

        assert_stream!(
            records,
            "test.html",
            [
                raw("<my-component"),
                structural_matcher("streaming_root:my-component"),
                raw(">"),
                component("my-component"),
                raw("</my-component>"),
            ]
        );

        // Component template stream should contain the component content with
        // no compiler-owned Light DOM markers.
        let comp = &records["my-component"].fragments;
        assert_eq!(comp.len(), 1);
        assert!(
            matches!(comp[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                !raw.value.contains("<template shadowrootmode")
                    && raw.value.contains("<div")
                    && raw.value.contains(">My Component</div>"))
        );
    }

    #[test]
    fn shadow_component_emits_style_hook_inside_declarative_root() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-component",
                r#"<template shadowrootmode="open"><div>My Component</div></template>"#,
                Some("div { color: blue; }"),
                true,
            ))
            .expect("register");

        parser
            .parse("test.html", "<my-component></my-component>")
            .expect("parse");
        let records = parser.into_fragment_records();
        assert_stream!(
            records,
            "my-component",
            [
                raw("<template shadowrootmode=\"open\">"),
                structural_matcher("shadow_styles:my-component"),
                raw("<div>My Component</div></template>"),
            ]
        );
        assert!(
            records["my-component"]
                .fragments
                .iter()
                .all(|fragment| !matches!(
                    fragment.fragment.as_ref(),
                    Some(Fragment::Raw(raw)) if raw.value.contains("color: blue")
                )),
            "component CSS is delivered by the handler closure"
        );
    }

    #[test]
    fn authored_shadow_attribute_name_is_ascii_case_insensitive_for_style_hook() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-component",
                r#"<template shadowRootMode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");

        parser
            .parse("test.html", "<my-component></my-component>")
            .expect("parse");
        let records = parser.into_fragment_records();
        assert_stream!(
            records,
            "my-component",
            [
                raw(r#"<template shadowRootMode="open">"#),
                structural_matcher("shadow_styles:my-component"),
                raw("<slot></slot></template>"),
            ]
        );
    }

    #[test]
    fn streaming_root_signal_emitted_before_component_opening_tag_closes() {
        // The compiler-owned streamed SSR root signal must sit between the
        // component's attribute run and the closing `>`, carrying the tag,
        // so the streaming handler can inject ` data-ws` inside the tag before
        // custom-element upgrade. Ordinary rendering ignores the signal.
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-widget",
                "<div>w</div>",
                None,
                true,
            ))
            .expect("register");

        let result = parser.parse("test.html", "<my-widget></my-widget>");
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();

        assert_stream!(
            records,
            "test.html",
            [
                raw("<my-widget"),
                structural_matcher("streaming_root:my-widget"),
                raw(">"),
                component("my-widget"),
                raw("</my-widget>"),
            ]
        );
    }

    #[test]
    fn streaming_root_signal_emitted_per_component_when_nested_and_repeated() {
        // Each distinct component host emits its own streaming_root signal,
        // including nested hosts and hosts repeated across sibling positions.
        use webui_protocol::web_ui_fragment::Fragment;
        let mut parser = HtmlParser::new();
        for name in ["outer-box", "inner-pill"] {
            parser
                .component_registry
                .register_component(ComponentRegistration::new(
                    name,
                    "<div>content</div>",
                    None,
                    true,
                ))
                .expect("register");
        }

        let result = parser.parse(
            "test.html",
            "<outer-box><inner-pill></inner-pill></outer-box><inner-pill></inner-pill>",
        );
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();
        let fragments = &records["test.html"].fragments;

        let signals: Vec<&str> = fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Signal(s)) if s.raw => Some(s.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            signals,
            [
                "}}}webui:streaming_root:outer-box",
                "}}}webui:streaming_root:inner-pill",
                "}}}webui:streaming_root:inner-pill",
            ]
        );

        // Every streaming_root signal is immediately followed by a `>` raw and
        // preceded by a raw ending in the host tag name (never a bare `<tag>`).
        for (i, frag) in fragments.iter().enumerate() {
            let Some(Fragment::Signal(s)) = frag.fragment.as_ref() else {
                continue;
            };
            if !s.raw || !s.value.starts_with("}}}webui:streaming_root:") {
                continue;
            }
            match fragments[i + 1].fragment.as_ref() {
                Some(Fragment::Raw(r)) => assert_eq!(r.value, ">"),
                other => panic!("expected raw(\">\") after signal, got {other:?}"),
            }
        }
    }

    #[test]
    fn unknown_component_typo_in_same_namespace_errors_with_suggestion() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "mp-button",
                "<button>b</button>",
                None,
                true,
            ))
            .expect("Failed to register component");

        // `<mp-buton>` is a same-namespace one-character typo of `mp-button`.
        let err = parser
            .parse("test.html", "<mp-buton></mp-buton>")
            .expect_err("a near-typo component tag should error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::UNKNOWN_COMPONENT));
        let help = diag
            .help_text()
            .expect("diagnostic should carry a help line");
        assert!(
            help.contains("did you mean <mp-button>?"),
            "expected a suggestion, got: {help}"
        );
    }

    #[test]
    fn external_custom_element_in_other_namespace_passes_through() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "mp-button",
                "<button>b</button>",
                None,
                true,
            ))
            .expect("Failed to register component");

        // `<md-button>` is a different namespace (md- vs mp-): a genuine
        // third-party custom element must pass through as raw HTML, not error.
        let result = parser.parse("test.html", "<md-button></md-button>");
        assert!(
            result.is_ok(),
            "external custom element should pass through, got: {:?}",
            result.err()
        );
    }

    #[test]
    fn for_missing_each_suggests_typoed_attribute() {
        let mut parser = HtmlParser::new();
        // `eahc` is a transposition of the required `each` attribute.
        let err = parser
            .parse("test.html", "<for eahc=\"todo in todos\"></for>")
            .expect_err("a <for> without `each` should error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::MISSING_FOR_EACH));
        let help = diag
            .help_text()
            .expect("diagnostic should carry a help line");
        assert!(
            help.contains("found `eahc`") && help.contains("did you mean"),
            "expected an attribute-typo suggestion, got: {help}"
        );
    }

    #[test]
    fn parent_diagnostic_owner_survives_nested_component_parse() {
        // Regression: a component parse recurses through `self.parse(child, …)`,
        // which used to leave `current_fragment_id` pointing at the child. A
        // later error in the PARENT template must still be attributed to the
        // parent (here `index.html`), not the nested component.
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>card</div>",
                None,
                true,
            ))
            .expect("register");

        // A registered component first, then a broken <for> in the same template.
        let html = r#"<my-card></my-card><for each="bad inval"></for>"#;
        let err = parser
            .parse("index.html", html)
            .expect_err("the malformed <for> should error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_FOR_EACH));
        assert_eq!(
            diag.component_name(),
            Some("index.html"),
            "parent diagnostic must be owned by index.html, not the nested component"
        );
    }

    #[test]
    fn test_component_directive_with_slots() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-component",
                "<div>My Component</div>",
                Some("div { color: blue; }"),
                true,
            ))
            .expect("Failed to register component");

        let result = parser.parse(
            "test.html",
            "Hello<my-component><p>World</p></my-component>",
        );
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();
        let fragments = &records["test.html"].fragments;

        // Entry: raw(Hello<my-component>) + component + raw(<p>World</p></my-component>)
        assert!(fragments.len() >= 3);
        // First fragment should contain "Hello" and "<my-component" (the opening
        // tag is split by the compiler-owned streaming_root signal before `>`).
        assert!(
            matches!(fragments[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("Hello") && raw.value.contains("<my-component"))
        );
        // Should have component fragment
        assert!(fragments.iter().any(|f| matches!(
            f.fragment.as_ref(),
            Some(Fragment::Component(c)) if c.fragment_id == "my-component"
        )));
        // Should end with closing tag
        let last = fragments.last().unwrap();
        assert!(
            matches!(last.fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("</my-component>"))
        );
    }

    #[test]
    fn test_shadow_dom_shell_fragment_graph_includes_child_components() {
        // Reproduces commerce app: mp-app has a shadow DOM template containing
        // child components (mp-navbar, mp-cart-panel, mp-footer) plus an <outlet>.
        // The parser must emit Fragment::Component entries for ALL child components
        // so the inventory walk finds them.
        let mut parser = HtmlParser::new();

        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "app-shell",
                r#"<template shadowrootmode="open">
                  <my-navbar></my-navbar>
                  <main><outlet /></main>
                  <cart-panel></cart-panel>
                  <my-footer></my-footer>
                </template>"#,
                Some(":host{display:flex}"),
                true,
            ))
            .expect("register app-shell");
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-navbar",
                "<nav>Nav</nav>",
                Some("nav{color:red}"),
                true,
            ))
            .expect("register my-navbar");
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "cart-panel",
                "<aside>Cart</aside>",
                Some("aside{color:green}"),
                true,
            ))
            .expect("register cart-panel");
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-footer",
                "<footer>Footer</footer>",
                Some("footer{color:blue}"),
                true,
            ))
            .expect("register my-footer");

        parser
            .parse("index.html", "<app-shell></app-shell>")
            .expect("parse index.html");
        let records = parser.into_fragment_records();

        // app-shell's fragment list must contain Component entries for all children
        let app_frags = &records["app-shell"].fragments;
        let component_ids: Vec<&str> = app_frags
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Component(c)) => Some(c.fragment_id.as_str()),
                _ => None,
            })
            .collect();

        assert!(
            component_ids.contains(&"my-navbar"),
            "app-shell fragments should contain my-navbar: {component_ids:?}"
        );
        assert!(
            component_ids.contains(&"cart-panel"),
            "app-shell fragments should contain cart-panel: {component_ids:?}"
        );
        assert!(
            component_ids.contains(&"my-footer"),
            "app-shell fragments should contain my-footer: {component_ids:?}"
        );
    }

    // ── Component template wrapping tests ────────────────────────────

    #[test]
    fn test_component_styled_no_double_wrap() {
        // Light DOM with a developer-supplied ordinary <template> wrapper
        // preserves the wrapper verbatim. CSS is delivered by the owning
        // closure rather than spliced into the template.
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template foo="bar"><div>content</div></template>"#,
                Some("div { color: red; }"),
                true,
            ))
            .expect("register");
        let result = parser.parse("index.html", "<custom-element>Hello</custom-element>");
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_stream!(
            records,
            "custom-element",
            [raw(r#"<template foo="bar"><div>content</div></template>"#),]
        );
    }

    #[test]
    fn test_component_strip_runtime_attrs() {
        // Runtime-only attributes (`@event`, `:bind`, `?cond`) are stripped
        // from the opening <template> tag, but the wrapper itself is
        // preserved. The declarative Shadow DOM attribute remains.
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open" @click={foo} :bar="baz" ?bool="true"><div>content</div></template>"#,
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse("index.html", "<custom-element>Hello</custom-element>");
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_stream!(
            records,
            "custom-element",
            [
                raw(r#"<template shadowrootmode="open">"#),
                structural_matcher("shadow_styles:custom-element"),
                raw("<div>content</div></template>"),
            ]
        );
    }

    #[test]
    fn test_component_strip_runtime_attrs_does_not_match_attr_value_text() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open" data-note="@click={foo}" @click={foo}><div>content</div></template>"#,
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse("index.html", "<custom-element>Hello</custom-element>");
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_stream!(
            records,
            "custom-element",
            [
                raw(r#"<template shadowrootmode="open" data-note="@click={foo}">"#),
                structural_matcher("shadow_styles:custom-element"),
                raw("<div>content</div></template>"),
            ]
        );
    }

    #[test]
    fn test_component_strip_runtime_attrs_handles_duplicate_runtime_attrs() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open" @click={foo} @click={bar}><div>content</div></template>"#,
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse("index.html", "<custom-element>Hello</custom-element>");
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_stream!(
            records,
            "custom-element",
            [
                raw(r#"<template shadowrootmode="open">"#),
                structural_matcher("shadow_styles:custom-element"),
                raw("<div>content</div></template>"),
            ]
        );
    }

    #[test]
    fn test_component_with_slots_and_attrs() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse(
            "index.html",
            r#"<custom-element appearance="subtle">Hello World</custom-element>"#,
        );
        assert!(result.is_ok());
        let records = parser.into_fragment_records();
        assert_fragments!(
            records["index.html"].fragments,
            [
                raw("<custom-element"),
                attr_raw_start("appearance", "subtle"),
                structural_matcher("streaming_root:custom-element"),
                raw(">"),
                component("custom-element"),
                raw("Hello World</custom-element>"),
            ]
        );
    }

    #[test]
    fn test_component_self_closing() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-widget",
                "<div>Widget Content</div>",
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse("index.html", r#"<custom-widget config="{{settings}}" />"#);
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_fragments!(
            records["index.html"].fragments,
            [
                raw("<custom-widget"),
                attr_start("config", "settings"),
                structural_matcher("streaming_root:custom-widget"),
                raw("/>"),
                component("custom-widget"),
            ]
        );
    }

    #[test]
    fn test_component_nested_self_closing_in_slot() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-icon",
                "<template shadowrootmode=\"open\"><svg><slot></slot></svg></template>",
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse(
            "index.html",
            r##"<custom-icon><use href="#icon-{{iconName}}" /></custom-icon>"##,
        );
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_fragments!(
            records["index.html"].fragments,
            [
                raw("<custom-icon"),
                structural_matcher("streaming_root:custom-icon"),
                raw(">"),
                component("custom-icon"),
                raw("<use"),
                attr_template("href", "attr-1"),
                raw("/></custom-icon>"),
            ]
        );

        assert_stream!(
            records,
            "custom-icon",
            [
                raw("<template shadowrootmode=\"open\">"),
                structural_matcher("shadow_styles:custom-icon"),
                raw("<svg><slot></slot></svg></template>"),
            ]
        );
    }

    #[test]
    fn test_component_leading_boolean_attr_start() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse(
            "index.html",
            r#"<custom-element ?disabled="{{isDisabled}}" title="Hello"></custom-element>"#,
        );
        assert!(result.is_ok());
        let records = parser.into_fragment_records();

        assert_fragments!(
            records["index.html"].fragments,
            [
                raw("<custom-element"),
                // First dynamic attr: boolean with attrStart
                bool_attr_start("disabled", "isDisabled"),
                // Static attr after dynamic: rawValue
                attr_raw("title", "Hello"),
                structural_matcher("streaming_root:custom-element"),
                raw(">"),
                component("custom-element"),
                raw("</custom-element>"),
            ]
        );
    }

    #[test]
    fn test_component_boolean_predicate_preserves_condition_tree() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse(
            "index.html",
            r#"<custom-element ?disabled="{{page == 'dashboard'}}"></custom-element>"#,
        );
        assert!(result.is_ok());

        let records = parser.into_fragment_records();
        let fragments = &records["index.html"].fragments;
        match fragments
            .get(1)
            .and_then(|fragment| fragment.fragment.as_ref())
        {
            Some(webui_protocol::web_ui_fragment::Fragment::Attribute(attr)) => {
                assert_eq!(attr.name, "disabled");
                assert!(attr.attr_start);
                match attr
                    .condition_tree
                    .as_ref()
                    .and_then(|condition| condition.expr.as_ref())
                {
                    Some(webui_protocol::condition_expr::Expr::Predicate(pred)) => {
                        assert_eq!(pred.left, "page");
                        assert_eq!(pred.operator, 3);
                        assert_eq!(pred.right, "'dashboard'");
                    }
                    other => panic!("expected predicate condition tree, got {:?}", other),
                }
            }
            other => panic!("expected attribute fragment, got {:?}", other),
        }
    }

    #[test]
    fn test_component_meta_link_tags() {
        let (fragments, _) = parse_and_get_fragments(
            r#"<head><meta charset="utf-8" /><link rel="stylesheet" href="{{cssFile}}" /></head>"#,
        );
        assert!(fragments.len() >= 7);
        assert!(
            matches!(fragments[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value == "<head>")
        );
        assert!(
            matches!(fragments[1].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("head_start"))
        );
        assert!(
            matches!(fragments[2].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("<meta charset=\"utf-8\"") && raw.value.contains("<link"))
        );
        assert!(
            matches!(fragments[3].fragment.as_ref(), Some(Fragment::Attribute(a)) if a.name == "href" && a.value == "cssFile")
        );
        assert!(
            matches!(fragments[4].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("/>"))
        );
        assert!(
            matches!(fragments[5].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("head_end"))
        );
        assert!(
            matches!(fragments[6].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("</head>"))
        );
    }

    #[test]
    fn test_complex_directives() {
        let mut parser = HtmlParser::new();
        let html = r#"<for each="category in categories">
            <div class="category">
                <h2>{{category.name}}</h2>
                <if condition="category.hasItems">
                    <ul>
                        <for each="item in category.items">
                            <li>{{item.title}}</li>
                        </for>
                    </ul>
                </if>
            </div>
        </for>"#;

        let result = parser.parse("test.html", html);

        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [for_loop("category", "categories", "for-1"),]
        );

        // Verify for fragments contains the category.name signal
        assert_stream!(
            fragment_records,
            "for-1",
            [
                raw("<div class=\"category\"><h2>"),
                signal("category.name"),
                raw("</h2>"),
                if_cond("if-1"),
                raw("</div>"),
            ]
        );

        // Verify nested if condition.
        assert_stream!(
            fragment_records,
            "if-1",
            [
                raw("<ul>"),
                for_loop("item", "category.items", "for-2"),
                raw("</ul>"),
            ]
        );

        // Verify nested for each.
        assert_stream!(
            fragment_records,
            "for-2",
            [raw("<li>"), signal("item.title"), raw("</li>"),]
        );
    }

    // ── Attribute fragment tests ─────────────────────────────────────────

    /// Helper to parse HTML and return the fragments for the entry stream.
    fn parse_and_get_fragments(html: &str) -> (Vec<WebUIFragment>, WebUIFragmentRecords) {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();
        let fragments = records
            .get("index.html")
            .expect("Failed to get index.html fragment")
            .fragments
            .clone();
        (fragments, records)
    }

    /// Helper to parse HTML with a pre-registered component.
    fn parse_with_component(tag: &str, html: &str) -> (Vec<WebUIFragment>, WebUIFragmentRecords) {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(tag, "<div></div>", None, true))
            .expect("register");
        let result = parser.parse("index.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();
        let fragments = records
            .get("index.html")
            .expect("Failed to get index.html fragment")
            .fragments
            .clone();
        (fragments, records)
    }

    #[test]
    fn test_attribute_handlebars_in_href() {
        // Port of: 'should process handlebars from attributes as signals'
        let (fragments, _) = parse_and_get_fragments(r#"<a href="{{url}}">{{name}}</a>"#);
        assert_fragments!(
            fragments,
            [
                raw("<a"),
                attr("href", "url"),
                raw(">"),
                signal("name"),
                raw("</a>"),
            ]
        );
    }

    #[test]
    fn test_attribute_boolean_with_handlebars() {
        // Port of: 'should process boolean attribute with handlebars expression'
        let (fragments, _) =
            parse_and_get_fragments("<button ?disabled={{isDisabled}}>Click</button>");
        assert_fragments!(
            fragments,
            [
                raw("<button"),
                bool_attr("disabled", "isDisabled"),
                raw(">Click</button>"),
            ]
        );
    }

    #[test]
    fn test_attribute_multiple_boolean() {
        // Port of: 'should process multiple boolean attributes'
        // <input ?checked={{isChecked}} ?disabled={{isDisabled}} />
        let (fragments, _) =
            parse_and_get_fragments("<input ?checked={{isChecked}} ?disabled={{isDisabled}} />");

        assert_fragments!(
            fragments,
            [
                raw("<input"),
                bool_attr("checked", "isChecked"),
                bool_attr("disabled", "isDisabled"),
                raw("/>"),
            ]
        );
    }

    #[test]
    fn test_attribute_boolean_sandwiched() {
        // Port of: 'should process a boolean attribute sandwiched between regular attributes'
        // <button version={{edition}} ?disabled="{{isDisabled}}" type="button">Hi</button>
        let (fragments, _) = parse_and_get_fragments(
            r#"<button version={{edition}} ?disabled="{{isDisabled}}" type="button">Hi</button>"#,
        );

        assert_fragments!(
            fragments,
            [
                raw("<button"),
                attr("version", "edition"),
                bool_attr("disabled", "isDisabled"),
                raw(" type=\"button\">Hi</button>"),
            ]
        );
    }

    #[test]
    fn test_attribute_boolean_dotted_path() {
        // Port of: 'should process boolean attribute with dotted path'
        // <div ?checked={{layout.isPinned}}>Content</div>
        let (fragments, _) =
            parse_and_get_fragments("<div ?checked={{layout.isPinned}}>Content</div>");

        assert_fragments!(
            fragments,
            [
                raw("<div"),
                bool_attr("checked", "layout.isPinned"),
                raw(">Content</div>"),
            ]
        );
    }

    #[test]
    fn test_attribute_multiple_colon_prefixed() {
        // Port of: 'should process multiple colon-prefixed complex attributes'
        // <my-component :prop1="{{val1}}" :prop2="{{val2}}"></my-component>
        let (fragments, _) = parse_with_component(
            "my-component",
            r#"<my-component :prop1="{{val1}}" :prop2="{{val2}}"></my-component>"#,
        );

        assert_fragments!(
            fragments,
            [
                raw("<my-component"),
                attr_complex_start(":prop1", "val1"),
                attr_complex(":prop2", "val2"),
                structural_matcher("streaming_root:my-component"),
                raw(">"),
                component("my-component"),
                raw("</my-component>"),
            ]
        );
    }

    #[test]
    fn test_blocked_complex_property_innerhtml() {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", r#"<div :innerHTML="{{content}}"></div>"#);
        assert!(
            result.is_err(),
            "Expected error for :innerHTML on native element"
        );
        let err = result.unwrap_err();
        let ParserError::Template(diag) = &err else {
            panic!("expected structured diagnostic, got: {err}");
        };
        assert_eq!(diag.error_code(), Some(codes::UNSUPPORTED_NATIVE_PROPERTY));
        assert!(err.to_string().contains("blocked"), "Error: {err}");
    }

    #[test]
    fn test_blocked_complex_on_native_element() {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", r#"<div :data="{{config}}"></div>"#);
        assert!(
            result.is_err(),
            "Expected error for :data on native element"
        );
        let err = result.unwrap_err();
        let ParserError::Template(diag) = &err else {
            panic!("expected structured diagnostic, got: {err}");
        };
        assert_eq!(diag.error_code(), Some(codes::UNSUPPORTED_NATIVE_PROPERTY));
        assert!(
            err.to_string().contains("not supported on <div>"),
            "Error: {err}"
        );
    }

    #[test]
    fn test_native_property_bindings_parse_and_emit_ssr_fragments() {
        let (fragments, _) = parse_and_get_fragments(concat!(
            r#"<input :value="{{name}}" :checked="{{done}}" :indeterminate="{{mixed}}" :read-only="{{locked}}" />"#,
            r#"<input type="file" :disabled="{{off}}" />"#,
            r#"<input type="{{kind}}" value="{{fallback}}" />"#,
            r#"<input type="{{kind}}" :value="{{dynamicText}}" />"#,
            r#"<input type="fi{{rest}}" :value="{{partialDynamic}}" />"#,
            r#"<input :value="{{reversed}}" type="{{kind}}" />"#,
            r#"<textarea :value="{{notes}}"></textarea>"#,
            r#"<select :multiple="{{multi}}"><option :selected="{{choice == 'a'}}">A</option></select>"#,
            r#"<md-checkbox :checked="{{externalChecked}}"></md-checkbox>"#,
        ));
        assert_fragments!(
            fragments,
            [
                raw("<input"),
                attr("value", "name"),
                bool_attr("checked", "done"),
                bool_attr("readonly", "locked"),
                raw("/><input type=\"file\""),
                bool_attr("disabled", "off"),
                raw("/><input"),
                attr("type", "kind"),
                attr("value", "fallback"),
                raw("/><input"),
                attr("type", "kind"),
                attr("value", "dynamicText"),
                raw("/><input"),
                attr_template("type", "attr-1"),
                attr("value", "partialDynamic"),
                raw("/><input"),
                attr("value", "reversed"),
                attr("type", "kind"),
                raw("/><textarea>\n"),
                signal("notes"),
                raw("</textarea><select"),
                bool_attr("multiple", "multi"),
                raw("><option"),
                bool_attr_predicate(
                    "selected",
                    "choice",
                    webui_protocol::ComparisonOperator::Equal as i32,
                    "'a'"
                ),
                raw(">A</option></select><md-checkbox></md-checkbox>"),
            ]
        );
    }

    #[test]
    fn test_native_property_diagnostics() {
        let cases: &[(&str, &str)] = &[
            (
                r#"<input :value="literal" />"#,
                codes::INVALID_NATIVE_PROPERTY,
            ),
            (r#"<input :checked />"#, codes::INVALID_NATIVE_PROPERTY),
            (
                r#"<input :checked="{{(a && b)}}" />"#,
                codes::INVALID_NATIVE_PROPERTY,
            ),
            (
                r#"<input :indeterminate="{{a + b}}" />"#,
                codes::INVALID_NATIVE_PROPERTY,
            ),
            (
                r#"<textarea :value="{{notes}}" />"#,
                codes::INVALID_NATIVE_PROPERTY,
            ),
            (
                r#"<textarea :value="{{notes}}">body</textarea>"#,
                codes::CONFLICTING_NATIVE_PROPERTY,
            ),
            (
                r#"<input value="{{a}}" :value="{{b}}" />"#,
                codes::CONFLICTING_NATIVE_PROPERTY,
            ),
            (
                r#"<input ?checked="{{a}}" :checked="{{b}}" />"#,
                codes::CONFLICTING_NATIVE_PROPERTY,
            ),
            (
                r#"<input :readOnly="{{a}}" :read-only="{{b}}" />"#,
                codes::CONFLICTING_NATIVE_PROPERTY,
            ),
            (
                r#"<input type="file" :value="{{path}}" />"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<input type="f&#105;le" :value="{{path}}" />"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<input type="&#x46;ILE" :value="{{path}}" />"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<input :value="{{path}}" type="f&#x69;le" />"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<select :value="{{choice}}"></select>"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<dialog :open="{{isOpen}}"></dialog>"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<progress :value="{{pct}}"></progress>"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<a :href="{{url}}">Link</a>"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
            (
                r#"<input :selected="{{flag}}" />"#,
                codes::UNSUPPORTED_NATIVE_PROPERTY,
            ),
        ];
        for &(template, expected_code) in cases {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", template)
                .expect_err(&format!("expected parse failure for {template}"));
            let ParserError::Template(diag) = err else {
                panic!("expected structured diagnostic for {template}, got: {err}");
            };
            assert_eq!(
                diag.error_code(),
                Some(expected_code),
                "wrong diagnostic code for {template}: {diag}"
            );
        }
    }

    #[test]
    fn test_blocked_complex_property_on_component() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-widget",
                "<div></div>",
                None,
                true,
            ))
            .expect("register");
        let result = parser.parse(
            "index.html",
            r#"<my-widget :innerHTML="{{html}}"></my-widget>"#,
        );
        assert!(
            result.is_err(),
            "Expected error for :innerHTML on component"
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("HTML injection"), "Error: {err}");
    }

    #[test]
    fn test_allowed_complex_property() {
        // :config on a component should still work
        let (fragments, _) = parse_with_component(
            "my-component",
            r#"<my-component :config="{{settings}}"></my-component>"#,
        );
        assert_fragments!(
            fragments,
            [
                raw("<my-component"),
                attr_complex_start(":config", "settings"),
                structural_matcher("streaming_root:my-component"),
                raw(">"),
                component("my-component"),
                raw("</my-component>"),
            ]
        );
    }

    #[test]
    fn test_attribute_mixed_normal_boolean_colon() {
        // Port of: 'should process mixed normal, boolean, and colon-prefixed attributes'
        // <my-component id="comp" :config="{{settings}}" ?enabled="{{isEnabled}}"></my-component>
        let (fragments, _) = parse_with_component(
            "my-component",
            r#"<my-component id="comp" :config="{{settings}}" ?enabled="{{isEnabled}}"></my-component>"#,
        );

        assert_fragments!(
            fragments,
            [
                raw("<my-component"),
                attr_raw_start("id", "comp"),
                attr_complex(":config", "settings"),
                bool_attr("enabled", "isEnabled"),
                structural_matcher("streaming_root:my-component"),
                raw(">"),
                component("my-component"),
                raw("</my-component>"),
            ]
        );
    }

    #[test]
    fn test_attribute_reject_boolean_without_handlebars() {
        // Port of: 'should reject boolean attribute without handlebars'
        // <button ?checked="name"></button>
        let (fragments, _) = parse_and_get_fragments(r#"<button ?checked="name"></button>"#);

        // Boolean attribute is silently dropped
        assert_fragments!(fragments, [raw("<button></button>"),]);
    }

    #[test]
    fn test_attribute_reject_boolean_with_partial_handlebars() {
        // Port of: 'should reject boolean attribute with partial handlebars'
        // <button ?checked="Hello {{name}}"></button>
        let (fragments, _) =
            parse_and_get_fragments(r#"<button ?checked="Hello {{name}}"></button>"#);

        // Boolean attribute is silently dropped
        assert_fragments!(fragments, [raw("<button></button>"),]);
    }

    #[test]
    fn test_attribute_reject_boolean_with_plain_value() {
        // Port of: 'should reject boolean attribute with plain value'
        // <button ?disabled="true">Click</button>
        let (fragments, _) = parse_and_get_fragments(r#"<button ?disabled="true">Click</button>"#);

        // Boolean attribute is silently dropped
        assert_fragments!(fragments, [raw("<button>Click</button>"),]);
    }

    #[test]
    fn test_attribute_boolean_predicate_equal() {
        // Boolean attribute with == predicate expression
        let (fragments, _) =
            parse_and_get_fragments(r#"<div ?data-active="{{page == 'dashboard'}}">X</div>"#);
        assert_fragments!(
            fragments,
            [
                raw("<div"),
                bool_attr_predicate("data-active", "page", 3, "'dashboard'"),
                raw(">X</div>"),
            ]
        );
    }

    #[test]
    fn test_bogus_binding_and_boolean_expressions_fail_explicitly() {
        let invalid_cases: &[(&str, &str)] = &[
            (
                r#"<div>{{a == b}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div>{{a ? 'yes' : 'no'}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div>{{!active}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (r#"<div>{{a + b}}</div>"#, codes::INVALID_BINDING_EXPRESSION),
            (r#"<div>{{fn()}}</div>"#, codes::INVALID_BINDING_EXPRESSION),
            (
                r#"<div>{{items[0]}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div>{{foo-bar}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (r#"<div>{{a..b}}</div>"#, codes::INVALID_BINDING_EXPRESSION),
            (r#"<div>{{a.}}</div>"#, codes::INVALID_BINDING_EXPRESSION),
            (r#"<div>{{.a}}</div>"#, codes::INVALID_BINDING_EXPRESSION),
            (
                r#"<div>{{{a + b}}}</div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div title="{{a ? 'x' : 'y'}}"></div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<div class="base {{a == b}}"></div>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<input :value="{{a + b}}" />"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<custom-card :data="{{a + b}}"></custom-card>"#,
                codes::INVALID_BINDING_EXPRESSION,
            ),
            (
                r#"<button ?disabled="{{a ? true : false}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a + b}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a === b}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a !== b}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a + b == 1}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a == b + 1}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{a == 'x' ? 'y' : 'z'}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{foo()}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{(a && b)}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
            (
                r#"<button ?disabled="{{}}">Go</button>"#,
                codes::INVALID_BOOLEAN_CONDITION,
            ),
        ];

        for (html, expected_code) in invalid_cases {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", html)
                .expect_err(&format!("expected `{html}` to fail explicitly"));
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic for `{html}`, got: {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(*expected_code),
                "unexpected diagnostic code for `{html}`: {diag}"
            );
            assert!(
                diag.help_text().is_some(),
                "expected actionable help for `{html}`: {diag}"
            );
            assert!(
                !diag.to_string().contains('\x1b'),
                "diagnostic must not contain ANSI escape codes: {diag}"
            );
        }

        // Registered component attributes (regular, mixed, skipped, complex) also fail explicitly.
        for html in [
            r#"<my-card title="{{a + b}}"></my-card>"#,
            r#"<my-card class="a {{a == b}}"></my-card>"#,
            r#"<my-card id="{{fn()}}"></my-card>"#,
            r#"<my-card :config="{{a ? b : c}}"></my-card>"#,
        ] {
            let mut parser = HtmlParser::new();
            parser
                .component_registry
                .register_component(ComponentRegistration::new(
                    "my-card",
                    "<div>{{title}}</div>",
                    None,
                    false,
                ))
                .expect("register component");
            let err = parser
                .parse("index.html", html)
                .expect_err(&format!("expected component call `{html}` to fail"));
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic for `{html}`, got: {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::INVALID_BINDING_EXPRESSION));
        }

        // Valid paths and conditions remain accepted.
        let valid_html = concat!(
            r#"<div data-base="{{$webui.assetBase}}" title="{{user.name}} {{items.0.title}}">"#,
            r#"{{items.length}}{{{rawHtml}}}"#,
            r#"<button ?disabled="{{!ready || count == 0}}" ?active="{{item.id == activeId}}">Go</button>"#,
            r#"</div>"#,
        );
        let mut parser = HtmlParser::new();
        parser
            .parse("index.html", valid_html)
            .expect("valid bindings and boolean conditions must parse");
    }

    #[test]
    fn test_attribute_boolean_predicate_greater_than() {
        // Boolean attribute with > predicate expression
        let (fragments, _) = parse_and_get_fragments(r#"<span ?hidden="{{num > 9}}">X</span>"#);
        assert_fragments!(
            fragments,
            [
                raw("<span"),
                bool_attr_predicate("hidden", "num", 1, "9"),
                raw(">X</span>"),
            ]
        );
    }

    #[test]
    fn test_attribute_boolean_predicate_not_equal() {
        // Boolean attribute with != predicate expression
        let (fragments, _) =
            parse_and_get_fragments(r#"<a ?data-active="{{status != 'inactive'}}">X</a>"#);
        assert_fragments!(
            fragments,
            [
                raw("<a"),
                bool_attr_predicate("data-active", "status", 4, "'inactive'"),
                raw(">X</a>"),
            ]
        );
    }

    #[test]
    fn test_attribute_boolean_negation() {
        // Boolean attribute with negated expression
        let (fragments, _) =
            parse_and_get_fragments(r#"<button ?disabled="{{!isReady}}">X</button>"#);
        assert_fragments!(
            fragments,
            [
                raw("<button"),
                bool_attr_not("disabled", "isReady"),
                raw(">X</button>"),
            ]
        );
    }

    #[test]
    fn test_attribute_mixed_static_dynamic() {
        // Port of: 'should process mixed attributes correctly'
        // <textarea value="hello {{world}}">Hi</textarea>
        let (fragments, records) =
            parse_and_get_fragments(r#"<textarea value="hello {{world}}">Hi</textarea>"#);

        assert_fragments!(
            fragments,
            [
                raw("<textarea"),
                attr_template("value", "attr-1"),
                raw(">Hi</textarea>"),
            ]
        );

        // Verify the template sub-stream
        assert_stream!(records, "attr-1", [raw("hello "), signal("world"),]);
    }

    // ── Body signal tests ─────────────────────────────────────────────

    // ── Empty for handling tests ──────────────────────────────────────

    #[test]
    fn test_empty_for_produces_nothing() {
        let (fragments, records) =
            parse_and_get_fragments(r#"<div><for each="item in items"></for></div>"#);
        assert_fragments!(fragments, [raw("<div></div>"),]);
        assert!(!records.contains_key("for-1"));
    }

    // ── Self-closing / void element tests ─────────────────────────────

    #[test]
    fn test_self_closing_svg_path() {
        let (fragments, _) =
            parse_and_get_fragments(r#"<svg width="19"><path d="foo" fill="currentcolor"/></svg>"#);
        assert_fragments!(
            fragments,
            [raw(
                r#"<svg width="19"><path d="foo" fill="currentcolor"/></svg>"#
            ),]
        );
    }

    #[test]
    fn test_html5_void_elements() {
        let (fragments, _) = parse_and_get_fragments(
            r#"<div><img src="test.jpg" alt="test"><br><hr><input type="text"></div>"#,
        );
        assert_fragments!(
            fragments,
            [raw(
                r#"<div><img src="test.jpg" alt="test"><br><hr><input type="text"></div>"#
            ),]
        );
    }

    #[test]
    fn test_self_closing_with_boolean_attributes() {
        let (fragments, _) = parse_and_get_fragments(
            r#"<input type="checkbox" ?checked="{{isSelected}}" ?disabled="{{isDisabled}}" />"#,
        );
        assert_fragments!(
            fragments,
            [
                raw("<input type=\"checkbox\""),
                bool_attr("checked", "isSelected"),
                bool_attr("disabled", "isDisabled"),
                raw("/>"),
            ]
        );
    }

    #[test]
    fn test_self_closing_with_mixed_content() {
        let (fragments, _) =
            parse_and_get_fragments(r#"<div>Text before<img src="{{url}}" />Text after</div>"#);
        assert_fragments!(
            fragments,
            [
                raw("<div>Text before<img"),
                attr("src", "url"),
                raw("/>Text after</div>"),
            ]
        );
    }

    #[test]
    fn test_self_closing_svg_elements() {
        let (fragments, _) = parse_and_get_fragments(
            r#"<svg><circle cx="{{x}}" cy="{{y}}" r="5" /><rect width="10" height="10" /></svg>"#,
        );
        assert_fragments!(
            fragments,
            [
                raw("<svg><circle"),
                attr("cx", "x"),
                attr("cy", "y"),
                raw(r#" r="5"/><rect width="10" height="10"/></svg>"#),
            ]
        );
    }

    #[test]
    fn test_self_closing_inside_for_loop() {
        let (fragments, records) = parse_and_get_fragments(
            r#"<for each="item in items"><img src="{{item.url}}" /></for>"#,
        );
        assert_fragments!(fragments, [for_loop("item", "items", "for-1"),]);
        assert_stream!(
            records,
            "for-1",
            [raw("<img"), attr("src", "item.url"), raw("/>"),]
        );
    }

    #[test]
    fn test_self_closing_whitespace_variations() {
        let (fragments, _) =
            parse_and_get_fragments(r#"<img src="test.jpg"/><input type="text" /><br/>"#);
        assert_fragments!(
            fragments,
            [raw(r#"<img src="test.jpg"/><input type="text"/><br/>"#),]
        );
    }

    #[test]
    fn test_deeply_nested_self_closing() {
        let (fragments, _) = parse_and_get_fragments(
            r#"<div><section><article><img src="deep.jpg" /><br /></article></section></div>"#,
        );
        assert_fragments!(
            fragments,
            [raw(
                r#"<div><section><article><img src="deep.jpg"/><br/></article></section></div>"#
            ),]
        );
    }

    #[test]
    fn test_self_closing_vs_empty_regular_tags() {
        let (fragments, _) =
            parse_and_get_fragments(r#"<div></div><img src="test.jpg" /><span></span>"#);
        assert_fragments!(
            fragments,
            [raw(r#"<div></div><img src="test.jpg"/><span></span>"#),]
        );
    }

    // ── Feature 1: Named <for> bodies ─────────────────────────────────

    #[test]
    fn test_for_custom_id_attribute() {
        let (fragments, records) = parse_and_get_fragments(
            r#"<for each="item in items" id="static"><span>Item</span></for>"#,
        );
        assert_fragments!(fragments, [for_loop("item", "items", "static-1"),]);
        assert_stream!(records, "static-1", [raw("<span>Item</span>"),]);
    }

    #[test]
    fn test_for_recursive_template() {
        let mut parser = HtmlParser::new();
        let html = r#"<for id="static" each="item in items"><div><span>{{item.name}}</span><for id="static" each="item in item.children" /></div></for>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();

        assert_fragments!(
            records["index.html"].fragments,
            [for_loop("item", "items", "static-1"),]
        );

        assert_stream!(
            records,
            "static-1",
            [
                raw("<div><span>"),
                signal("item.name"),
                raw("</span>"),
                for_loop("item", "item.children", "static-1"),
                raw("</div>"),
            ]
        );
    }

    #[test]
    fn each_accepts_only_direct_item_in_collection_syntax() {
        assert_eq!(
            parse_for_each("test-tree", "child in items").unwrap(),
            ("child", "items")
        );
        assert_eq!(
            parse_for_each("test-tree", " \tchild \n in \r child.children ").unwrap(),
            ("child", "child.children")
        );
    }

    #[test]
    fn braced_each_is_rejected_by_server_and_client_compilation() {
        use crate::plugin::webui::generate_compiled_template;

        for source in [
            r#"<for each="{{child in items}}"><span>{{child.name}}</span></for>"#,
            r#"<for id="tree" each="{{child in items}}"><span>{{child.name}}</span></for>"#,
            r#"<for id="tree" each="child in items"><for id="tree" each="{{child in child.children}}" /></for>"#,
            r#"<for id="tree" each="{{ child in items }}"><span>{{child.name}}</span></for>"#,
            r#"<for id="tree" each="{child in items}"><span>{{child.name}}</span></for>"#,
        ] {
            let server = HtmlParser::new().parse("test-tree", source).unwrap_err();
            let client = generate_compiled_template("test-tree", source).unwrap_err();
            let ParserError::Template(server) = server else {
                panic!("expected a server authoring diagnostic");
            };
            let ParserError::Template(client) = client else {
                panic!("expected a client authoring diagnostic");
            };
            assert_eq!(server.error_code(), client.error_code(), "{source}");
            assert!(matches!(
                server.error_code(),
                Some(codes::INVALID_FOR_EACH | codes::INVALID_FOR_IDENTIFIER)
            ));
            assert!(server.position_line_column().is_some());
            assert!(server.help_text().unwrap().contains("without braces"));
            assert!(client.help_text().unwrap().contains("without braces"));
        }
    }

    #[test]
    fn named_for_recursion_reuses_one_scoped_record() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "file-a.html",
                r#"<for id="tree-item" each="child in items"><li>{{child.name}}</li><for id="tree-item" each="child in child.children" /></for>"#,
            )
            .unwrap();
        let records = parser.into_fragment_records();
        assert_eq!(records.len(), 2);
        assert_stream!(
            records,
            "file-a.html",
            [for_loop("child", "items", "tree-item-1")]
        );
        assert_stream!(
            records,
            "tree-item-1",
            [
                raw("<li>"),
                signal("child.name"),
                raw("</li>"),
                for_loop("child", "child.children", "tree-item-1"),
            ]
        );
    }

    #[test]
    fn named_for_forward_references_and_empty_definitions() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "file-a.html",
                r#"<for id="loop" each="item in earlier" /><for id="loop" each="item in later"></for>"#,
            )
            .unwrap();
        let records = parser.into_fragment_records();
        assert_stream!(
            records,
            "file-a.html",
            [
                for_loop("item", "earlier", "loop-1"),
                for_loop("item", "later", "loop-1")
            ]
        );
        assert!(records["loop-1"].fragments.is_empty());
    }

    #[test]
    fn named_for_scope_survives_component_parsing_and_reparsing() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "other-tree",
                r#"<for id="loop" each="item in other"><b>{{item.label}}</b></for>"#,
                None,
                false,
            ))
            .unwrap();
        let source = r#"<for id="loop" each="item in items"><other-tree></other-tree><i>{{item.name}}</i><for id="loop" each="item in item.children" /></for>"#;
        parser.parse("file-a.html", source).unwrap();
        parser
            .parse(
                "file-b.html",
                r#"<for id="loop" each="item in items">B</for>"#,
            )
            .unwrap();
        parser.parse("file-a.html", source).unwrap();
        let records = parser.into_fragment_records();
        assert_stream!(
            records,
            "file-a.html",
            [for_loop("item", "items", "loop-1")]
        );
        assert_stream!(records, "other-tree", [for_loop("item", "other", "loop-2")]);
        assert_stream!(
            records,
            "file-b.html",
            [for_loop("item", "items", "loop-3")]
        );
        assert_stream!(records, "loop-3", [raw("B")]);
        assert!(records["loop-1"].fragments.iter().any(|fragment| {
            matches!(fragment.fragment.as_ref(), Some(Fragment::ForLoop(repeat)) if repeat.fragment_id == "loop-1")
        }));
    }

    #[test]
    fn named_for_reports_authoring_errors() {
        for (source, code) in [
            (r#"<for id each="x in xs" />"#, codes::INVALID_FOR_ID),
            (r#"<for id="" each="x in xs" />"#, codes::INVALID_FOR_ID),
            (
                r#"<for id="{{name}}" each="x in xs" />"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for id="tree" template="tree" each="x in xs" />"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for id="tree" id="tree" each="x in xs" />"#,
                codes::INVALID_FOR_ID,
            ),
            (r#"<for id="tree" each="x in xs" />"#, codes::UNKNOWN_FOR_ID),
            (
                r#"<for id="tree" each="x in xs">a</for><for id="tree" each="x in ys">b</for>"#,
                codes::DUPLICATE_FOR_ID,
            ),
            (
                r#"<for id="tree" each="x in xs"><for id="tree" each="y in x.children"><b>{{y.name}}</b></for></for>"#,
                codes::DUPLICATE_FOR_ID,
            ),
            (
                r#"<for id="tree" each="x in xs"><for id="tree" each="y in x.children" /></for>"#,
                codes::INCOMPATIBLE_FOR_ITEM,
            ),
        ] {
            let error = HtmlParser::new().parse("file-a.html", source).unwrap_err();
            let ParserError::Template(diagnostic) = error else {
                panic!("expected structured diagnostic for {source}");
            };
            assert_eq!(diagnostic.error_code(), Some(code), "{source}");
            assert!(!diagnostic.to_string().contains('\u{1b}'));
            assert!(diagnostic.to_string().contains("help:"));
            assert!(diagnostic.to_string().contains("file-a.html"));
            assert!(diagnostic.position_line_column().is_some(), "{source}");
        }
    }

    #[test]
    fn named_for_cannot_reference_a_definition_from_another_file() {
        let mut parser = HtmlParser::new();
        parser
            .parse("a.html", r#"<for id="tree" each="x in xs">a</for>"#)
            .unwrap();
        let error = parser
            .parse("b.html", r#"<for id="tree" each="x in xs" />"#)
            .unwrap_err();
        assert!(
            matches!(error, ParserError::Template(diag) if diag.error_code() == Some(codes::UNKNOWN_FOR_ID))
        );
    }

    #[test]
    fn named_for_does_not_overwrite_generated_fragments() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "a.html",
                r#"<for id="for" each="x in xs">named</for><for each="x in xs">ordinary</for>"#,
            )
            .unwrap();
        let records = parser.into_fragment_records();
        assert_stream!(records, "for-1", [raw("named")]);
        assert_stream!(records, "for-2", [raw("ordinary")]);
        let error = HtmlParser::new()
            .parse(
                "a.html",
                r#"<for each="x in xs">ordinary</for><for id="for" each="x in xs">named</for>"#,
            )
            .unwrap_err();
        assert!(
            matches!(error, ParserError::Template(diag) if diag.error_code() == Some(codes::INVALID_FOR_ID))
        );
    }

    #[test]
    fn named_for_css_analysis_terminates_without_losing_sibling_scopes() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        for (name, source, css) in [
            ("token-leaf", "<b>leaf</b>", "b { color: var(--accent); }"),
            (
                "defined-tree",
                r#"<for id="tree" each="x in xs"><token-leaf></token-leaf><for id="tree" each="x in x.children" /></for>"#,
                ":root { --accent: red; }",
            ),
            (
                "undefined-tree",
                r#"<for id="tree" each="x in xs"><token-leaf></token-leaf><for id="tree" each="x in x.children" /></for>"#,
                "",
            ),
        ] {
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(name, source, Some(css), false))
                .unwrap();
        }
        parser
            .parse(
                "index.html",
                "<defined-tree></defined-tree><undefined-tree></undefined-tree>",
            )
            .unwrap();
        let analysis = parser.token_analysis();
        assert_eq!(analysis.protocol_tokens, ["accent"]);
        assert_eq!(analysis.fallback_chains.len(), 1);
    }

    #[test]
    fn named_for_css_analysis_deduplicates_equivalent_diamond_paths() {
        use std::fmt::Write;

        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "token-leaf",
                "<b>leaf</b>",
                Some("b { color: var(--accent); }"),
                false,
            ))
            .unwrap();
        let mut source = String::with_capacity(12 * 150);
        for index in 0..12 {
            write!(source, r#"<for id="b{index}" each="item in items">"#).unwrap();
            if index < 11 {
                let next = index + 1;
                write!(source, r#"<for id="b{next}" each="item in item.children"/><for id="b{next}" each="item in item.children"/>"#).unwrap();
            } else {
                source.push_str("<token-leaf></token-leaf>");
            }
            source.push_str("</for>");
        }
        parser.parse("index.html", &source).unwrap();
        let analysis = parser.token_analysis();
        assert_eq!(analysis.protocol_tokens, ["accent"]);
        assert_eq!(analysis.fallback_chains.len(), 1);
    }

    #[test]
    fn named_for_css_analysis_preserves_distinct_same_size_definition_sets() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        for (name, source, css) in [
            (
                "token-leaf",
                "<b>leaf</b>",
                "b { color: var(--accent); background: var(--shade); }",
            ),
            (
                "shared-tree",
                r#"<for id="tree" each="x in xs"><token-leaf></token-leaf><for id="tree" each="x in x.children"/></for>"#,
                "",
            ),
            (
                "accent-tree",
                "<shared-tree></shared-tree>",
                ":root { --accent: red; }",
            ),
            (
                "shade-tree",
                "<shared-tree></shared-tree>",
                ":root { --shade: blue; }",
            ),
        ] {
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(name, source, Some(css), false))
                .unwrap();
        }
        parser
            .parse(
                "index.html",
                "<accent-tree></accent-tree><shade-tree></shade-tree>",
            )
            .unwrap();
        assert_eq!(parser.token_analysis().protocol_tokens, ["accent", "shade"]);
    }

    #[test]
    fn legacy_for_template_attribute_is_rejected() {
        for source in [
            r#"<for template="legacy" each="x in xs"><span>{{x.name}}</span></for>"#,
            r#"<for template="legacy" each="x in xs" />"#,
            r#"<for template each="x in xs"></for>"#,
            r#"<for template="" each="x in xs"></for>"#,
        ] {
            let error = HtmlParser::new().parse("index.html", source).unwrap_err();
            let ParserError::Template(diagnostic) = error else {
                panic!("expected an authoring diagnostic for {source}");
            };
            assert_eq!(diagnostic.error_code(), Some(codes::INVALID_FOR_ID));
            assert!(diagnostic
                .help_text()
                .unwrap()
                .contains("replace template with id"));
            assert!(diagnostic.position_line_column().is_some());
        }
    }

    #[test]
    fn named_for_recursion_still_rejects_reachable_boundaries() {
        let error = HtmlParser::new().parse("index.html", r#"<for id="tree" each="x in xs"><for id="tree" each="x in x.children" /><if condition="{{x.name}}"><boundary name="invalid"><b>body</b></boundary></if></for>"#).unwrap_err();
        assert!(
            matches!(error, ParserError::Template(diag) if diag.error_code() == Some(codes::BOUNDARY_IN_REPEAT))
        );
    }

    #[test]
    fn named_for_fast_components_reject_references_but_keep_plain_loops() {
        use crate::plugin::{
            fast_v2::FastV2ParserPlugin, fast_v3::FastV3ParserPlugin, ParserPlugin,
            ParserPluginArtifacts,
        };

        for fast_v2 in [true, false] {
            for references in [true, false] {
                let plugin: Box<dyn ParserPlugin> = if fast_v2 {
                    Box::new(FastV2ParserPlugin::new())
                } else {
                    Box::new(FastV3ParserPlugin::new())
                };
                let mut parser = HtmlParser::with_plugin(plugin);
                let body = if references {
                    r#"<for id="tree" each="item in items"><for id="tree" each="item in item.children" /></for>"#
                } else {
                    r#"<for id="tree" each="item in items"><if condition="{{item.name}}"><b>{{item.name}}</b></if></for>"#
                };
                parser
                    .component_registry_mut()
                    .register_component(ComponentRegistration::new("my-tree", body, None, true))
                    .unwrap();
                let result = parser.parse("index.html", "<my-tree></my-tree>");
                if references {
                    let error = result.unwrap_err();
                    assert!(
                        matches!(error, ParserError::Template(diag) if diag.error_code() == Some("fast-named-for-unsupported") && diag.position_line_column().is_some() && diag.help_text().is_some())
                    );
                } else {
                    result.unwrap();
                    let ParserPluginArtifacts::ComponentTemplates(templates) =
                        parser.take_plugin_artifacts().unwrap()
                    else {
                        panic!("FAST produces component templates");
                    };
                    assert!(templates[0]
                        .template
                        .contains(r#"<f-repeat value="{{item in items}}">"#));
                    assert!(templates[0]
                        .template
                        .contains(r#"<f-when value="{{item.name}}">"#));
                }
            }
        }
    }

    // ── Feature 2: <if> / <for> with multiple children ──────────────────

    #[test]
    fn test_if_multiple_children() {
        // Port of: 'should handle <if> with multiple children'
        let (fragments, records) =
            parse_and_get_fragments(r#"<if condition="valid"><p>hello</p><p>world</p></if>"#);
        assert_fragments!(fragments, [if_cond("if-1"),]);
        assert_stream!(records, "if-1", [raw("<p>hello</p><p>world</p>"),]);
    }

    #[test]
    fn if_condition_with_double_quoted_literal_round_trips_through_parser() {
        // The FAST converter emits a single-quoted `<if condition='…'>` when the
        // expression contains a double-quoted literal. The WebUI parser must
        // extract the full expression (no truncation at the embedded quote), so
        // SSR and client see the same predicate.
        let (fragments, _) =
            parse_and_get_fragments(r#"<if condition='status == "ready"'><span>ok</span></if>"#);
        let condition = fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(webui_protocol::web_ui_fragment::Fragment::IfCond(if_cond)) => {
                    if_cond.condition.as_ref()
                }
                _ => None,
            })
            .expect("if-condition fragment with a parsed condition");
        match condition.expr.as_ref() {
            Some(webui_protocol::condition_expr::Expr::Predicate(pred)) => {
                assert_eq!(pred.left, "status");
                assert_eq!(pred.right, "\"ready\"");
            }
            other => panic!("expected a predicate condition, got {other:?}"),
        }
    }

    #[test]
    fn test_for_multiple_children() {
        // Port of: 'should handle <for> with multiple children'
        let (fragments, records) =
            parse_and_get_fragments(r#"<for each="item in items"><p>hello</p><p>world</p></for>"#);
        assert_fragments!(fragments, [for_loop("item", "items", "for-1"),]);
        assert_stream!(records, "for-1", [raw("<p>hello</p><p>world</p>"),]);
    }

    #[test]
    fn test_for_plain_ssr_rejects_duplicate_for_and_child_key() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "index.html",
                r#"<for each="item in items" key="{{item.id}}"><li key="{{item.id}}">{{item.name}}</li></for>"#,
            )
            .expect_err("duplicate key on <for> and first child must fail in plain-SSR mode");
        let ParserError::Template(diag) = err else {
            panic!("expected template diagnostic, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(diagnostic::codes::INVALID_FOR_KEY));
        assert!(
            diag.to_string().contains("duplicate repeat key"),
            "expected duplicate repeat key diagnostic, got: {diag}"
        );

        // Duplicate key on a later `<if>` branch must also fail in plain-SSR mode.
        let mut branch_parser = HtmlParser::new();
        let branch_err = branch_parser
            .parse(
                "index.html",
                r#"<for each="item in items" key="{{item.id}}"><if condition="item.primary"><span>{{item.name}}</span></if><if condition="!item.primary"><span key="{{item.id}}">{{item.name}}</span></if></for>"#,
            )
            .expect_err("duplicate key on a later <if> branch must fail in plain-SSR mode");
        let ParserError::Template(branch_diag) = branch_err else {
            panic!("expected template diagnostic, got {branch_err:?}");
        };
        assert_eq!(
            branch_diag.error_code(),
            Some(diagnostic::codes::INVALID_FOR_KEY)
        );
        assert!(
            branch_diag.to_string().contains("duplicate repeat key"),
            "expected duplicate repeat key diagnostic, got: {branch_diag}"
        );

        // Nested <for key="{{child.id}}"> inside outer <for key="{{item.id}}"> (including under <if>) remains valid.
        let mut ok_parser = HtmlParser::new();
        ok_parser
            .parse(
                "index.html",
                r#"<for each="item in items" key="{{item.id}}"><if condition="item.children"><for each="child in item.children" key="{{child.id}}"><span>{{child.name}}</span></for></if></for>"#,
            )
            .expect("distinct direct keys on nested <for> elements should parse cleanly");

        // Raw-text `<style>` containing a literal `key="..."` string must not falsely trigger `invalid-for-key`.
        let raw_style = r#"<for each="item in items" key="{{item.id}}"><span>{{item.name}}</span><style>.x::before { content: '<i key="literal">'; }</style></for>"#;
        let mut raw_parser = HtmlParser::new();
        raw_parser
            .parse("index.html", raw_style)
            .expect("raw-text <style> inside <for key> must parse cleanly in plain SSR");
        plugin::webui::generate_compiled_template("test-raw-key", raw_style)
            .expect("raw-text <style> inside <for key> must compile cleanly");

        // Literal `<>` text inside `<for key>` must terminate cleanly (no infinite loop in duplicate-key scan).
        let literal_lt =
            r#"<for each="item in items" key="{{item.id}}"><span>Use <> brackets</span></for>"#;
        plugin::webui::reject_duplicate_for_and_child_key(
            "index.html",
            "<span>Use <> brackets</span>",
        )
        .expect("literal <> must not hang or report duplicate key");
        let mut lt_parser = HtmlParser::new();
        let lt_err = lt_parser
            .parse("index.html", literal_lt)
            .expect_err("malformed <> should fail with malformed-html-tag instead of hanging");
        let ParserError::Template(lt_diag) = lt_err else {
            panic!("expected template diagnostic, got {lt_err:?}");
        };
        assert_eq!(
            lt_diag.error_code(),
            Some(diagnostic::codes::MALFORMED_HTML_TAG)
        );
    }

    // ── Feature 3: Handlebars at beginning/end of text ──────────────────

    #[test]
    fn test_handlebars_at_beginning_and_raw() {
        // Port of: 'should process handlebars from text at beginning and raw'
        let (fragments, _) = parse_and_get_fragments("{{first}}test");
        assert_fragments!(fragments, [signal("first"), raw("test"),]);
    }

    #[test]
    fn test_handlebars_raw_and_end() {
        // Port of: 'should process handlebars from text at raw and end'
        let (fragments, _) = parse_and_get_fragments("test{{first}}");
        assert_fragments!(fragments, [raw("test"), signal("first"),]);
    }

    // ── Feature 4: Handlebars edge cases ────────────────────────────────

    #[test]
    fn test_handlebars_invalid_triple_open() {
        // Port of: 'should not process handlebars when invalid'
        let (fragments, _) = parse_and_get_fragments("{{{invalid}}");
        assert_fragments!(fragments, [raw("{{{invalid}}"),]);
    }

    #[test]
    fn test_handlebars_four_open_braces() {
        // Port of: 'should not process handlebars when invalid since triple exists'
        let (fragments, _) = parse_and_get_fragments("{{{{invalid}}");
        assert_fragments!(fragments, [raw("{{{{invalid}}"),]);
    }

    #[test]
    fn test_handlebars_five_open_with_valid_double() {
        // Port of: 'should not process handlebars when invalid but with valid triple'
        let (fragments, _) = parse_and_get_fragments("{{{{{invalid}}");
        assert_fragments!(fragments, [raw("{{{"), signal("invalid"),]);
    }

    #[test]
    fn test_entities_preserved() {
        // Port of: 'should process entities correctly'
        let (fragments, _) = parse_and_get_fragments("<p>Hello&#125;World</p>");
        assert_fragments!(fragments, [raw("<p>Hello&#125;World</p>"),]);
    }

    // ── Feature 5: DOCTYPE handling ─────────────────────────────────────

    #[test]
    fn test_doctype_preserved() {
        // DOCTYPE should be preserved as raw content
        let (fragments, _) = parse_and_get_fragments("<!DOCTYPE html><html><head></head></html>");
        assert!(!fragments.is_empty());
        assert!(
            matches!(fragments[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("<!DOCTYPE html>"))
        );
    }

    // ── Feature 6: Component attribute skip / multiple nested ───────────

    #[test]
    fn test_component_attr_skip() {
        // Port of: 'should set attrSkip for skipped component attributes'
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                r#"<template shadowrootmode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");
        let html = r#"<custom-element :config="{{config}}" class="{{value0}}" style="{{value1}}" role="{{value2}}" data-test="{{value3}}" aria-test="{{value4}}"></custom-element>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();

        // <custom-element, :config(attrStart), class(attrSkip), style(attrSkip),
        // role(attrSkip), data-test(attrSkip), aria-test, >, component, </custom-element>
        assert_fragments!(
            records["index.html"].fragments,
            [
                raw("<custom-element"),
                // :config with attrStart
                attr_complex_start(":config", "config"),
                // Skipped attrs
                attr_skip("class", "value0"),
                attr_skip("style", "value1"),
                attr_skip("role", "value2"),
                attr_skip("data-test", "value3"),
                attr("aria-test", "value4"),
                structural_matcher("streaming_root:custom-element"),
                raw(">"),
                component("custom-element"),
                raw("</custom-element>"),
            ]
        );
    }

    #[test]
    fn test_component_attr_skip_static_and_embedded() {
        // Skipped attrs with static values and embedded bindings should
        // emit fragments (not be silently dropped).
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "item-group",
                r#"<template shadowrootmode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");

        let html = r#"<item-group role="list" aria-labelledby="group-date-{{group.id}}" data-testid="grp-{{group.id}}" class="fixed-class"></item-group>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();

        assert_fragments!(
            records["index.html"].fragments,
            [
                raw("<item-group"),
                attr_skip_raw("role", "list"),
                FragmentMatcher::Attribute(AttrMatcher {
                    name: "aria-labelledby".into(),
                    template: Some("attr-1".into()),
                    attr_start: true,
                    ..Default::default()
                }),
                attr_skip_template("data-testid", "attr-2"),
                attr_skip_raw("class", "fixed-class"),
                structural_matcher("streaming_root:item-group"),
                raw(">"),
                component("item-group"),
                raw("</item-group>"),
            ]
        );

        // Verify the embedded-binding template sub-streams exist and
        // contain the expected static + signal fragments.
        assert_stream!(records, "attr-1", [raw("group-date-"), signal("group.id"),]);
        assert_stream!(records, "attr-2", [raw("grp-"), signal("group.id"),]);
    }

    #[test]
    fn test_component_multiple_nested() {
        // Port of: 'handle multiple nested web components'
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-element",
                "<custom-child></custom-child><span></span>",
                None,
                true,
            ))
            .expect("register");
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-button",
                "<span></span>",
                None,
                true,
            ))
            .expect("register");
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "custom-child",
                "<h1>Hello World!</h1>",
                None,
                true,
            ))
            .expect("register");

        let html = r#"<for each="item in items"><custom-element><custom-button>Ok</custom-button></custom-element></for>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let records = parser.into_fragment_records();

        // Entry stream
        assert_fragments!(
            records["index.html"].fragments,
            [for_loop("item", "items", "for-1"),]
        );

        // For stream
        assert_stream!(
            records,
            "for-1",
            [
                raw("<custom-element"),
                structural_matcher("streaming_root:custom-element"),
                raw(">"),
                component("custom-element"),
                raw("<custom-button"),
                structural_matcher("streaming_root:custom-button"),
                raw(">"),
                component("custom-button"),
                raw("Ok</custom-button></custom-element>"),
            ]
        );

        // Component streams — custom-element has contains() checks, keep manual
        let ce = &records["custom-element"].fragments;
        assert_eq!(ce.len(), 5);
        assert!(
            matches!(ce[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.starts_with("<custom-child"))
        );
        assert!(
            matches!(ce[3].fragment.as_ref(), Some(Fragment::Component(c)) if c.fragment_id == "custom-child")
        );
        assert!(
            matches!(ce[4].fragment.as_ref(), Some(Fragment::Raw(raw)) if raw.value.contains("</custom-child><span></span>"))
        );

        assert_stream!(records, "custom-button", [raw("<span></span>"),]);

        assert_stream!(records, "custom-child", [raw("<h1>Hello World!</h1>"),]);
    }

    // ── Error handling tests ──────────────────────────────────────────

    #[test]
    fn test_invalid_markup_returns_error() {
        // Port of: 'should fail with invalid markup'
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", "<div><span>Unclosed div");
        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unclosed <div> tag")
        ));
    }

    #[test]
    fn test_unterminated_opening_tag_returns_error() {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", "before <div");
        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("malformed HTML tag")
        ));
    }

    #[test]
    fn test_unterminated_html_comment_returns_error() {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", "<div><!-- missing close</div>");
        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unclosed <div> tag")
                || diag.to_string().contains("unterminated HTML comment")
        ));
    }

    #[test]
    fn test_unexpected_closing_tag_returns_error() {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", "</span>");
        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unexpected closing tag </span>")
        ));
    }

    #[test]
    fn test_rejects_templates_over_size_limit() {
        let mut parser = HtmlParser::new();
        let html = "x".repeat(MAX_TEMPLATE_BYTES + 1);
        let result = parser.parse("index.html", &html);

        assert!(matches!(result, Err(ParserError::Html(message)) if
            message.contains("exceeds") && message.contains("parser limit")
        ));
    }

    #[test]
    fn test_rejects_templates_over_depth_limit() {
        let mut parser = HtmlParser::new();
        let mut html = String::with_capacity((MAX_TEMPLATE_DEPTH + 2) * 11);
        for _ in 0..=MAX_TEMPLATE_DEPTH {
            html.push_str("<div>");
        }
        for _ in 0..=MAX_TEMPLATE_DEPTH {
            html.push_str("</div>");
        }

        let result = parser.parse("index.html", &html);

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("nesting exceeds")
        ));
    }

    #[test]
    fn test_rejects_routes_over_depth_limit() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "route-page",
                r#"<template shadowrootmode="open"><slot></slot></template>"#,
                None,
                true,
            ))
            .expect("register");

        let depth = MAX_TEMPLATE_DEPTH + 2;
        let mut html = String::with_capacity(depth * 48);
        for _ in 0..depth {
            html.push_str(r#"<route path="x" component="route-page">"#);
        }
        for _ in 0..depth {
            html.push_str("</route>");
        }

        let result = parser.parse("index.html", &html);

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.error_code() == Some(codes::EXCESSIVE_NESTING)
                && diag.to_string().contains("route nesting exceeds")
        ));
    }

    #[test]
    fn test_rejects_recursive_component_templates() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "self-card",
                "<self-card></self-card>",
                None,
                true,
            ))
            .expect("register");

        let result = parser.parse("index.html", "<self-card></self-card>");

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.error_code() == Some(codes::RECURSIVE_TEMPLATE)
                && diag.to_string().contains("recursive template reference")
        ));
    }

    // ── Integration tests ─────────────────────────────────────────────

    #[test]
    fn test_complex_raw_text_full_page() {
        // Port of: 'should process a complex raw text'
        let html = r#"<!DOCTYPE HTML><html dir="auto" lang="en"><head><meta charset="utf-8"><title>Test</title><style>html { margin: 0; }</style></head><body><app-shell></app-shell><script type="module" src="./index.js"></script></body></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        // DOCTYPE + <head>, head_start, head content, head_end, </head><body>,
        // body_start, body content, body_end, </body></html>
        assert!(fragments.len() >= 9);
        assert!(
            matches!(fragments[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("<!DOCTYPE HTML>") && raw.value.ends_with("<head>"))
        );
        assert!(
            matches!(fragments[1].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("head_start"))
        );
        assert!(
            matches!(fragments[2].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("<title>Test</title>"))
        );
        assert!(
            matches!(fragments[3].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("head_end"))
        );
        assert!(
            matches!(fragments[4].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("</head>") && raw.value.ends_with("<body>"))
        );
        assert!(
            matches!(fragments[5].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("body_start"))
        );
        assert!(
            matches!(fragments[6].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("<app-shell>"))
        );
        assert!(
            matches!(fragments[7].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("body_end"))
        );
        assert!(
            matches!(fragments[8].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("</body>") && raw.value.contains("</html>"))
        );
    }

    #[test]
    fn raw_bindings_in_html_text_contexts_do_not_own_html_ranges() {
        for element in ["title", "textarea", "script", "xmp"] {
            let html = format!("<{element}>{{{{{{value}}}}}}</{element}>");
            let (fragments, _) = parse_and_get_fragments(&html);
            let signal = fragments
                .iter()
                .find_map(|fragment| match fragment.fragment.as_ref() {
                    Some(Fragment::Signal(signal)) if signal.value == "value" => Some(signal),
                    _ => None,
                });
            let signal = signal
                .unwrap_or_else(|| panic!("expected raw signal inside <{element}>: {fragments:?}"));
            assert!(
                signal.raw,
                "<{element}> should preserve raw brace semantics"
            );
            assert!(
                signal.raw_text_context,
                "<{element}> should suppress HTML ownership markers"
            );
        }
    }

    #[test]
    fn raw_bindings_in_template_content_own_html_ranges() {
        let (fragments, _) = parse_and_get_fragments("<template>{{{value}}}</template>");
        let signal = fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Signal(signal)) if signal.value == "value" => Some(signal),
                _ => None,
            });
        let signal =
            signal.unwrap_or_else(|| panic!("expected raw signal inside template: {fragments:?}"));
        assert!(signal.raw);
        assert!(!signal.raw_text_context);
    }

    #[test]
    fn test_css_strategy_external_defers_link_to_server_closure() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                r#"<template shadowrootmode="open"><p>content</p></template>"#,
                Some("p { color: red; }"),
                true,
            ))
            .ok();
        parser.parse("index.html", "<my-card>Hello</my-card>").ok();
        let records = parser.into_fragment_records();
        let my_card = &records["my-card"].fragments;
        let raw_text: String = my_card
            .iter()
            .filter_map(|f| match &f.fragment {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            !raw_text.contains(r#"<link rel="stylesheet""#),
            "component templates must not own tree-local links: {}",
            raw_text
        );
        assert!(my_card.iter().any(|fragment| matches!(
            fragment.fragment.as_ref(),
            Some(Fragment::Signal(signal))
                if signal.value == "}}}webui:shadow_styles:my-card"
        )));
    }

    #[test]
    fn test_uppercase_style_element_is_processed_as_css() {
        // HTML tag names are ASCII case-insensitive: an uppercase `<STYLE>`
        // block must be CSS-processed exactly like `<style>`, so a CSS signal
        // comment becomes a Signal fragment (not inert raw text) and the
        // reconstructed closing tag mirrors the source case.
        let (fragments, _) = parse_and_get_fragments("<STYLE>/*{{tokens}}*/.a{color:red}</STYLE>");
        assert!(
            fragments.iter().any(|f| matches!(
                f.fragment.as_ref(),
                Some(Fragment::Signal(s))
                    if s.value == "tokens" && !s.raw && s.raw_text_context
            )),
            "uppercase <STYLE> should be CSS-processed, got: {:?}",
            fragments
        );
        let raw: String = fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            raw.contains("</STYLE>"),
            "closing tag should preserve source case, got: {raw}"
        );
    }

    #[test]
    fn test_css_strategy_inline_defers_style_to_server_closure() {
        let mut parser = HtmlParser::with_options(CssStrategy::Style);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<p>content</p>",
                Some("p { color: red; }"),
                true,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<my-card>Hello</my-card>")
            .expect("parse component");
        let records = parser.into_fragment_records();
        let my_card = &records["my-card"].fragments;
        let raw_text: String = my_card
            .iter()
            .filter_map(|f| match &f.fragment {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            !raw_text.contains("<style>"),
            "component templates must not own tree-local styles: {}",
            raw_text
        );
        assert!(
            !raw_text.contains("<link"),
            "Should not have <link> tag in inline mode: {}",
            raw_text
        );
    }

    #[test]
    fn test_css_strategy_module_emits_adopted_stylesheets() {
        let mut parser = HtmlParser::with_options((CssStrategy::Module, DomStrategy::Light));
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<p>content</p>",
                Some("p { color: red; }"),
                true,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<my-card>Hello</my-card>")
            .expect("parse component");
        let records = parser.into_fragment_records();

        // Component template should have shadowrootadoptedstylesheets, no CSS
        // module in raw fragments (CSS lives on the component fragment's css field)
        let my_card = &records["my-card"].fragments;
        let template_text: String = my_card
            .iter()
            .filter_map(|f| match &f.fragment {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            !template_text.contains("shadowrootadoptedstylesheets"),
            "shadowrootadoptedstylesheets should NOT be in HTML output (now in metadata only): {template_text}"
        );
        assert!(
            !template_text.contains("<link"),
            "Should not have <link> in module mode: {template_text}"
        );
        // No CSS module baked into raw fragments — CSS is stored in
        // protocol.components, populated by the build system, and emitted
        // by the handler (SSR inline + SPA partials) as importmap scripts.
        assert!(
            !template_text.contains(r#"<style type="module""#),
            "CSS module should NOT be in raw fragments (legacy shape): {template_text}"
        );
        assert!(
            !template_text.contains(r#"<script type="importmap""#),
            "CSS module importmap should NOT be in raw fragments: {template_text}"
        );
    }

    #[test]
    fn light_component_css_remains_authored_and_unscoped() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<p class=\"label\">content</p>",
                Some(".label{color:red}"),
                false,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<my-card></my-card>")
            .expect("parse component");

        let css = parser
            .component_registry()
            .get("my-card")
            .and_then(|component| component.css_content.as_deref())
            .expect("authored CSS");
        assert_eq!(css, ".label{color:red}");
    }

    #[test]
    fn light_component_inline_styles_remain_unscoped_and_unmarked() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        let built = parser
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-card",
                html: "<style>.label{color:red}</style><p class=\"label\">content</p>",
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: false,
            })
            .expect("build Light component");

        assert_eq!(
            built.ssr,
            "<style>.label{color:red}</style><p class=\"label\">content</p>"
        );
        assert!(!built.ssr.contains("data-wl"));
    }

    #[test]
    fn light_component_rejects_shadow_only_selectors() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        for selector in [":host", ":host-context(body.dark)", "::slotted(*)"] {
            let html = format!("<style>{selector}{{color:red}}</style><p>content</p>");
            let result = parser.build_component_templates(ComponentTemplateInput {
                tag_name: "my-card",
                html: &html,
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: false,
            });
            let error = match result {
                Ok(_) => panic!("Shadow-only selector must fail in Light DOM"),
                Err(error) => error,
            };
            assert!(matches!(
                error,
                ParserError::Template(ref diagnostic)
                    if diagnostic.error_code() == Some(codes::UNSUPPORTED_LIGHT_CSS)
            ));
        }
    }

    #[test]
    fn light_component_external_css_rejects_host_selector() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<p>content</p>",
                Some(":host{display:block}"),
                false,
            ))
            .expect("register component");
        let error = parser
            .parse("index.html", "<my-card></my-card>")
            .expect_err("external :host must fail in Light DOM");
        assert!(matches!(
            error,
            ParserError::Template(ref diagnostic)
                if diagnostic.error_code() == Some(codes::UNSUPPORTED_LIGHT_CSS)
        ));
    }

    #[test]
    fn shadow_component_inline_styles_remain_tree_local_and_unchanged() {
        let mut parser = HtmlParser::with_options(DomStrategy::Shadow);
        let built = parser
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-card",
                html: "<style>:host{display:block}.label{color:red}</style><p class=\"label\">content</p>",
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: false,
            })
            .expect("build Shadow component");

        assert!(built.ssr.contains(
            "<template shadowrootmode=\"open\"><style>:host{display:block}.label{color:red}</style>"
        ));
        assert!(!built.ssr.contains("data-wl"));
    }

    #[test]
    fn nested_light_hosts_are_unmarked() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-child",
                "<p class=\"inner\">child</p>",
                Some(".inner{color:green}"),
                false,
            ))
            .expect("register child");
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<my-child></my-child>",
                Some("my-child{display:block}"),
                false,
            ))
            .expect("register parent");
        parser
            .parse("index.html", "<my-card></my-card>")
            .expect("parse component");

        let records = parser.into_fragment_records();
        let raw: String = records["my-card"]
            .fragments
            .iter()
            .filter_map(|fragment| match &fragment.fragment {
                Some(web_ui_fragment::Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(raw.contains("<my-child>"), "nested host was changed: {raw}");
        assert!(!raw.contains("data-wl"), "Light markers remain: {raw}");
    }

    #[test]
    fn raw_html_binding_does_not_change_global_css() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div class=\"body\">{{{descriptionHtml}}}</div>",
                Some(".body p{margin:0}"),
                false,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<my-card></my-card>")
            .expect("parse component");

        let css = parser
            .component_registry()
            .get("my-card")
            .and_then(|component| component.css_content.as_deref())
            .expect("authored CSS");
        assert_eq!(css, ".body p{margin:0}");
    }

    #[test]
    fn test_css_strategy_module_no_css_no_adopted_attr() {
        let mut parser = HtmlParser::with_options(CssStrategy::Module);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                r#"<template shadowrootmode="open"><p><slot></slot></p></template>"#,
                None,
                true,
            ))
            .ok();
        parser.parse("index.html", "<my-card>Hello</my-card>").ok();
        let records = parser.into_fragment_records();
        let my_card = &records["my-card"].fragments;
        let template_text: String = my_card
            .iter()
            .filter_map(|f| match &f.fragment {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        // No CSS → no shadowrootadoptedstylesheets attribute
        assert!(
            !template_text.contains("shadowrootadoptedstylesheets"),
            "Should not have adopted attr without CSS: {template_text}"
        );
    }

    // ── Dev-authored <template> wrapper handling ────────────────────
    //
    // These tests distinguish an ordinary `<template>` element from a
    // declarative Shadow DOM root:
    //
    // An ordinary `<template ...>` is Light DOM content and is preserved
    // verbatim. Only a sole open declarative Shadow root selects Shadow DOM.
    //
    // Calls `process_component_template` directly so the assertions observe
    // the exact HTML string the framework emits for the component template
    // (this is what gets handed to the inner parse + plugin hooks).

    #[test]
    fn light_preserves_dev_template_with_multiple_attrs() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        let processed = parser.process_component_template(
            r#"<template autofocus tabindex="0" role="region" data-x="y"><div>hi</div></template>"#,
            None,
            None,
        )
        .expect("process failed");
        assert!(
            processed.contains("autofocus")
                && processed.contains(r#"tabindex="0""#)
                && processed.contains(r#"role="region""#)
                && processed.contains(r#"data-x="y""#),
            "expected all dev template attrs preserved, got: {processed}"
        );
    }

    #[test]
    fn light_no_template_no_wrapper_added() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        let processed = parser
            .process_component_template("<div>hi</div>", None, None)
            .expect("process failed");
        assert!(
            !processed.contains("<template"),
            "framework must not add a <template> wrapper when dev omits one, got: {processed}"
        );
        assert!(
            processed.contains("<div>hi</div>"),
            "expected inner content emitted as-is, got: {processed}"
        );
    }

    #[test]
    fn ordinary_template_remains_light_dom_content() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        let processed = parser
            .process_component_template(
                r#"<template foo="bar"><div>hi</div></template>"#,
                None,
                None,
            )
            .expect("process failed");
        assert!(
            processed.contains(r#"<template foo="bar">"#),
            "ordinary template content must be preserved, got: {processed}"
        );
        assert!(
            !processed.contains("shadowrootmode"),
            "ordinary template must not gain a generated Shadow root, got: {processed}"
        );
    }

    #[test]
    fn bare_template_is_unwrapped_as_explicit_light_dom() {
        let mut parser = HtmlParser::new();
        let built = parser
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-card",
                html: "<template><div class=\"label\">hi</div></template>",
                artifact_html: None,
                authored_html: None,
                css_content: Some(".label{color:red}"),
                artifact_needed: false,
            })
            .expect("bare template should select Light DOM");
        assert!(!built.uses_shadow_dom);
        assert_eq!(built.ssr, r#"<div class="label">hi</div>"#);
    }

    #[test]
    fn attributed_template_keeps_the_shadow_fallback() {
        let mut parser = HtmlParser::new();
        let built = parser
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-card",
                html: r#"<template data-purpose="content"><div>hi</div></template>"#,
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: false,
            })
            .expect("attributed template should remain ordinary content");
        assert!(built.uses_shadow_dom);
        assert_eq!(
            built.ssr,
            r#"<template shadowrootmode="open"><template data-purpose="content"><div>hi</div></template></template>"#
        );
    }

    #[test]
    fn closed_shadow_wrapper_is_rejected_during_template_processing() {
        let mut parser = HtmlParser::new();
        let error = parser
            .process_component_template(
                r#"<template shadowrootmode="closed"><div>hi</div></template>"#,
                None,
                None,
            )
            .expect_err("closed roots must fail");
        assert!(matches!(
            error,
            ParserError::Template(ref diagnostic)
                if diagnostic.error_code() == Some(codes::INVALID_SHADOW_ROOT_MODE)
        ));
    }

    #[test]
    fn ordinary_template_preserves_signal_fragment_attrs() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        let processed = parser
            .process_component_template(
                r#"<template foo="{{foo}}"><div>hi</div></template>"#,
                None,
                None,
            )
            .expect("process failed");
        assert!(
            processed.starts_with(r#"<template foo="{{foo}}">"#),
            "ordinary template must remain Light content, got: {processed}"
        );
    }

    #[test]
    fn default_unwrapped_component_gains_open_shadow_wrapper() {
        let mut parser = HtmlParser::new();
        let processed = parser
            .process_component_template("<div>hi</div>", None, None)
            .expect("process failed");
        assert_eq!(
            processed,
            r#"<template shadowrootmode="open"><div>hi</div></template>"#
        );
    }

    #[test]
    fn leading_comments_do_not_change_root_template_detection() {
        const COMMENT: &str = "<!-- Copyright (C) Corporation. All rights reserved. -->";
        let fixtures = [
            (
                format!(
                    "{COMMENT}\n<template shadowrootmode=\"open\">\n  <h1>Hello</h1>\n</template>"
                ),
                "<template shadowrootmode=\"open\">\n  <h1>Hello</h1>\n</template>",
            ),
            (format!("{COMMENT}\n<h1>Hello</h1>"), "<h1>Hello</h1>"),
            (format!("{COMMENT}\nHello"), "Hello"),
        ];

        for (input, expected) in fixtures {
            let mut parser = HtmlParser::with_options(DomStrategy::Light);
            let processed = parser
                .process_component_template(&input, None, None)
                .expect("leading-comment fixture should process");
            assert_eq!(processed, expected);
        }
    }

    #[test]
    fn component_policy_wrapper_is_build_only_and_unwrapped_for_light() {
        // A policy wrapper is authored on a plain `<template>`; the policy is
        // applied to the host through generated CSS, so the wrapper must not
        // survive into a Light template.
        let html = r#"<template w-hydrate="lazy"><div>hi</div></template>"#;
        let mut shadow = HtmlParser::with_options(DomStrategy::Shadow);
        let shadow_built = shadow
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-comp",
                html,
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: true,
            })
            .expect("shadow policy wrapper should compile");
        assert_eq!(
            shadow_built.ssr,
            r#"<template shadowrootmode="open"><div>hi</div></template>"#
        );
        assert!(!shadow_built.artifact().contains("w-hydrate"));
        let mut light = HtmlParser::with_options(DomStrategy::Light);
        let light_built = light
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-comp",
                html,
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: true,
            })
            .expect("light policy wrapper should compile");
        assert_eq!(light_built.ssr, "<div>hi</div>");
        assert_eq!(light_built.artifact(), "<div>hi</div>");

        let mut implicit_shadow = HtmlParser::new();
        let shadow_built = implicit_shadow
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-comp",
                html,
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: true,
            })
            .expect("default policy wrapper should compile as Shadow");
        assert_eq!(
            shadow_built.ssr,
            r#"<template shadowrootmode="open"><div>hi</div></template>"#
        );
        assert!(!shadow_built.artifact().contains("w-hydrate"));

        // An authored Shadow component keeps its wrapper; only the
        // compiler-owned policy attributes are stripped.
        let shadow_html =
            r#"<template shadowrootmode="open" w-hydrate="lazy"><div>hi</div></template>"#;
        let mut shadow = HtmlParser::new();
        let authored_shadow_built = shadow
            .build_component_templates(ComponentTemplateInput {
                tag_name: "my-comp",
                html: shadow_html,
                artifact_html: None,
                authored_html: None,
                css_content: None,
                artifact_needed: true,
            })
            .expect("shadow policy wrapper should compile");
        assert_eq!(
            authored_shadow_built.ssr,
            r#"<template shadowrootmode="open"><div>hi</div></template>"#
        );
        assert!(!authored_shadow_built.artifact().contains("w-hydrate"));
    }

    #[test]
    fn interaction_policy_marks_component_hosts_in_ssr_fragments() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "interaction-shell",
                r#"<template w-hydrate="interaction"><button>Open</button></template>"#,
                None,
                true,
            ))
            .expect("component registration");
        parser
            .parse(
                "index.html",
                "<body><interaction-shell></interaction-shell></body>",
            )
            .expect("entry parse");
        let records = parser.into_fragment_records();
        let entry_html: String = records["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(entry_html.contains("<interaction-shell data-webui-interaction"));
    }

    #[test]
    fn combined_interaction_policy_marks_hosts_and_emits_render_css() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "interaction-panel",
                concat!(
                    r#"<template w-render="lazy" w-reserve-block-size="18rem" "#,
                    r#"w-hydrate="interaction"><button>Open</button></template>"#,
                ),
                None,
                true,
            ))
            .expect("component registration");
        parser
            .parse(
                "index.html",
                "<body><interaction-panel></interaction-panel></body>",
            )
            .expect("entry parse");
        assert!(parser
            .component_registry
            .render_policy_css(["interaction-panel"])
            .contains("content-visibility:auto"));
        let records = parser.into_fragment_records();
        let entry_html: String = records["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect();
        assert!(entry_html.contains("<interaction-panel data-webui-interaction"));
    }

    // ── CSS-module adoption on dev-authored <template> wrappers ────────
    //
    // Regression guard: under `CssStrategy::Module`, the
    // `shadowrootadoptedstylesheets` attribute is the only wire between
    // the framework-emitted importmap/module-script and the shadow root.
    // When the developer supplies their own `<template>` wrapper (e.g.
    // to attach `@event` handlers), the framework preserves that wrapper
    // and appends the CSS-module adoption attribute when it is missing.

    #[test]
    fn dev_template_module_strategy_appends_adopted_attr_when_missing() {
        let mut parser = HtmlParser::new();
        let processed = parser
            .process_component_template(
                r#"<template shadowrootmode="open"><div>hi</div></template>"#,
                None,
                Some("my-comp"),
            )
            .expect("process failed");
        assert!(
            processed.contains(r#"shadowrootmode="open""#),
            "dev-authored shadowrootmode must be preserved, got: {processed}"
        );
        assert!(
            processed.contains(r#"shadowrootadoptedstylesheets="my-comp""#),
            "module CSS should append adopted stylesheets, got: {processed}"
        );
    }

    #[test]
    fn dev_template_module_strategy_ok_when_dev_supplies_adopted_attr() {
        let mut parser = HtmlParser::new();
        let processed = parser
            .process_component_template(
                r#"<template shadowrootmode="open" shadowrootadoptedstylesheets="my-comp"><div>hi</div></template>"#,
                None,
                Some("my-comp"),
            )
            .unwrap();
        assert!(
            processed.contains(r#"shadowrootadoptedstylesheets="my-comp""#),
            "dev-supplied adopted-stylesheets attr must be preserved verbatim, got: {processed}"
        );
        assert_eq!(
            processed.matches("shadowrootadoptedstylesheets").count(),
            1,
            "framework must not duplicate dev-supplied adopted-stylesheets attr, got: {processed}"
        );
    }

    #[test]
    fn dev_template_module_strategy_appends_adopted_attr_and_preserves_root_attrs() {
        for dom_strategy in [DomStrategy::Shadow, DomStrategy::Light] {
            let mut parser = HtmlParser::with_options((CssStrategy::Module, dom_strategy));
            let built = match parser.build_component_templates(ComponentTemplateInput {
                tag_name: "my-comp",
                html: r#"<template shadowrootmode="open" @click="{onClick()}">Hello</template>"#,
                artifact_html: None,
                authored_html: None,
                css_content: Some(":host { color: red; }"),
                artifact_needed: true,
            }) {
                Ok(built) => built,
                Err(err) => panic!(
                    "dev-authored <template> should be accepted under {dom_strategy:?} with module CSS, got: {err}"
                ),
            };
            let artifact = built.artifact();

            assert!(artifact.contains(r#"shadowrootmode="open""#));
            assert!(artifact.contains(r#"@click="{onClick()}""#));
            assert!(artifact.contains(r#"shadowrootadoptedstylesheets="my-comp""#));
            assert_eq!(artifact.matches("shadowrootadoptedstylesheets").count(), 1);
            assert!(!built.ssr.contains("@click"));
        }
    }

    #[test]
    fn dev_template_module_strategy_ok_with_multi_specifier_attr() {
        // Multi-specifier scenarios: the dev wants to adopt extra sheets
        // alongside their own component's module. Honored verbatim — the
        // framework's only job is to validate that *some*
        // `shadowrootadoptedstylesheets` is present.
        let mut parser = HtmlParser::new();
        let processed = parser
            .process_component_template(
                r#"<template shadowrootmode="open" shadowrootadoptedstylesheets="my-comp other-sheet"><div>hi</div></template>"#,
                None,
                Some("my-comp"),
            )
            .unwrap();
        assert!(
            processed.contains(r#"shadowrootadoptedstylesheets="my-comp other-sheet""#),
            "dev's multi-specifier list must be preserved verbatim, got: {processed}"
        );
    }

    #[test]
    fn dev_template_no_adopted_specifier_does_not_validate() {
        // CssStrategy::Link or CssStrategy::Style pass `adopted_specifier=None`.
        // Dev's <template> must be preserved verbatim and the validation
        // must not fire.
        let mut parser = HtmlParser::new();
        let processed = parser
            .process_component_template(
                r#"<template shadowrootmode="open"><div>hi</div></template>"#,
                None,
                None,
            )
            .unwrap();
        assert!(
            !processed.contains("shadowrootadoptedstylesheets"),
            "framework must NOT inject adopted-stylesheets attr without CssStrategy::Module signal, got: {processed}"
        );
    }

    // test_signal_with_default_value — SKIPPED
    // The NodeJS `<f-signal value="testSignal">Default Text</f-signal>` feature
    // is not supported in the Rust parser. There is no `f-signal` element
    // handling in HtmlParser and no corresponding fragment type in
    // webui_protocol.

    // test_estimated_buffer_size — SKIPPED
    // The NodeJS `estimatedBufferSize` field does not exist in the Rust
    // WebUIFragmentRecords / WebUIProtocol types. Buffer size estimation is
    // not part of the Rust parser output.

    #[test]
    fn test_body_preserves_static_attributes() {
        // The <body> tag's attributes must be carried through to the rendered
        // HTML, otherwise host frames (e.g. webui-press's `<body data-layout="…">`)
        // lose their styling hooks. Earlier versions of `process_body_with_signals`
        // emitted a bare `<body>` and dropped every attribute on the element.
        let html = r#"<html><head><title>T</title></head><body data-layout="doc" class="page"><p>x</p></body></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<title>T</title>"),
                structural_matcher("head_end"),
                raw(r#"</head><body data-layout="doc" class="page">"#),
                structural_matcher("body_start"),
                raw("<p>x</p>"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_body_preserves_dynamic_attributes() {
        // Dynamic attributes on <body> (e.g. `data-layout="{{layout}}"`) must
        // emit attribute fragments rather than being inlined as literal text,
        // so the handler binds them to runtime state at render time.
        let html = r#"<html><head><title>T</title></head><body data-layout="{{layout}}"><p>x</p></body></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<title>T</title>"),
                structural_matcher("head_end"),
                raw("</head><body"),
                attr("data-layout", "layout"),
                raw(">"),
                structural_matcher("body_start"),
                raw("<p>x</p>"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_head_start_signal_ordering_with_authored_script() {
        // `render_streaming` preflights on `head_start` before authored async
        // scripts in <head>, mirroring `body_start`. `head_start` must appear
        // immediately after the raw `<head>` opening fragment and before any
        // child content, including an authored `<script>`.
        let html = r#"<html><head><script async src="./analytics.js"></script></head><body></body></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw(r#"<script async src="./analytics.js"></script>"#),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_head_static_attributes_preserve_legacy_opening_bytes() {
        // Compatibility: origin/main emitted a literal `<head>` and ignored
        // authored head attributes. The structural signal must not alter that
        // ordinary protocol/output shape.
        let html = r#"<html><head data-theme="dark" class="app-head"><title>T</title></head><body></body></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<title>T</title>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_head_bound_attributes_preserve_legacy_opening_bytes() {
        // Bound head attributes were also ignored by origin/main. In
        // particular, do not introduce an attribute fragment before
        // `head_start`, because ordinary rendering must remain byte-identical.
        let html =
            r#"<html><head data-theme="{{theme}}"><title>T</title></head><body></body></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<title>T</title>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn native_head_and_body_are_ascii_case_insensitive() {
        let html = r#"<html><HEAD data-theme="ignored"><title>T</title></HEAD><BODY data-layout="{{layout}}"><p>x</p></BODY></html>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw(r#"<html><HEAD data-theme="ignored">"#),
                structural_matcher("head_start"),
                raw("<title>T</title>"),
                structural_matcher("head_end"),
                raw("</HEAD><BODY"),
                attr("data-layout", "layout"),
                raw(">"),
                structural_matcher("body_start"),
                raw("<p>x</p>"),
                structural_matcher("body_end"),
                raw("</BODY></html>"),
            ]
        );
    }

    // ── `<boundary>` / `<webui-hydrate>` tests (Progressive Streaming
    // Hydration) ───────────────────────────────────────────────────────────

    #[test]
    fn entry_boundary_is_an_inline_start_end_tape() {
        let html = r#"<body><div><boundary name="counter-ready"><my-counter></my-counter></boundary></div></body>"#;
        let (fragments, records) = parse_and_get_fragments(html);

        let boundary = match fragments[3].fragment.as_ref() {
            Some(Fragment::Boundary(boundary)) => boundary,
            other => panic!("expected typed boundary start, got {other:?}"),
        };
        assert_eq!(boundary.declaration_id, 0);
        assert_eq!(boundary.owner_fragment_id, "index.html");
        assert_eq!(boundary.name, "counter-ready");
        assert_eq!(boundary.key, None);
        assert!(!boundary.may_repeat);
        // The body stays inline in the owner record, closed by an end marker,
        // so ordinary rendering never looks up a second record.
        assert_stream!(
            records,
            "index.html",
            [
                raw("<body>"),
                structural_matcher("body_start"),
                raw("<div>"),
                boundary_matcher("counter-ready", 0),
                raw("<my-counter></my-counter>"),
                boundary_end_matcher(0),
                raw("</div>"),
                structural_matcher("body_end"),
                raw("</body>"),
            ]
        );
        assert!(records["index.html"].contains_boundary);
        assert!(
            !records.contains_key("boundary-1"),
            "an inline tape must not create a body record"
        );
    }

    #[test]
    fn boundary_names_are_scoped_per_owner_and_declaration_ids_are_protocol_wide() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "first.html",
                r#"<body><boundary name="a"><p>1</p></boundary></body>"#,
            )
            .expect("first entry parses");
        parser
            .parse(
                "second.html",
                r#"<body><boundary name="a"><p>2</p></boundary></body>"#,
            )
            .expect("a second owner may reuse the name");
        let records = parser.into_fragment_records();
        let first = records["first.html"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("first boundary");
        let second = records["second.html"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("second boundary");
        assert_eq!((first.declaration_id, first.name.as_str()), (0, "a"));
        assert_eq!((second.declaration_id, second.name.as_str()), (1, "a"));
    }

    #[test]
    fn boundary_missing_name_errors() {
        for html in [
            "<body><boundary><p>x</p></boundary></body>",
            r#"<body><boundary name=""><p>x</p></boundary></body>"#,
            r#"<body><boundary name="   "><p>x</p></boundary></body>"#,
        ] {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", html)
                .expect_err("a boundary without a non-empty name must error");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::MISSING_BOUNDARY_NAME));
        }
    }

    #[test]
    fn boundary_dynamic_name_errors() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "index.html",
                r#"<body><boundary name="{{sectionName}}"><p>x</p></boundary></body>"#,
            )
            .expect_err("a dynamic boundary name must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_BOUNDARY_NAME));
    }

    #[test]
    fn boundary_names_are_free_form_and_live_on_typed_fragments() {
        let mut parser = HtmlParser::new();
        let html = concat!(
            "<body>",
            r#"<boundary name="above the fold"><p>1</p></boundary>"#,
            r#"<boundary name="feed/items #2"><p>2</p></boundary>"#,
            r#"<boundary name="ダッシュボード"><p>3</p></boundary>"#,
            "</body>",
        );
        parser
            .parse("index.html", html)
            .expect("free-form boundary names must be accepted");
        let records = parser.into_fragment_records();
        let names: Vec<&str> = records["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["above the fold", "feed/items #2", "ダッシュボード"]);
    }

    #[test]
    fn module_entry_srcs_records_only_preloadable_critical_entries() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "weather-island",
                r#"<script type="module" src="/nested-weather.js"></script>"#,
                None,
                true,
            ))
            .expect("register");
        let html = concat!(
            "<head>",
            // Recorded: a static, module-typed, non-boundary entry.
            r#"<script type="module" async src="/index.js"></script>"#,
            // Recorded: mixed case on the tag, and a padded/mixed-case `type`
            // value, still identify a module. (Attribute *names* are matched
            // case-sensitively here, as everywhere else in this parser.)
            r#"<SCRIPT type=" Module " src="/late.js"></SCRIPT>"#,
            // Skipped: classic scripts have no ES module graph to preload.
            r#"<script src="/legacy.js"></script>"#,
            // Skipped: no `src` means nothing to resolve.
            r#"<script type="module">import "./x.js";</script>"#,
            // Skipped: a per-request binding matches no build artifact.
            r#"<script type="module" src="/{{bundle}}.js"></script>"#,
            "</head>",
            "<body>",
            // Skipped: an island loader is lazy on purpose.
            r#"<boundary name="weather">"#,
            r#"<script type="module" async src="/weather-panel.js"></script>"#,
            "<weather-island></weather-island>",
            "</boundary>",
            // Recorded once: a bottom-of-body entry is still critical, and a
            // repeat of an already-seen src must not duplicate a hint.
            r#"<script type="module" src="/index.js"></script>"#,
            "</body>",
        );
        parser.parse("index.html", html).expect("parse");

        assert_eq!(
            parser.module_entry_srcs(),
            ["/index.js", "/late.js"],
            "only static module entries outside boundaries are preloadable"
        );
    }

    #[test]
    fn module_entry_srcs_reset_between_top_level_parses() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "a.html",
                r#"<head><script type="module" src="/a.js"></script></head>"#,
            )
            .expect("parse a");
        assert_eq!(parser.module_entry_srcs(), ["/a.js"]);

        parser
            .parse(
                "b.html",
                r#"<head><script type="module" src="/b.js"></script></head>"#,
            )
            .expect("parse b");
        assert_eq!(
            parser.module_entry_srcs(),
            ["/b.js"],
            "each entry owns its own critical modules"
        );
    }

    #[test]
    fn module_entry_srcs_preserve_low_priority_script_delivery() {
        let mut parser = HtmlParser::new();
        let html = concat!(
            "<head>",
            r#"<script type="module" async src="/streaming.js"></script>"#,
            r#"<script type="module" src="/low-head.js" fetchpriority="LOW"></script>"#,
            "</head><body>",
            r#"<script type="module" src="/application.js" fetchpriority="low"></script>"#,
            r#"<script type="module" src="/low-cased.js" FETCHPRIORITY="LoW"></script>"#,
            r#"<script type="module" src="/critical.js" fetchpriority="high"></script>"#,
            r#"<script type="module" src="/ordinary.js"></script>"#,
            "</body>",
        );
        parser.parse("index.html", html).expect("parse");
        assert_eq!(
            parser.module_entry_srcs(),
            ["/streaming.js", "/critical.js", "/ordinary.js"],
            "low-priority application chunks must not be pulled into head preloads"
        );
        assert_eq!(
            parser.all_module_entry_srcs(),
            [
                "/streaming.js",
                "/low-head.js",
                "/application.js",
                "/low-cased.js",
                "/critical.js",
                "/ordinary.js"
            ],
            "all_module_entry_srcs retains low-priority module entries for build-time analysis"
        );
        let records = parser.into_fragment_records();
        let raw = records["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => Some(raw.value.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(
            raw.contains(r#"src="/application.js" fetchpriority="low""#),
            "excluding preloads must preserve the authored script"
        );
    }

    #[test]
    fn boundary_duplicate_name_errors() {
        let mut parser = HtmlParser::new();
        let html = concat!(
            "<body>",
            r#"<boundary name="dup"><p>1</p></boundary>"#,
            r#"<boundary name="dup"><p>2</p></boundary>"#,
            "</body>",
        );
        let err = parser
            .parse("index.html", html)
            .expect_err("a duplicate boundary name must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::DUPLICATE_BOUNDARY_NAME));
    }

    #[test]
    fn boundary_nested_boundary_errors() {
        let mut parser = HtmlParser::new();
        let html = r#"<body><boundary name="outer"><boundary name="inner"><p>x</p></boundary></boundary></body>"#;
        let err = parser
            .parse("index.html", html)
            .expect_err("a nested boundary must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::NESTED_BOUNDARY));
    }

    #[test]
    fn boundary_transitively_nested_through_component_errors() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "inner-panel",
                r#"<boundary name="inner"><p>x</p></boundary>"#,
                None,
                true,
            ))
            .expect("register");
        let err = parser
            .parse(
                "index.html",
                r#"<body><boundary name="outer"><inner-panel></inner-panel></boundary></body>"#,
            )
            .expect_err("transitively nested boundaries must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::NESTED_BOUNDARY));
        assert!(diag
            .help_text()
            .is_some_and(|help| help.contains("runtime branches")));
    }

    #[test]
    fn boundary_inside_if_preserves_false_branch_structure() {
        let mut parser = HtmlParser::new();
        let html =
            r#"<body><if condition="ready"><boundary name="x"><p>x</p></boundary></if></body>"#;
        parser.parse("index.html", html).expect("parse");
        let records = parser.into_fragment_records();
        let if_fragment_id = records["index.html"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::IfCond(if_cond)) => Some(if_cond.fragment_id.as_str()),
                _ => None,
            })
            .expect("if reference");
        let boundary = records[if_fragment_id]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("boundary remains behind the runtime if");
        assert_eq!(boundary.owner_fragment_id, "index.html");
        assert!(!boundary.may_repeat);
        assert!(records["index.html"].contains_boundary);
        assert!(records[if_fragment_id].contains_boundary);
        assert_stream!(
            records,
            if_fragment_id,
            [
                boundary_matcher("x", 0),
                raw("<p>x</p>"),
                boundary_end_matcher(0),
            ]
        );
    }

    #[test]
    fn boundary_directly_inside_for_is_rejected() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "index.html",
                r#"<body><for each="item in items"><boundary name="x" key="{{item.id}}"><p>x</p></boundary></for></body>"#,
            )
            .expect_err("a boundary inside a repeat must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::BOUNDARY_IN_REPEAT));
        assert!(
            diag.help_text()
                .is_some_and(|help| help.contains("wrap the whole <for>")),
            "{diag}"
        );
    }

    #[test]
    fn boundary_under_if_inside_for_is_rejected() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "index.html",
                r#"<body><for each="item in items"><if condition="item.ready"><boundary name="x" key="{{item.id}}"><p>x</p></boundary></if></for></body>"#,
            )
            .expect_err("a boundary behind a runtime branch in a repeat must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::BOUNDARY_IN_REPEAT));
    }

    #[test]
    fn component_boundary_used_inside_for_is_rejected() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "row-item",
                r#"<boundary name="row-ready"><span>{{label}}</span></boundary>"#,
                None,
                true,
            ))
            .expect("register");
        let err = parser
            .parse(
                "index.html",
                r#"<body><for each="item in items"><row-item></row-item></for></body>"#,
            )
            .expect_err("a component-local boundary reached from a repeat must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::BOUNDARY_IN_REPEAT));
        // The diagnostic names both ends of the chain: the repeat that would
        // execute it and the template that declares it.
        assert!(diag.to_string().contains("row-ready"), "{diag}");
        assert_eq!(diag.component_name(), Some("index.html"));
        assert!(diag.to_string().contains("item in items"), "{diag}");
    }

    #[test]
    fn transitive_repeat_boundary_diagnostic_uses_lowest_repeat_site() {
        for _ in 0..20 {
            let mut parser = HtmlParser::new();
            for (tag, template) in [
                (
                    "left-list",
                    r#"<for each="a in xs"><row-card></row-card></for>"#,
                ),
                (
                    "right-list",
                    r#"<for each="b in ys"><row-card></row-card></for>"#,
                ),
                (
                    "row-card",
                    r#"<boundary name="row-ready"><p>row</p></boundary>"#,
                ),
            ] {
                parser
                    .component_registry
                    .register_component(ComponentRegistration::new(tag, template, None, true))
                    .expect("register");
            }
            let err = parser
                .parse(
                    "index.html",
                    r#"<body><left-list></left-list><right-list></right-list></body>"#,
                )
                .expect_err("both repeats reach the same boundary declaration");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::BOUNDARY_IN_REPEAT));
            assert_eq!(diag.component_name(), Some("left-list"));
            assert!(diag.to_string().contains("a in xs"), "{diag}");
        }
    }

    #[test]
    fn route_boundary_reached_from_for_is_rejected() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "row-page",
                r#"<boundary name="row-ready"><p>row</p></boundary>"#,
                None,
                true,
            ))
            .expect("register");
        let err = parser
            .parse(
                "index.html",
                r#"<body><for each="item in items"><route path="/" component="row-page"></route></for></body>"#,
            )
            .expect_err("a route-mounted boundary inside a repeat must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::BOUNDARY_IN_REPEAT));
    }

    #[test]
    fn outlet_mounted_boundary_reached_from_for_is_rejected() {
        // The child route renders at the parent component's <outlet />, which
        // the repeat body reaches through <shell-page>. That edge is a runtime
        // mount with no lexical nesting, so only the mount analysis catches it.
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        for (tag, template) in [
            (
                "shell-page",
                r#"<div><for each="item in items"><outlet></outlet></for></div>"#,
            ),
            (
                "child-page",
                r#"<boundary name="child-ready"><p>child</p></boundary>"#,
            ),
        ] {
            parser
                .component_registry
                .register_component(ComponentRegistration::new(tag, template, None, true))
                .expect("register");
        }
        let err = parser
            .parse(
                "index.html",
                r#"<body><route path="/" component="shell-page"><route path="child" component="child-page"></route></route></body>"#,
            )
            .expect_err("an outlet-mounted boundary inside a repeat must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::BOUNDARY_IN_REPEAT));
        assert!(diag.to_string().contains("child-ready"), "{diag}");
    }

    #[test]
    fn for_inside_one_boundary_is_allowed_and_stays_atomic() {
        // The whole finite list is one atomic checkpoint, so the repeat body
        // record must not be marked as carrying a boundary of its own.
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                r#"<body><boundary name="feed"><for each="item in items"><p>{{item.label}}</p></for></boundary></body>"#,
            )
            .expect("a repeat inside one boundary parses");
        let records = parser.into_fragment_records();
        assert!(records["index.html"].contains_boundary);
        assert!(
            !records["for-1"].contains_boundary,
            "the repeat body itself declares no boundary"
        );
        let boundary = records["index.html"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("boundary");
        assert!(!boundary.may_repeat);
    }

    #[test]
    fn boundary_after_for_is_allowed() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                r#"<body><for each="item in items"><p>{{item.label}}</p></for><boundary name="tail"><p>tail</p></boundary></body>"#,
            )
            .expect("a boundary following a repeat parses");
        let records = parser.into_fragment_records();
        assert!(records["index.html"].contains_boundary);
        assert!(!records["for-1"].contains_boundary);
    }

    #[test]
    fn boundary_free_for_still_renders_without_boundary_metadata() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                r#"<body><for each="item in items"><p>{{item.label}}</p></for></body>"#,
            )
            .expect("an ordinary repeat parses");
        let records = parser.into_fragment_records();
        assert!(!records["index.html"].contains_boundary);
        assert!(!records["for-1"].contains_boundary);
    }

    #[test]
    fn empty_boundary_key_is_still_rejected() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "invalid.html",
                r#"<body><boundary name="x" key=""><p>x</p></boundary></body>"#,
            )
            .expect_err("an empty key must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::INVALID_BOUNDARY_KEY));
    }

    #[test]
    fn boundary_inside_reusable_component_is_component_local() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-widget",
                r#"<boundary name="x"><p>x</p></boundary>"#,
                None,
                true,
            ))
            .expect("register");

        parser
            .parse(
                "index.html",
                r#"<body><my-widget></my-widget><boundary name="x"><p>entry</p></boundary></body>"#,
            )
            .expect("component-local boundary parses");
        let records = parser.into_fragment_records();
        let boundary = records["my-widget"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("component boundary");
        assert_eq!(boundary.owner_fragment_id, "my-widget");
        assert_eq!(boundary.name, "x");
        assert!(records["my-widget"].contains_boundary);
        assert!(records["index.html"].contains_boundary);
        let owners: HashSet<&str> = records
            .values()
            .flat_map(|list| list.fragments.iter())
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) if boundary.name == "x" => {
                    Some(boundary.owner_fragment_id.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(owners, HashSet::from(["index.html", "my-widget"]));
    }

    #[test]
    fn component_boundary_repeated_from_static_callsites_requires_a_key() {
        // `<for>` can no longer produce multiple occurrences, but two static
        // callsites of the same boundary-bearing component still can, so the
        // declaration keeps its key requirement.
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "row-item",
                r#"<boundary name="row-ready"><span>{{label}}</span></boundary>"#,
                None,
                true,
            ))
            .expect("register");
        let err = parser
            .parse(
                "index.html",
                r#"<body><row-item></row-item><row-item></row-item></body>"#,
            )
            .expect_err("a repeated declaration without a key must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::MISSING_BOUNDARY_KEY));
        assert_eq!(diag.component_name(), Some("row-item"));

        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "row-item",
                r#"<boundary name="row-ready" key="{{rowId}}"><span>{{label}}</span></boundary>"#,
                None,
                true,
            ))
            .expect("register");
        parser
            .parse(
                "index.html",
                r#"<body><row-item row-id="a"></row-item><row-item row-id="b"></row-item></body>"#,
            )
            .expect("a keyed repeated declaration parses");
        let records = parser.into_fragment_records();
        let boundary = records["row-item"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("component boundary");
        assert!(boundary.may_repeat);
        assert_eq!(boundary.key.as_deref(), Some("rowId"));
    }

    #[test]
    fn component_boundary_once_per_independent_entry_is_not_repeatable() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "shared-panel",
                r#"<boundary name="ready"><span>x</span></boundary>"#,
                None,
                true,
            ))
            .expect("register");
        for entry in ["first.html", "second.html"] {
            parser
                .parse(entry, "<body><shared-panel></shared-panel></body>")
                .expect("entry parses");
        }
        let records = parser.into_fragment_records();
        let boundary = records["shared-panel"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("component boundary");
        assert!(!boundary.may_repeat);
    }

    #[test]
    fn boundary_inside_component_host_content_errors() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-widget",
                "<div>content</div>",
                None,
                true,
            ))
            .expect("register");

        let err = parser
            .parse(
                "index.html",
                r#"<body><my-widget><boundary name="x"><p>x</p></boundary></my-widget></body>"#,
            )
            .expect_err("a boundary inside component host content must error");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::BOUNDARY_CROSSES_SCOPE));
        assert!(
            diag.to_string().contains("component host content"),
            "{diag}"
        );
    }

    #[test]
    fn boundary_inside_raw_or_inert_html_context_errors() {
        for (element, expected_scope) in [
            ("textarea", "<textarea> text content"),
            ("title", "<title> text content"),
            ("script", "<script> raw-text content"),
            ("xmp", "<xmp> raw-text content"),
            ("iframe", "<iframe> raw-text content"),
            ("noembed", "<noembed> raw-text content"),
            ("noframes", "<noframes> raw-text content"),
            ("noscript", "<noscript> inert content"),
            ("plaintext", "<plaintext> text content"),
            ("template", "<template> inert content"),
        ] {
            let mut parser = HtmlParser::new();
            let html = format!(
                r#"<body><{element}><boundary name="x"><p>x</p></boundary></{element}></body>"#
            );
            let err = parser
                .parse("index.html", &html)
                .expect_err("a boundary in raw or inert content must error");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(codes::BOUNDARY_CROSSES_SCOPE),
                "unexpected code for <{element}>"
            );
            assert!(
                diag.to_string().contains(expected_scope),
                "unexpected scope for <{element}>: {diag}"
            );
        }
    }

    #[test]
    fn route_contained_boundary_has_runtime_content_fragment() {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "home-page",
                "<h1>Home</h1>",
                None,
                true,
            ))
            .expect("register");
        parser
            .parse(
                "index.html",
                r#"<route path="/" component="home-page"><boundary name="route-ready"><aside>Ready</aside></boundary></route>"#,
            )
            .expect("route-contained boundary parses");
        let records = parser.into_fragment_records();
        assert!(records["index.html"].contains_boundary);
        let route = records["index.html"]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Route(route)) => Some(route),
                _ => None,
            })
            .expect("route");
        assert!(!route.content_fragment_id.is_empty());
        let boundary = records[&route.content_fragment_id]
            .fragments
            .iter()
            .find_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Boundary(boundary)) => Some(boundary),
                _ => None,
            })
            .expect("route boundary");
        assert_eq!(boundary.owner_fragment_id, "index.html");
        assert_eq!(boundary.name, "route-ready");
        assert_stream!(
            records,
            route.content_fragment_id.as_str(),
            [
                boundary_matcher("route-ready", 0),
                raw("<aside>Ready</aside>"),
                boundary_end_matcher(0),
            ]
        );
    }

    #[test]
    fn route_boundary_nested_in_ignored_markup_errors() {
        let mut parser = HtmlParser::new();
        let err = parser
            .parse(
                "index.html",
                r#"<route path="/" component="home-page"><div><boundary name="late"><p>x</p></boundary></div></route>"#,
            )
            .expect_err("route boundaries must be direct children");
        let ParserError::Template(diag) = err else {
            panic!("expected ParserError::Template, got {err:?}");
        };
        assert_eq!(
            diag.error_code(),
            Some(codes::INVALID_ROUTE_BOUNDARY_PLACEMENT)
        );
    }

    #[test]
    fn boundary_must_be_inside_an_open_body() {
        for html in [
            r#"<boundary name="before"><p>x</p></boundary><body></body>"#,
            r#"<body></body><boundary name="after"><p>x</p></boundary>"#,
        ] {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", html)
                .expect_err("a boundary outside body must error");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::BOUNDARY_OUTSIDE_BODY));
            assert_eq!(
                diag.help_text(),
                Some("move the <boundary> between the opening <body> and its matching </body>")
            );
        }

        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                r#"<BODY><boundary name="inside"></boundary></BODY>"#,
            )
            .expect("mixed-case native body keeps the boundary inside an open body");
    }

    #[test]
    fn boundary_inside_foster_parenting_context_errors() {
        // Each of these insertion modes moves an unknown element (the
        // generated <webui-hydrate> sentinel) out of the subtree, which would
        // split it from its payload script and halt hydration at runtime.
        for html in [
            r#"<body><table><boundary name="t"><p>x</p></boundary></table></body>"#,
            r#"<body><table><tbody><boundary name="t"><p>x</p></boundary></tbody></table></body>"#,
            r#"<body><table><thead><boundary name="t"><p>x</p></boundary></thead></table></body>"#,
            r#"<body><table><tfoot><boundary name="t"><p>x</p></boundary></tfoot></table></body>"#,
            r#"<body><table><tbody><tr><boundary name="t"><p>x</p></boundary></tr></tbody></table></body>"#,
            r#"<body><table><colgroup><boundary name="t"><p>x</p></boundary></colgroup></table></body>"#,
            r#"<body><select><boundary name="t"><option>x</option></boundary></select></body>"#,
            r#"<body><select><optgroup><boundary name="t"><option>x</option></boundary></optgroup></select></body>"#,
            // Mixed case must be rejected identically: HTML tag names are
            // case-insensitive, so the browser foster-parents these too.
            r#"<body><TABLE><TBODY><boundary name="t"><p>x</p></boundary></TBODY></TABLE></body>"#,
        ] {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", html)
                .expect_err("a boundary in a foster-parenting context must error");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(codes::BOUNDARY_IN_FOSTER_CONTEXT),
                "unexpected code for {html}"
            );
            assert!(
                diag.help_text()
                    .is_some_and(|help| help.contains("<td>, <th>, or <caption>")),
                "help should suggest a safe placement for {html}"
            );
        }
    }

    #[test]
    fn boundary_is_allowed_where_insertion_mode_returns_to_in_body() {
        // <td>/<th>/<caption> switch back to "in body" rules, so an unknown
        // element is *not* foster-parented and the boundary is safe even
        // though <table>/<tr> ancestors are hostile.
        for html in [
            r#"<body><table><tbody><tr><td><boundary name="cell"><p>x</p></boundary></td></tr></tbody></table></body>"#,
            r#"<body><table><tbody><tr><th><boundary name="head"><p>x</p></boundary></th></tr></tbody></table></body>"#,
            r#"<body><table><caption><boundary name="cap"><p>x</p></boundary></caption></table></body>"#,
            // Wrapping the whole table is the other documented fix.
            r#"<body><boundary name="whole"><table><tbody><tr><td>x</td></tr></tbody></table></boundary></body>"#,
            // A <td> barrier resets the depth, an inner table raises it again,
            // and closing that inner table must restore the barrier's zero —
            // not the outer table's non-zero depth.
            concat!(
                "<body><table><tbody><tr><td>",
                "<table><tbody><tr><td>inner</td></tr></tbody></table>",
                r#"<boundary name="after-inner"><p>x</p></boundary>"#,
                "</td></tr></tbody></table></body>",
            ),
            // Void and self-closing elements must not leak restore ops.
            r#"<body><table><tbody><tr><td><img src="a"><br><input></td></tr></tbody></table><boundary name="v"><p>x</p></boundary></body>"#,
        ] {
            let mut parser = HtmlParser::new();
            parser
                .parse("index.html", html)
                .unwrap_or_else(|err| panic!("{html} should parse, got {err:?}"));
        }
    }

    #[test]
    fn foster_context_depth_is_restored_after_leaving_a_table() {
        // Regression guard for the save/restore op: a boundary *after* a table
        // must not inherit the table's hostile depth.
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                concat!(
                    "<body>",
                    "<table><tbody><tr><td>x</td></tr></tbody></table>",
                    r#"<boundary name="after-table"><p>y</p></boundary>"#,
                    "</body>",
                ),
            )
            .expect("a boundary after a closed table must be accepted");
    }

    #[test]
    fn boundary_fallback_compiles_into_separate_record_and_marks_deferrable() {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                r#"<body><boundary name="hero"><fallback><div class="skel">{{placeholder}}</div></fallback><section>{{body}}</section></boundary></body>"#,
            )
            .expect("boundary with fallback should parse");
        let records = parser.into_fragment_records();
        let boundary = records["index.html"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Boundary(b)) => Some(b),
                _ => None,
            })
            .expect("start boundary fragment");
        assert!(boundary.deferrable);
        assert!(!boundary.fallback_fragment_id.is_empty());
        let fallback = records
            .get(&boundary.fallback_fragment_id)
            .expect("fallback record exists");
        assert!(!fallback.contains_boundary);
        assert!(fallback.fragments.iter().any(|f| matches!(
            f.fragment.as_ref(),
            Some(Fragment::Signal(sig)) if sig.value == "placeholder"
        )));
    }

    #[test]
    fn boundary_in_foreign_svg_or_math_is_rejected_at_compile_time() {
        for html in [
            r#"<body><svg><boundary name="chart"><rect /></boundary></svg></body>"#,
            r#"<body><math><boundary name="eq"><mi>x</mi></boundary></math></body>"#,
        ] {
            let err = HtmlParser::new()
                .parse("index.html", html)
                .expect_err("foreign namespace boundary must fail");
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::BOUNDARY_CROSSES_SCOPE));
        }
    }

    #[test]
    fn boundary_defer_or_fallback_inside_shadow_root_is_rejected_at_compile_time() {
        // Direct inside declarative shadowrootmode in entry:
        for html in [
            r#"<body><div><template shadowrootmode="open"><boundary name="a" defer><p>x</p></boundary></template></div></body>"#,
            r#"<body><div><template shadowrootmode="open"><boundary name="a"><fallback>loading</fallback><p>x</p></boundary></template></div></body>"#,
        ] {
            let err = HtmlParser::new()
                .parse("index.html", html)
                .expect_err("deferrable boundary in ShadowRoot must fail");
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::BOUNDARY_NOT_DEFERRABLE));
        }

        // Direct inside Shadow DOM component:
        let mut shadow_parser = HtmlParser::new();
        shadow_parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "shadow-shell",
                html_content: r#"<boundary name="slow"><fallback>loading</fallback><p>done</p></boundary>"#,
                css_content: None,
                is_client_owned: false,
                script_path: None,
            })
            .unwrap();
        let err = shadow_parser
            .parse("index.html", "<body><shadow-shell></shadow-shell></body>")
            .expect_err("fallback in Shadow DOM component must fail");
        assert!(matches!(
            err,
            ParserError::Template(diag) if diag.error_code() == Some(codes::BOUNDARY_NOT_DEFERRABLE)
        ));

        // Transitive Light DOM component rendered inside a Shadow DOM component:
        let mut transitive_parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        transitive_parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "light-inner",
                html_content: r#"<boundary name="slow" defer><p>done</p></boundary>"#,
                css_content: None,
                is_client_owned: false,
                script_path: None,
            })
            .unwrap();
        transitive_parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "shadow-outer",
                html_content: r#"<template shadowrootmode="open"><light-inner></light-inner></template>"#,
                css_content: None,
                is_client_owned: false,
                script_path: None,
            })
            .unwrap();
        let err = transitive_parser
            .parse("index.html", "<body><shadow-outer></shadow-outer></body>")
            .expect_err("transitively shadow-enclosed defer boundary must fail");
        assert!(matches!(
            err,
            ParserError::Template(diag) if diag.error_code() == Some(codes::BOUNDARY_NOT_DEFERRABLE)
        ));

        // Light DOM component with `<fallback>` and `defer` compiles as deferrable:
        let mut light_fallback_parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        light_fallback_parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "light-shell",
                html_content: r#"<boundary name="slow" defer><fallback><div class="skel">loading</div></fallback><p>done</p></boundary>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        light_fallback_parser
            .parse("index.html", "<body><light-shell></light-shell></body>")
            .expect("defer + fallback inside Light DOM component template must parse");
        let light_fallback_records = light_fallback_parser.into_fragment_records();
        let light_fallback_boundary = light_fallback_records["light-shell"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Boundary(b)) => Some(b),
                _ => None,
            })
            .expect("boundary in light-shell");
        assert!(light_fallback_boundary.deferrable);
        assert!(!light_fallback_boundary.fallback_fragment_id.is_empty());

        // Plain `<boundary>` inside a Light DOM component template and an entry-document
        // `<boundary>` wrapping a Light DOM component both compile as `deferrable == true`:
        let mut light_parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        light_parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "light-shell",
                html_content: r#"<boundary name="inline-slot"><p>{{greeting}}</p></boundary>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        light_parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "light-card",
                html_content: r#"<p>{{title}}</p>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        light_parser
            .parse(
                "index.html",
                r#"<body><light-shell></light-shell><boundary name="entry-slot"><fallback>loading</fallback><light-card></light-card></boundary></body>"#,
            )
            .expect("Light DOM component boundary + entry-level deferred Light DOM boundary must parse");
        let records = light_parser.into_fragment_records();
        let component_boundary = records["light-shell"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Boundary(b)) => Some(b),
                _ => None,
            })
            .expect("boundary in light-shell");
        assert!(component_boundary.deferrable);
        let entry_boundary = records["index.html"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Boundary(b)) => Some(b),
                _ => None,
            })
            .expect("boundary in index.html");
        assert!(entry_boundary.deferrable);
        assert!(!entry_boundary.fallback_fragment_id.is_empty());
    }

    #[test]
    fn routed_light_dom_shell_outlet_propagates_boundary_and_deferrability() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "app-shell",
                html_content: r#"<div class="shell"><header>{{appTitle}}</header><main><outlet /></main></div>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "home-page",
                html_content: r#"<section><boundary name="suggestions" defer><fallback><p>Loading...</p></fallback><div class="items">{{items}}</div></boundary></section>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        parser
            .parse(
                "index.html",
                r#"<body><route path="/" component="app-shell"><route path="/" component="home-page" exact></route></route></body>"#,
            )
            .expect("routed Light DOM shell + outlet + deferred boundary must parse");
        let records = parser.into_fragment_records();
        assert!(
            records["app-shell"].contains_boundary,
            "layout shell hosting <outlet /> for boundary-bearing child route must set contains_boundary"
        );
        assert!(records["home-page"].contains_boundary);
        let boundary = records["home-page"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Boundary(b)) => Some(b),
                _ => None,
            })
            .expect("boundary in home-page");
        assert!(boundary.deferrable);
        assert!(!boundary.fallback_fragment_id.is_empty());

        // Transitive Shadow DOM shell mounting a Light DOM child via <outlet /> must still fail:
        let mut shadow_outlet = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        shadow_outlet
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "shadow-layout",
                html_content: r#"<template shadowrootmode="open"><main><outlet /></main></template>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        shadow_outlet
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "light-route",
                html_content: r#"<boundary name="slow" defer><p>done</p></boundary>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        let err = shadow_outlet
            .parse(
                "index.html",
                r#"<body><route path="/" component="shadow-layout"><route path="/" component="light-route" exact></route></route></body>"#,
            )
            .expect_err("deferred boundary mounted inside Shadow DOM outlet must fail");
        assert!(matches!(
            err,
            ParserError::Template(diag) if diag.error_code() == Some(codes::BOUNDARY_NOT_DEFERRABLE)
        ));

        // A shell `<boundary>` wrapping `<outlet />` when a mounted child route
        // also declares a `<boundary>` must fail at compile time with `nested-boundary`:
        let mut nested_outlet = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        nested_outlet
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "outer-shell",
                html_content: r#"<boundary name="outer"><main><outlet /></main></boundary>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        nested_outlet
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "inner-route",
                html_content: r#"<boundary name="inner" defer><p>done</p></boundary>"#,
                css_content: None,
                is_client_owned: true,
                script_path: None,
            })
            .unwrap();
        let err = nested_outlet
            .parse(
                "index.html",
                r#"<body><route path="/" component="outer-shell"><route path="/" component="inner-route" exact></route></route></body>"#,
            )
            .expect_err("shell boundary wrapping an outlet whose child declares a boundary must fail");
        assert!(matches!(
            err,
            ParserError::Template(diag) if diag.error_code() == Some(codes::NESTED_BOUNDARY)
        ));
    }

    #[test]
    fn invalid_boundary_fallback_and_attributes_return_diagnostics() {
        for (html, expected_code) in [
            (
                r#"<body><fallback>orphan</fallback></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><div><fallback>nested</fallback></div></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><fallback>1</fallback><fallback>2</fallback></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><fallback class="x">1</fallback></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><fallback><test-card></test-card></fallback><p>x</p></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><fallback><route path="/x" component="test-card" /></fallback><p>x</p></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><fallback><outlet /></fallback><p>x</p></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a"><fallback><if condition="{{show}}" lazy><p>y</p></if></fallback><p>x</p></boundary></body>"#,
                codes::INVALID_BOUNDARY_FALLBACK,
            ),
            (
                r#"<body><boundary name="a" defer="nope"><p>x</p></boundary></body>"#,
                codes::INVALID_BOUNDARY_ATTRIBUTE,
            ),
            (
                r#"<body><boundary name="a" unknown="1"><p>x</p></boundary></body>"#,
                codes::INVALID_BOUNDARY_ATTRIBUTE,
            ),
        ] {
            let mut parser = HtmlParser::new();
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration {
                    tag_name: "test-card",
                    html_content: "<p>Card</p>",
                    css_content: None,
                    is_client_owned: false,
                    script_path: None,
                })
                .unwrap();
            let err = parser
                .parse("index.html", html)
                .expect_err(&format!("expected err for {html}"));
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic for {html}, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(expected_code), "for {html}");
        }
    }

    #[test]
    fn streaming_style_sources_exclude_opaque_html_placements() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            css_strategy: CssStrategy::Style,
            ..Default::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration {
                tag_name: "test-card",
                html_content: "<p>Card</p>",
                css_content: None,
                is_client_owned: false,
                script_path: None,
            })
            .unwrap();
        parser
            .parse(
                "index.html",
                concat!(
                    "<body><boundary name=\"cards\">",
                    "<template id=\"sample\"><div><test-card></test-card></div></template>",
                    "<svg><foreignObject><test-card></test-card></foreignObject></svg>",
                    "<select><test-card></test-card></select>",
                    "<div><test-card></test-card></div>",
                    "</boundary></body>",
                ),
            )
            .unwrap();
        let records = parser.into_fragment_records();
        let placements: Vec<_> = records["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Component(component)) => Some(component.streaming_style_source),
                _ => None,
            })
            .collect();
        assert_eq!(placements, [false, false, false, true]);
    }

    #[test]
    fn streaming_style_sources_exclude_opaque_routes_outlets_and_noscript_slotted_children() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            css_strategy: CssStrategy::Style,
            ..Default::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "test-card",
                "<p>Card</p>",
                None,
                false,
            ))
            .unwrap();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "slot-host",
                "<div><slot></slot></div>",
                None,
                false,
            ))
            .unwrap();
        parser
            .parse(
                "index.html",
                concat!(
                    "<body>",
                    r#"<template id="inert"><route path="/a" component="test-card"></route><outlet></outlet></template>"#,
                    r#"<route path="/b" component="test-card"></route><outlet></outlet>"#,
                    "<noscript><slot-host><test-card></test-card></slot-host></noscript>",
                    "<slot-host><test-card></test-card></slot-host>",
                    "</body>",
                ),
            )
            .unwrap();
        let records = parser.into_fragment_records();
        let entry = &records["index.html"].fragments;

        let route_flags: Vec<_> = entry
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Route(route)) => {
                    Some((route.path.as_str(), route.streaming_style_source))
                }
                _ => None,
            })
            .collect();
        assert_eq!(route_flags, [("/a", false), ("/b", true)]);

        let outlet_flags: Vec<_> = entry
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Outlet(outlet)) => Some(outlet.streaming_style_source),
                _ => None,
            })
            .collect();
        assert_eq!(outlet_flags, [false, true]);

        let components: Vec<_> = entry
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Component(c)) => {
                    Some((c.fragment_id.as_str(), c.streaming_style_source))
                }
                _ => None,
            })
            .collect();
        // `<noscript><slot-host><test-card></test-card></slot-host></noscript>`
        // followed by ordinary `<slot-host><test-card></test-card></slot-host>`.
        assert_eq!(
            components,
            [
                ("slot-host", false),
                ("test-card", false),
                ("slot-host", true),
                ("test-card", true),
            ],
            "slotted component child inside <noscript> must inherit opaque style-source scope"
        );
    }

    #[test]
    fn streaming_style_sources_exclude_reused_repeat_bodies() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            css_strategy: CssStrategy::Style,
            ..Default::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "test-card",
                "<p>Card</p>",
                None,
                false,
            ))
            .unwrap();
        parser
            .parse(
                "index.html",
                concat!(
                    r#"<body><boundary name="cards">"#,
                    r#"<for id="cards" each="item in empty"><test-card></test-card></for>"#,
                    r#"<template id="sample"><for id="cards" each="item in populated" /></template>"#,
                    "<test-card></test-card></boundary></body>",
                ),
            )
            .unwrap();
        let records = parser.into_fragment_records();
        let entry = &records["index.html"].fragments;
        let loop_ids: Vec<_> = entry
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::ForLoop(repeat)) => Some(repeat.fragment_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(loop_ids.len(), 2);
        assert_eq!(loop_ids[0], loop_ids[1]);
        let is_source = |fragments: &[WebUIFragment]| {
            fragments
                .iter()
                .find_map(|fragment| match fragment.fragment.as_ref() {
                    Some(Fragment::Component(component)) => Some(component.streaming_style_source),
                    _ => None,
                })
                .unwrap()
        };
        assert!(!is_source(&records[loop_ids[0]].fragments));
        assert!(is_source(entry));
    }

    #[test]
    fn authored_raw_bindings_cannot_forge_structural_signals() {
        let html = concat!(
            "<html><head></head><body>",
            "{{{head_start}}}{{{head_end}}}{{{body_start}}}{{{body_end}}}",
            "</body></html>",
        );
        let (fragments, _) = parse_and_get_fragments(html);
        let raw_signals: Vec<&str> = fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(Fragment::Signal(signal)) if signal.raw => Some(signal.value.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(
            raw_signals,
            [
                "}}}webui:head_start",
                "}}}webui:head_end",
                "}}}webui:body_start",
                "head_start",
                "head_end",
                "body_start",
                "body_end",
                "}}}webui:body_end",
            ]
        );

        // Colon-delimited structural signal lookalikes are rejected outright at parse time.
        for forged in [
            "{{{boundary_start:0}}}",
            "{{{boundary_end:0}}}",
            "{{{streaming_root:forged}}}",
        ] {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", &format!("<div>{forged}</div>"))
                .expect_err("forged colon-delimited structural signal must fail explicitly");
            let ParserError::Template(diag) = err else {
                panic!("expected template diagnostic, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::INVALID_BINDING_EXPRESSION));
        }
    }

    #[test]
    fn authored_webui_hydrate_errors_at_top_level() {
        for tag in ["webui-hydrate", "WEBUI-HYDRATE", "WebUi-HyDrAtE"] {
            let mut parser = HtmlParser::new();
            let html = format!("<div><{tag}></{tag}></div>");
            let err = parser
                .parse("index.html", &html)
                .expect_err("an authored <webui-hydrate> must error in any ASCII casing");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::AUTHORED_WEBUI_HYDRATE));
        }
    }

    #[test]
    fn authored_webui_hydrate_errors_inside_route() {
        for tag in ["webui-hydrate", "WEBUI-HYDRATE", "WebUi-HyDrAtE"] {
            let mut parser = HtmlParser::new();
            let html = format!(r#"<route path="/" component="home"><{tag}></{tag}></route>"#);
            let err = parser
                .parse("index.html", &html)
                .expect_err("an authored <webui-hydrate> inside <route> must error");
            let ParserError::Template(diag) = err else {
                panic!("expected ParserError::Template, got {err:?}");
            };
            assert_eq!(diag.error_code(), Some(codes::AUTHORED_WEBUI_HYDRATE));
        }
    }

    #[test]
    fn boundary_directive_remains_case_sensitive() {
        let (fragments, _) =
            parse_and_get_fragments(r#"<WEBUI-BOUNDARY name="ordinary"><p>x</p></WEBUI-BOUNDARY>"#);

        assert_fragments!(
            fragments,
            [raw(
                r#"<WEBUI-BOUNDARY name="ordinary"><p>x</p></WEBUI-BOUNDARY>"#
            ),]
        );
    }

    #[test]
    fn templates_without_webui_boundary_are_unaffected() {
        // Regression: ordinary templates with no `<boundary>` directive
        // must parse exactly as before — no boundary signals, no behavior
        // change for the non-streaming path.
        let html = r#"<div><my-counter count="{{count}}"></my-counter></div>"#;
        let (fragments, _) = parse_and_get_fragments(html);

        assert_fragments!(
            fragments,
            [
                raw("<div><my-counter"),
                attr("count", "count"),
                raw("></my-counter></div>"),
            ]
        );
    }

    #[test]
    fn test_fail_with_invalid_markup() {
        // Port of: 'should fail with invalid markup'
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", "<div><span></div></span>");

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unclosed <span> tag")
        ));
    }

    #[test]
    fn test_complex_raw_text_page() {
        // Port of: 'should process a complex raw text page with DOCTYPE,
        // meta tags, styles, and scripts'
        let html = concat!(
            "<!DOCTYPE html>",
            "<html lang=\"en\">",
            "<head>",
            "<meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">",
            "<title>Complex Page</title>",
            "<style>body { margin: 0; padding: 0; } h1 { color: blue; }</style>",
            "<link rel=\"stylesheet\" href=\"styles.css\">",
            "</head>",
            "<body>",
            "<h1>Hello World</h1>",
            "<script type=\"module\" src=\"./app.js\"></script>",
            "</body>",
            "</html>",
        );
        let (fragments, _) = parse_and_get_fragments(html);

        // Should have: raw(DOCTYPE+<head>), head_start, raw(head content),
        // head_end, raw(</head><body>), body_start, raw(body content),
        // body_end, raw(</body></html>)
        assert!(
            fragments.len() >= 9,
            "Expected at least 9 fragments, got {}",
            fragments.len()
        );

        // First fragment: DOCTYPE through the opening <head> tag
        assert!(
            matches!(fragments[0].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("<!DOCTYPE html>") && raw.value.ends_with("<head>")),
            "First fragment should contain DOCTYPE and end with <head>, got: {:?}",
            fragments[0]
        );

        // head_start signal
        assert!(
            matches!(fragments[1].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("head_start")),
            "Second fragment should be head_start signal"
        );

        // Head content (meta, title, style, link)
        assert!(
            matches!(fragments[2].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("<meta charset=\"utf-8\">") &&
                raw.value.contains("<meta name=\"viewport\"") &&
                raw.value.contains("<title>Complex Page</title>") &&
                raw.value.contains("<style>") &&
                raw.value.contains("body { margin: 0; padding: 0; }")),
            "Third fragment should contain all head content, got: {:?}",
            fragments[2]
        );

        // head_end signal
        assert!(
            matches!(fragments[3].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("head_end")),
            "Fourth fragment should be head_end signal"
        );

        // </head><body>
        assert!(
            matches!(fragments[4].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("</head>") && raw.value.ends_with("<body>")),
            "Fifth fragment should contain </head><body>"
        );

        // body_start signal
        assert!(
            matches!(fragments[5].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("body_start")),
            "Sixth fragment should be body_start signal"
        );

        // Body content (h1 and script)
        assert!(
            matches!(fragments[6].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("<h1>Hello World</h1>") &&
                raw.value.contains("<script")),
            "Seventh fragment should contain body content"
        );

        // body_end signal
        assert!(
            matches!(fragments[7].fragment.as_ref(), Some(Fragment::Signal(s)) if
                s.raw && s.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX) == Some("body_end")),
            "Eighth fragment should be body_end signal"
        );

        // Closing tags
        assert!(
            matches!(fragments[8].fragment.as_ref(), Some(Fragment::Raw(raw)) if
                raw.value.contains("</body>") && raw.value.contains("</html>")),
            "Ninth fragment should contain closing tags"
        );
    }

    // --- Binding count tests (with mock plugin) ---

    /// Mock plugin that records the binding attribute count for each element.
    struct BindingCountPlugin {
        counts: Vec<u32>,
    }

    impl BindingCountPlugin {
        fn new() -> Self {
            Self { counts: Vec::new() }
        }
    }

    impl crate::plugin::ParserPlugin for BindingCountPlugin {
        fn process_attribute(&mut self, context: AttributeContext<'_>) -> AttributeAction {
            let attr_name = context.name;
            if attr_name.starts_with('@') || attr_name == "f-ref" {
                AttributeAction::SkipAndCountBinding
            } else {
                AttributeAction::Keep
            }
        }

        fn finish_opening_tag(&mut self, context: ElementStartContext<'_>) -> Option<Vec<u8>> {
            let binding_attribute_count = context.binding_count;
            self.counts.push(binding_attribute_count);
            if binding_attribute_count > 0 {
                Some(binding_attribute_count.to_le_bytes().to_vec())
            } else {
                None
            }
        }
    }

    struct TemplateCapturePlugin {
        template: Option<String>,
        uses_shadow_dom: bool,
    }

    impl TemplateCapturePlugin {
        fn new() -> Self {
            Self {
                template: None,
                uses_shadow_dom: false,
            }
        }
    }

    impl crate::plugin::ParserPlugin for TemplateCapturePlugin {
        fn component_built(&mut self, context: ComponentBuildContext<'_>) -> Result<()> {
            self.template = Some(context.template.to_string());
            self.uses_shadow_dom = context.uses_shadow_dom;
            Ok(())
        }

        fn process_attribute(&mut self, context: AttributeContext<'_>) -> AttributeAction {
            let attr_name = context.name;
            if attr_name.starts_with('@') || attr_name == "f-ref" {
                AttributeAction::SkipAndCountBinding
            } else {
                AttributeAction::Keep
            }
        }

        fn finish(self: Box<Self>) -> Result<ParserPluginArtifacts> {
            match self.template {
                Some(template) => Ok(ParserPluginArtifacts::ComponentTemplates(vec![
                    crate::plugin::ComponentTemplateArtifact::template(
                        "todo-app".to_string(),
                        template,
                        self.uses_shadow_dom,
                    ),
                ])),
                None => Ok(ParserPluginArtifacts::None),
            }
        }
    }

    #[test]
    fn parser_passes_user_template_root_attrs_to_plugin_without_css_modules() {
        let mut parser = HtmlParser::with_plugin_options(
            Box::new(TemplateCapturePlugin::new()),
            CssStrategy::Link,
        );
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "todo-app",
                r#"<template shadowrootmode="open" @toggle-item="{onToggleItem($e)}" @delete-item="{onDeleteItem($e)}" f-ref="{root}"><div>items</div></template>"#,
                Some(":host { display: block; }"),
             true,))
            .expect("register todo-app");

        parser
            .parse("index.html", "<todo-app></todo-app>")
            .expect("parse failed");

        let artifacts = parser.take_plugin_artifacts().expect("artifacts");
        let ParserPluginArtifacts::ComponentTemplates(templates) = artifacts else {
            panic!("expected captured component template");
        };
        let template = &templates[0].template;

        assert!(
            template.contains(r#"shadowrootmode="open""#),
            "parser must pass dev-authored root template attrs to plugins, got: {template}"
        );
        assert!(
            template.contains(r#"@toggle-item="{onToggleItem($e)}""#),
            "parser must pass dev-authored root event attrs to plugins, got: {template}"
        );
        assert!(
            template.contains(r#"@delete-item="{onDeleteItem($e)}""#),
            "parser must pass dev-authored root event attrs to plugins, got: {template}"
        );
        assert!(
            template.contains(r#"f-ref="{root}""#),
            "parser must pass dev-authored root FAST attrs to plugins, got: {template}"
        );
        assert!(
            !template.contains("shadowrootadoptedstylesheets"),
            "link CSS must not add CSS module adoption attrs, got: {template}"
        );
    }

    #[test]
    fn test_component_static_attrs_not_counted_as_bindings() {
        let mut parser = HtmlParser::with_plugin(Box::new(BindingCountPlugin::new()));
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-btn",
                r#"<template shadowrootmode="open"><button><slot></slot></button></template>"#,
                None,
                true,
            ))
            .expect("register");

        // All attributes are static — binding count should be 0
        let html = r#"<my-btn class="primary" title="Click me">Go</my-btn>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok());

        let records = parser.into_fragment_records();

        // No Plugin fragment should appear (binding count = 0)
        let frags = &records["index.html"].fragments;
        let plugin_count = frags
            .iter()
            .filter(|f| matches!(f.fragment.as_ref(), Some(Fragment::Plugin(_))))
            .count();
        assert_eq!(
            plugin_count, 0,
            "Static-only component attributes should not emit a Plugin fragment"
        );
    }

    #[test]
    fn test_component_mixed_static_and_dynamic_attrs_binding_count() {
        let mut parser = HtmlParser::with_plugin(Box::new(BindingCountPlugin::new()));
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-btn",
                r#"<template shadowrootmode="open"><button><slot></slot></button></template>"#,
                None,
                true,
            ))
            .expect("register");

        // 2 static, 1 dynamic, 1 skipped-with-plugin (@click) — only dynamic + skipped counted
        let html = r#"<my-btn class="primary" title="Submit" appearance="{{look}}" @click="{go}">Go</my-btn>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok());

        let records = parser.into_fragment_records();
        let frags = &records["index.html"].fragments;

        let plugin_frags: Vec<_> = frags
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Plugin(p)) => Some(&p.data),
                _ => None,
            })
            .collect();
        assert_eq!(plugin_frags.len(), 1);
        let count = u32::from_le_bytes([
            plugin_frags[0][0],
            plugin_frags[0][1],
            plugin_frags[0][2],
            plugin_frags[0][3],
        ]);
        // 1 dynamic (appearance) + 1 skipped-but-counted (@click) = 2
        assert_eq!(
            count, 2,
            "Binding count should include dynamic + plugin-skipped attrs, not static"
        );
    }

    #[test]
    fn test_component_only_skipped_plugin_attrs_counted() {
        let mut parser = HtmlParser::with_plugin(Box::new(BindingCountPlugin::new()));
        parser
            .component_registry
            .register_component(ComponentRegistration::new(
                "my-btn",
                r#"<template shadowrootmode="open"><button><slot></slot></button></template>"#,
                None,
                true,
            ))
            .expect("register");

        // Only plugin-skipped attrs (@click, f-ref) plus static — only skipped counted
        let html = r#"<my-btn title="Hello" @click="{go}" f-ref="{btn}">Go</my-btn>"#;
        let result = parser.parse("index.html", html);
        assert!(result.is_ok());

        let records = parser.into_fragment_records();
        let frags = &records["index.html"].fragments;

        let plugin_frags: Vec<_> = frags
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Plugin(p)) => Some(&p.data),
                _ => None,
            })
            .collect();
        assert_eq!(plugin_frags.len(), 1);
        let count = u32::from_le_bytes([
            plugin_frags[0][0],
            plugin_frags[0][1],
            plugin_frags[0][2],
            plugin_frags[0][3],
        ]);
        // @click + f-ref = 2, title is static = not counted
        assert_eq!(
            count, 2,
            "Only plugin-skipped attrs should be counted, not static title"
        );
    }

    // ── Comment stripping tests ──────────────────────────────────────

    #[test]
    fn test_comment_handlebars_signal_is_stripped() {
        let mut parser = HtmlParser::new();
        let html = "<!--{{tokens}}-->";
        parser.parse("test.html", html).expect("parse failed");
        let records = parser.into_fragment_records();

        assert_stream!(records, "test.html", []);
    }

    #[test]
    fn test_comment_with_surrounding_content_is_stripped() {
        let mut parser = HtmlParser::new();
        let html = "<div><!--{{tokens}}--></div>";
        parser.parse("test.html", html).expect("parse failed");
        let records = parser.into_fragment_records();

        assert_stream!(records, "test.html", [raw("<div></div>")]);
    }

    #[test]
    fn test_component_template_unterminated_comment_returns_error() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "x-bad",
                "<span>ok</span><!-- missing close",
                None,
                true,
            ))
            .expect("register failed");

        let result = parser.parse("index.html", "<x-bad></x-bad>");

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unterminated HTML comment")
        ));
    }

    #[test]
    fn test_webui_plugin_strips_component_comments_before_metadata() {
        let mut parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "x-bleed",
                r#"<!-- {{path}} @click="{bad()}" ?hidden="{{bad}}" --><div>hello</div>"#,
                None,
                true,
            ))
            .expect("register failed");

        parser
            .parse("index.html", "<x-bleed></x-bleed>")
            .expect("parse failed");

        let artifacts = parser.take_plugin_artifacts().unwrap();
        let ParserPluginArtifacts::ComponentTemplates(templates) = artifacts else {
            panic!("expected component templates");
        };
        let template = &templates[0].template_json;
        assert!(template.contains("<div>hello</div>"));
        assert!(!template.contains("{{path}}"));
        assert!(!template.contains("@click"));
        assert!(!template.contains("?hidden"));
        assert!(!template.contains("-->"));
    }

    #[test]
    fn test_webui_plugin_strips_component_style_line_comments_before_metadata() {
        let mut parser =
            HtmlParser::with_plugin(Box::new(crate::plugin::webui::WebUIParserPlugin::new()));
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "x-style",
                "<style>// {{ignored}}\n.x { color: red; }</style><div>hello</div>",
                None,
                true,
            ))
            .expect("register failed");

        parser
            .parse("index.html", "<x-style></x-style>")
            .expect("parse failed");

        let artifacts = parser.take_plugin_artifacts().unwrap();
        let ParserPluginArtifacts::ComponentTemplates(templates) = artifacts else {
            panic!("expected component templates");
        };
        let template = &templates[0].template_json;
        assert!(template.contains(".x { color: red; }"));
        assert!(!template.contains("ignored"));
        assert!(!template.contains("//"));
    }

    // ── Token collection tests ───────────────────────────────────────

    #[test]
    fn test_tokens_from_malformed_style_error_on_unclosed_var() {
        let mut parser = HtmlParser::new();
        let html = r#"<style>
            .bad { color: var(--dangling; }
            .ok { color: var(--valid); }
        </style>"#;
        let result = parser.parse("test.html", html);

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.error_code() == Some(codes::INVALID_CSS)
                && diag.to_string().contains("Unterminated CSS var() call")
        ));
    }

    #[test]
    fn test_token_requirements_preserve_fallback_chains() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(":host { color: var(--token-a, var(--token-b, var(--token-c), true)); }"),
                true,
            ))
            .expect("register failed");

        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");
        let analysis = parser.token_analysis();

        assert_eq!(analysis.fallback_chains.len(), 1);
        assert_eq!(
            analysis.fallback_chains[0].tokens,
            vec!["token-a", "token-b", "token-c"]
        );
        assert!(!analysis.fallback_chains[0].has_literal_fallback);
    }

    #[test]
    fn test_token_requirements_remove_locally_defined_candidates_from_fallback_chain() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(
                    ":host { --token-a: red; --foo-bar: var(--token-a, var(--token-b, var(--token-c), true)); }",
                ),
             true,))
            .expect("register failed");

        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");
        let analysis = parser.token_analysis();

        assert_eq!(analysis.protocol_tokens, vec!["token-b", "token-c"]);
        assert_eq!(analysis.fallback_chains.len(), 1);
        assert_eq!(
            analysis.fallback_chains[0].tokens,
            vec!["token-b", "token-c"]
        );
    }

    #[test]
    fn test_token_analysis_theme_validation_reports_missing_unresolved_token() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(
                    ":host { --token-a: red; --foo-bar: var(--token-a, var(--token-b, var(--token-c), true)); }",
                ),
             true,))
            .expect("register failed");
        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");

        let analysis = parser.token_analysis();
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([(
                "light".to_string(),
                HashMap::from([("token-b".to_string(), "green".to_string())]),
            )]),
        };

        let Err(ParserError::Template(diagnostic)) = analysis.validate_theme_tokens(&theme) else {
            panic!("missing --token-c in the theme must fail parser validation");
        };
        assert_eq!(diagnostic.error_code(), Some(codes::MISSING_THEME_TOKEN));
        // The help is concise: a typo suggestion plus the local-definition
        // escape hatch — it does not restate "add --token-c to theme".
        let help = diagnostic.help_text().expect("help text");
        assert!(help.contains("did you mean --token-b?"), "help: {help}");
        assert!(help.contains("define it locally"), "help: {help}");
        assert!(!help.contains("add --token"), "help: {help}");
    }

    #[test]
    fn test_token_analysis_literal_fallback_token_exempt_from_theme_validation() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(":host { color: var(--brand, #000); }"),
                true,
            ))
            .expect("register failed");
        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");

        let analysis = parser.token_analysis();
        // The token is still hoisted so the runtime resolves it when a theme
        // does provide it.
        assert_eq!(analysis.protocol_tokens, vec!["brand"]);

        // A theme without `--brand` must NOT fail the build: the CSS literal
        // fallback (`#000`) already provides a value.
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        };
        analysis
            .validate_theme_tokens(&theme)
            .expect("literal fallback must exempt --brand from theme validation");
    }

    #[test]
    fn test_token_analysis_mixed_literal_and_bare_usage_requires_token() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                // One usage has a literal fallback, the other does not. The
                // bare `var(--brand)` makes the token genuinely required.
                Some(":host { color: var(--brand, #000); background: var(--brand); }"),
                true,
            ))
            .expect("register failed");
        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");

        let analysis = parser.token_analysis();
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        };

        let Err(ParserError::Template(diagnostic)) = analysis.validate_theme_tokens(&theme) else {
            panic!("a bare var(--brand) usage must require --brand in the theme");
        };
        assert_eq!(diagnostic.error_code(), Some(codes::MISSING_THEME_TOKEN));
        assert!(diagnostic.to_string().contains("--brand"));
    }

    #[test]
    fn test_unthemed_literal_fallback_tokens_flags_only_literal_only_absent_tokens() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(
                    ":host { \
                       color: var(--colr-brand, #000); \
                       border: var(--present, 1px); \
                       margin: var(--required); \
                     }",
                ),
                true,
            ))
            .expect("register failed");
        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");

        let analysis = parser.token_analysis();
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([(
                "light".to_string(),
                HashMap::from([
                    ("present".to_string(), "2px".to_string()),
                    ("required".to_string(), "8px".to_string()),
                ]),
            )]),
        };

        // `colr-brand`: literal-only and absent from every theme → warned.
        // `present`: literal-only but defined in the theme → not warned.
        // `required`: has no literal fallback → a validation concern, not a warning.
        assert_eq!(
            analysis.unthemed_literal_fallback_tokens(&theme),
            vec!["colr-brand".to_string()]
        );
    }

    #[test]
    fn test_theme_diagnostics_locate_surviving_selector_usage() {
        for fallback in ["", ", red"] {
            let css = format!(
                "/* removed */.scope {{ --accent: red; }}\n.scope span {{ color: var(--accent{fallback}); }}\n/* removed */.footer {{\n  color: var(--accent{fallback});\n}}",
            );
            let mut parser = HtmlParser::new();
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(
                    "my-card",
                    "<span>Card</span>",
                    Some(&css),
                    true,
                ))
                .unwrap();
            parser.parse("index.html", "<my-card></my-card>").unwrap();
            let analysis = parser.token_analysis();
            let theme = webui_tokens::TokenFile {
                themes: HashMap::from([("light".to_string(), HashMap::new())]),
            };
            let diagnostic = if fallback.is_empty() {
                let Err(ParserError::Template(diagnostic)) = analysis.validate_theme_tokens(&theme)
                else {
                    panic!("uncovered selector must require a theme token");
                };
                assert_eq!(diagnostic.error_code(), Some(codes::MISSING_THEME_TOKEN));
                *diagnostic
            } else {
                let mut warnings = analysis.theme_token_warnings(&theme);
                assert_eq!(warnings.len(), 1);
                warnings.remove(0)
            };
            assert_eq!(diagnostic.position_line_column(), Some((4, 14)));
        }
    }

    #[test]
    fn test_token_location_skips_fallback_strings_and_comments() {
        let css =
            r#".footer { color: var(--outer, fn("--accent", var(/* --accent */ --accent))); }"#;
        let start = css.find("var(").unwrap();
        let expected = css.rfind("--accent").unwrap();
        let (line, column, _) = locate_css_token(css, "accent", start).unwrap();
        assert_eq!((line, column), (1, expected + 1));
    }

    #[test]
    fn test_theme_token_error_reports_location_and_suggestion() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                ":host {\n  color: var(--color-neutral-2000);\n}".into(),
                true,
            ))
            .expect("register failed");
        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");

        let analysis = parser.token_analysis();
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([(
                "dark".to_string(),
                HashMap::from([("color-neutral-200".to_string(), "#222".to_string())]),
            )]),
        };

        let Err(ParserError::Template(diag)) = analysis.validate_theme_tokens(&theme) else {
            panic!("missing --color-neutral-2000 must fail validation");
        };
        assert_eq!(diag.error_code(), Some(codes::MISSING_THEME_TOKEN));
        // File + line:column, like other authoring diagnostics.
        let location = diag.location().expect("a source location");
        assert!(
            location.contains("my-card.css:2:14"),
            "location: {location}"
        );
        // Snippet shows the offending CSS line.
        assert!(
            diag.snippet_text()
                .is_some_and(|s| s.contains("--color-neutral-2000")),
            "snippet: {:?}",
            diag.snippet_text()
        );
        // Did-you-mean from the theme's own tokens.
        assert!(
            diag.help_text()
                .is_some_and(|h| h.contains("did you mean --color-neutral-200?")),
            "help: {:?}",
            diag.help_text()
        );
    }

    #[test]
    fn test_theme_token_warning_reports_location_and_suggestion() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                ":host {\n  color: var(--colr-brand, #000);\n}".into(),
                true,
            ))
            .expect("register failed");
        parser
            .parse("test.html", "<my-card></my-card>")
            .expect("parse failed");

        let analysis = parser.token_analysis();
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([(
                "light".to_string(),
                HashMap::from([("color-brand".to_string(), "#abc".to_string())]),
            )]),
        };

        let warnings = analysis.theme_token_warnings(&theme);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        let body = warnings[0].body();
        assert!(body.contains("my-card.css:2:"), "warning: {body}");
        assert!(body.contains("--colr-brand"), "warning: {body}");
        assert!(
            body.contains("did you mean --color-brand?"),
            "warning: {body}"
        );
    }

    #[test]
    fn test_tokens_from_malformed_component_css_error_on_unclosed_var() {
        let mut parser = HtmlParser::new();
        let result =
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(
                    "my-card",
                    "<div>Card</div>",
                    Some(".bad { color: var(--dangling; } .ok { color: var(--valid); }"),
                    true,
                ));

        assert!(matches!(result, Err(ParserError::Css(message)) if
            message.contains("Unterminated CSS var() call")
        ));
    }

    #[test]
    fn test_tokens_merged_from_style_and_components() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-widget",
                "<div>Widget</div>",
                Some(".w { padding: var(--spacingM); }"),
                true,
            ))
            .expect("register failed");

        let html = r#"<style>.root { color: var(--textColor); }</style><my-widget></my-widget>"#;
        parser.parse("test.html", html).expect("parse failed");
        let tokens = parser.take_tokens();

        assert_eq!(tokens, vec!["spacingM", "textColor"]);
    }

    #[test]
    fn test_tokens_deduplicated() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-btn",
                "<button>B</button>",
                Some(".b { color: var(--shared); }"),
                true,
            ))
            .expect("register failed");

        let html = r#"<style>.x { color: var(--shared); }</style><my-btn></my-btn>"#;
        parser.parse("test.html", html).expect("parse failed");
        let tokens = parser.take_tokens();

        assert_eq!(tokens, vec!["shared"]);
    }

    #[test]
    fn test_tokens_empty_when_no_vars() {
        let mut parser = HtmlParser::new();
        let html = "<div>Hello</div>";
        parser.parse("test.html", html).expect("parse failed");
        let tokens = parser.take_tokens();

        assert!(tokens.is_empty());
    }

    #[test]
    fn test_tokens_exclude_locally_defined_in_component() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(":host { --local: 5px; width: var(--external); }"),
                true,
            ))
            .expect("register failed");

        let html = "<my-card></my-card>";
        parser.parse("test.html", html).expect("parse failed");
        let tokens = parser.take_tokens();

        assert_eq!(tokens, vec!["external"]);
    }

    #[test]
    fn test_tokens_exclude_entry_root_definitions() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-btn",
                "<button>B</button>",
                Some(".b { color: var(--color-primary); border-radius: var(--radius-m); }"),
                true,
            ))
            .expect("register failed");

        // Entry HTML defines --color-primary and --radius-m in :root
        // Components use them — they should NOT appear in hoisted tokens
        let html = r#"<style>
            :root {
                --color-primary: #0078d4;
                --radius-m: 6px;
            }
            body { color: var(--color-primary); }
        </style>
        <my-btn></my-btn>"#;
        parser.parse("test.html", html).expect("parse failed");
        let tokens = parser.take_tokens();

        // Both tokens are defined in entry :root, so neither should be hoisted
        assert!(
            tokens.is_empty(),
            "Tokens defined in entry :root should be excluded: {tokens:?}"
        );
    }

    #[test]
    fn test_tokens_entry_defs_exclude_but_external_kept() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>Card</div>",
                Some(".c { color: var(--color-primary); margin: var(--external-spacing); }"),
                true,
            ))
            .expect("register failed");

        // Entry defines --color-primary but NOT --external-spacing
        let html = r#"<style>
            :root { --color-primary: #0078d4; }
        </style>
        <my-card></my-card>"#;
        parser.parse("test.html", html).expect("parse failed");
        let tokens = parser.take_tokens();

        // Only --external-spacing should be hoisted (not defined in entry)
        assert_eq!(tokens, vec!["external-spacing"]);
    }

    // ── Route parsing tests ─────────────────────────────────────────────

    #[test]
    fn test_parse_route_requires_component() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/old" />"#;
        let result = parser.parse("test.html", html);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_multiple_routes() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/" component="app-layout" />
            <route path="/dashboard" component="dash-page" exact />
            <route path="/contacts" component="contacts-page" exact />"#;
        parser.parse("test.html", html).expect("parse failed");

        let records = parser.into_fragment_records();
        let frags = &records["test.html"].fragments;
        assert_eq!(frags.len(), 3);
        // All should be Fragment::Route
        for frag in frags {
            assert!(matches!(
                frag.fragment.as_ref(),
                Some(web_ui_fragment::Fragment::Route(_))
            ));
        }
    }

    #[test]
    fn test_parse_route_requires_component_with_body() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/error">
            <div class="error"><h1>Not Found</h1></div>
        </route>"#;
        let result = parser.parse("test.html", html);
        assert!(
            result.is_err(),
            "Route without component attribute should fail"
        );
    }

    #[test]
    fn test_parse_multiple_routes_with_fragments() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/" component="home-page" exact />
            <route path="/about" component="about-page" exact />
            <route path="/contact/:id" component="contact-page" />"#;
        parser.parse("test.html", html).expect("parse failed");

        let records = parser.into_fragment_records();
        let frags = &records["test.html"].fragments;
        assert_eq!(frags.len(), 3);

        // Verify individual routes
        if let Some(web_ui_fragment::Fragment::Route(r)) = frags[0].fragment.as_ref() {
            assert_eq!(r.path, "/");
        }
        if let Some(web_ui_fragment::Fragment::Route(r)) = frags[1].fragment.as_ref() {
            assert_eq!(r.path, "/about");
        }
        if let Some(web_ui_fragment::Fragment::Route(r)) = frags[2].fragment.as_ref() {
            assert_eq!(r.path, "/contact/:id");
        }
    }

    #[test]
    fn test_parse_route_with_query_allowlist() {
        let mut parser = HtmlParser::new();
        let html =
            r#"<route path="/compose" component="compose-page" query="action,to,subject" exact />"#;
        parser.parse("test.html", html).expect("parse failed");

        let records = parser.into_fragment_records();
        let frags = &records["test.html"].fragments;
        assert_eq!(frags.len(), 1);
        match frags[0].fragment.as_ref() {
            Some(web_ui_fragment::Fragment::Route(r)) => {
                assert_eq!(r.path, "/compose");
                assert_eq!(r.fragment_id, "compose-page");
                assert!(r.exact);
                assert_eq!(r.allowed_query, "action,to,subject");
            }
            other => panic!("expected Fragment::Route, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_route_without_query_has_empty_allowed_query() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/profile" component="profile-page" exact />"#;
        parser.parse("test.html", html).expect("parse failed");

        let records = parser.into_fragment_records();
        let frags = &records["test.html"].fragments;
        match frags[0].fragment.as_ref() {
            Some(web_ui_fragment::Fragment::Route(r)) => {
                assert!(r.allowed_query.is_empty());
            }
            other => panic!("expected Fragment::Route, got {:?}", other),
        }
    }

    #[test]
    fn test_route_body_rejects_malformed_non_route_html() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/" component="home-page"><div><span></div></route>"#;
        let result = parser.parse("test.html", html);

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unclosed <span> tag")
        ));
    }

    #[test]
    fn test_route_body_rejects_malformed_style_css() {
        let mut parser = HtmlParser::new();
        let html = r#"<route path="/" component="home-page"><style>.bad { color: var(--x; }</style></route>"#;
        let result = parser.parse("test.html", html);

        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.error_code() == Some(codes::INVALID_CSS)
                && diag.to_string().contains("Unterminated CSS var() call")
        ));
    }

    #[test]
    fn webui_outlet_brackets_route_output_without_wrapping_it() {
        let html = "<main><outlet /></main>";
        let mut parser = HtmlParser::with_plugin(Box::new(plugin::webui::WebUIParserPlugin::new()));
        parser.parse("test.html", html).expect("parse failed");
        let records = parser.into_fragment_records();
        let fragments = &records["test.html"].fragments;
        assert!(
            matches!(
                fragments.as_slice(),
                [
                    WebUIFragment { fragment: Some(web_ui_fragment::Fragment::Raw(before)) },
                    WebUIFragment { fragment: Some(web_ui_fragment::Fragment::Outlet(_)) },
                    WebUIFragment { fragment: Some(web_ui_fragment::Fragment::Raw(after)) },
                ] if before.value == "<main><!--wo-->" && after.value == "<!--/wo--></main>"
            ),
            "{fragments:?}"
        );
    }

    #[test]
    fn test_outlet_not_captured_by_for_loop() {
        let mut parser = HtmlParser::new();
        let html = r#"<template shadowrootmode="open">
  <ul>
    <for each="item in items">
      <li>{{item.name}}</li>
    </for>
  </ul>
  <main>
    <outlet />
  </main>
</template>"#;
        parser.parse("comp.html", html).expect("parse failed");

        let records = parser.into_fragment_records();
        let frags = &records["comp.html"].fragments;

        // The outlet should be a top-level fragment, NOT inside the for-loop's body
        let outlet_count = frags
            .iter()
            .filter(|f| {
                matches!(
                    f.fragment.as_ref(),
                    Some(web_ui_fragment::Fragment::Outlet(_))
                )
            })
            .count();
        assert_eq!(
            outlet_count, 1,
            "expected exactly 1 outlet in top-level fragments, got {outlet_count}"
        );

        // Verify outlet comes AFTER the raw "</ul>" text
        let outlet_idx = frags
            .iter()
            .position(|f| {
                matches!(
                    f.fragment.as_ref(),
                    Some(web_ui_fragment::Fragment::Outlet(_))
                )
            })
            .expect("no outlet found");
        let close_ul_idx = frags.iter().position(|f| match f.fragment.as_ref() {
            Some(web_ui_fragment::Fragment::Raw(r)) => r.value.contains("</ul>"),
            _ => false,
        });
        if let Some(ul_idx) = close_ul_idx {
            assert!(
                outlet_idx > ul_idx,
                "outlet (at {outlet_idx}) should come after </ul> (at {ul_idx})"
            );
        }
    }

    #[test]
    fn test_outlet_position_after_for_not_inside() {
        let mut parser = HtmlParser::new();
        let html = r#"<ul><for each="x in items"><li>ok</li></for></ul><outlet />"#;
        parser.parse("test.html", html).expect("parse failed");

        let records = parser.into_fragment_records();
        let frags = &records["test.html"].fragments;

        // Outlet should be its own fragment at top level
        let has_outlet = frags.iter().any(|f| {
            matches!(
                f.fragment.as_ref(),
                Some(web_ui_fragment::Fragment::Outlet(_))
            )
        });
        assert!(
            has_outlet,
            "outlet should be in top-level fragments: {frags:?}"
        );

        // The for-loop body should NOT contain the outlet
        let for_id = frags.iter().find_map(|f| match f.fragment.as_ref() {
            Some(web_ui_fragment::Fragment::ForLoop(fl)) => Some(fl.fragment_id.clone()),
            _ => None,
        });
        if let Some(id) = for_id {
            let for_frags = &records[&id].fragments;
            let outlet_in_for = for_frags.iter().any(|f| {
                matches!(
                    f.fragment.as_ref(),
                    Some(web_ui_fragment::Fragment::Outlet(_))
                )
            });
            assert!(
                !outlet_in_for,
                "outlet should NOT be inside for-loop body: {for_frags:?}"
            );
        }
    }

    #[test]
    fn mixed_and_excessive_condition_operators_emit_source_located_warnings() {
        let mut parser = HtmlParser::with_plugin(Box::new(plugin::webui::WebUIParserPlugin::new()));
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "site-header",
                "<header>\n  <if condition=\"a && b || c\"><span>bad</span></if>\n  <button ?disabled=\"{{f0 && f1 && f2 && f3 && f4 && f5 && f6}}\">Go</button>\n</header>",
                None,
                false,
            ))
            .expect("register component");
        parser
            .parse("index.html", "<body><site-header></site-header></body>")
            .expect("parse succeeds with advisories");

        let warnings = parser.take_warnings();
        assert_eq!(warnings.len(), 2, "warnings: {warnings:?}");
        assert_eq!(
            warnings[0].error_code(),
            Some(codes::UNSUPPORTED_CONDITION_OPERATORS)
        );
        assert_eq!(warnings[0].component_name(), Some("site-header"));
        assert!(warnings[0].position_line_column().is_some());
        assert_eq!(
            warnings[0].snippet_text(),
            Some("condition=\"a && b || c\"")
        );
        assert_eq!(
            warnings[1].error_code(),
            Some(codes::UNSUPPORTED_CONDITION_OPERATORS)
        );
        assert_eq!(warnings[1].component_name(), Some("site-header"));
        assert!(warnings[1].position_line_column().is_some());

        // Duplicate conditions and earlier text containing the same snippet must
        // each resolve to their respective authored element line numbers.
        let mut dup_parser =
            HtmlParser::with_plugin(Box::new(plugin::webui::WebUIParserPlugin::new()));
        dup_parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "dup-cond",
                "<section>\n  <p>condition=\"a && b || c\"</p>\n  <if condition=\"a && b || c\"><span>first</span></if>\n  <if condition=\"a && b || c\"><span>second</span></if>\n</section>",
                None,
                false,
            ))
            .expect("register dup component");
        dup_parser
            .parse("index.html", "<body><dup-cond></dup-cond></body>")
            .expect("parse dup component");
        let dup_warnings = dup_parser.take_warnings();
        assert_eq!(dup_warnings.len(), 2, "warnings: {dup_warnings:?}");
        assert_eq!(
            dup_warnings[0].position_line_column().map(|(l, _)| l),
            Some(3)
        );
        assert_eq!(
            dup_warnings[1].position_line_column().map(|(l, _)| l),
            Some(4)
        );
    }

    #[test]
    fn multiple_outlets_in_one_fragment_warn() {
        let mut parser = HtmlParser::new();
        let html = r#"<main><outlet /></main><aside><outlet /></aside>"#;
        parser.parse("test.html", html).expect("parse failed");

        let warnings = parser.take_warnings();
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert_eq!(warnings[0].severity(), Severity::Warning);
        assert_eq!(warnings[0].error_code(), Some(codes::MULTIPLE_OUTLETS));
        assert_eq!(warnings[0].component_name(), Some("test.html"));
        assert!(warnings[0].help_text().is_some());
    }

    #[test]
    fn multiple_outlets_across_nested_directives_warn() {
        for html in [
            r#"<if condition="show"><outlet /></if><outlet />"#,
            r#"<for each="item in items"><outlet /></for><outlet />"#,
        ] {
            let mut parser = HtmlParser::new();
            parser.parse("test.html", html).expect("parse failed");

            let warnings = parser.take_warnings();
            assert_eq!(warnings.len(), 1, "warnings for {html}: {warnings:?}");
            assert_eq!(warnings[0].error_code(), Some(codes::MULTIPLE_OUTLETS));
        }
    }

    #[test]
    fn test_style_comment_signal_with_spaces_emits_signal() {
        let mut parser = HtmlParser::new();
        let html = r#"<html><head><style>
:root {
    /* {{{tokens.light}}} */
}
</style></head><body></body></html>"#;

        let result = parser.parse("test.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style>\n:root {\n    "),
                raw_text_signal("tokens.light", true),
                raw("\n}\n</style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_style_comment_with_extra_text_is_stripped() {
        let mut parser = HtmlParser::new();
        let html = "<html><head><style>/* theme: {{token}} */</style></head><body></body></html>";

        let result = parser.parse("test.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style></style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_style_comment_with_multiple_signals_is_stripped() {
        let mut parser = HtmlParser::new();
        let html = "<html><head><style>/*{{a}}{{b}}*/</style></head><body></body></html>";

        let result = parser.parse("test.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style></style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_style_bare_handlebars_stays_raw() {
        let mut parser = HtmlParser::new();
        // Handlebars outside a CSS comment must NOT be parsed as signals.
        let html =
            "<html><head><style>body { color: {{textColor}}; }</style></head><body></body></html>";

        let result = parser.parse("test.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style>body { color: {{textColor}}; }</style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_style_mixed_css_and_comment_signal_emits_signal() {
        let mut parser = HtmlParser::new();
        let html = r#"<html><head><style>
  .a { color: red; }
  /*{{themeCss}}*/
  .b { color: blue; }
</style></head><body></body></html>"#;

        let result = parser.parse("test.html", html);
        assert!(result.is_ok(), "Parse error: {:?}", result.err());
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style>\n  .a { color: red; }\n  "),
                raw_text_signal("themeCss", false),
                raw("\n  .b { color: blue; }\n</style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_style_legal_comment_preserved_inline_by_default() {
        let mut parser = HtmlParser::new();
        let html = "<html><head><style>/*! @license MIT */ .x { color: red; } /* remove */</style></head><body></body></html>";

        parser.parse("test.html", html).expect("parse failed");
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style>/*! @license MIT */ .x { color: red; } </style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_style_legal_comments_none_strips_legal_comment() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            legal_comments: LegalComments::None,
            ..ParserOptions::default()
        });
        let html = "<html><head><style>/*! @license MIT */ .x { color: red; }</style></head><body></body></html>";

        parser.parse("test.html", html).expect("parse failed");
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style> .x { color: red; }</style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );
    }

    #[test]
    fn test_minify_inline_style_handles_signals_legal_comments_and_bare_braces() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            legal_comments: LegalComments::Inline,
            minify: true,
            ..ParserOptions::default()
        });
        let html = concat!(
            "<html><head>",
            "<style>/*! @license MIT */ /* strip */ :root { /*{{{tokens.light}}}*/ } </style>",
            "<style>:root { /*{{{tokens.light}}}*/ --a: 1; }</style>",
            "<style>body { color: /*{{color}}*/; content: \"/*{{literal}}*/\"; /* strip */ } .b { width: {{textColor}}; }</style>",
            "<style>/* only a comment */</style>",
            "</head><body></body></html>"
        );

        parser.parse("test.html", html).expect("parse failed");
        let fragment_records = parser.into_fragment_records();

        assert_stream!(
            fragment_records,
            "test.html",
            [
                raw("<html><head>"),
                structural_matcher("head_start"),
                raw("<style>/*! @license MIT */:root{"),
                raw_text_signal("tokens.light", true),
                raw("}</style><style>:root{"),
                raw_text_signal("tokens.light", true),
                raw("--a:1}</style><style>body{color:"),
                raw_text_signal("color", false),
                raw(";content:\"/*{{literal}}*/\"}.b{width:{{textColor}}}</style><style></style>"),
                structural_matcher("head_end"),
                raw("</head><body>"),
                structural_matcher("body_start"),
                structural_matcher("body_end"),
                raw("</body></html>"),
            ]
        );

        let mut no_legal_parser = HtmlParser::with_options(ParserOptions {
            legal_comments: LegalComments::None,
            minify: true,
            ..ParserOptions::default()
        });
        let legal_and_signal =
            "<style>/*! @license MIT */ :root { /*{{tokens}}*/ color: red; }</style>";
        no_legal_parser
            .parse("test.html", legal_and_signal)
            .expect("parse failed");
        let records = no_legal_parser.into_fragment_records();
        assert_stream!(
            records,
            "test.html",
            [
                raw("<style>:root{"),
                raw_text_signal("tokens", false),
                raw("color:red}</style>"),
            ]
        );
    }

    #[test]
    fn test_minify_preserves_original_line_column_for_style_and_component_css_diagnostics() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            minify: true,
            ..ParserOptions::default()
        });
        let html = "<style>\n.ok { color: red; }\n.broken { color: var(--unclosed;\n</style>";
        let err = parser
            .parse("index.html", html)
            .expect_err("unterminated var() must fail");
        let rendered = err.to_string();
        assert!(
            rendered.contains("line 3"),
            "diagnostic should reference original line 3, got:\n{rendered}"
        );

        let mut comp_parser = HtmlParser::with_options(ParserOptions {
            minify: true,
            ..ParserOptions::default()
        });
        comp_parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<template shadowrootmode=\"open\"><slot></slot></template>",
                Some("/* header */\n:host {\n  padding: 0.5rem;\n  color: var(--missing-token);\n}\n"),
                false,
            ))
            .expect("register component");
        comp_parser
            .parse("index.html", "<my-card></my-card>")
            .expect("parse component");
        let component = comp_parser
            .component_registry()
            .get("my-card")
            .expect("registered component");
        assert_eq!(
            component.css_content.as_deref(),
            Some(":host{color:var(--missing-token);padding:.5rem}")
        );
        let analysis = comp_parser.token_analysis();
        let theme = webui_tokens::TokenFile {
            themes: HashMap::from([("light".to_string(), HashMap::new())]),
        };
        let Err(ParserError::Template(diagnostic)) = analysis.validate_theme_tokens(&theme) else {
            panic!("missing --missing-token must fail theme validation");
        };
        let rendered_diag = diagnostic.to_string();
        assert!(
            rendered_diag.contains("my-card.css:4:")
                || rendered_diag.contains("my-card.css:3:"),
            "unresolved token diagnostic should keep original multi-line location, got:\n{rendered_diag}"
        );
        assert!(
            rendered_diag.contains("var(--missing-token)"),
            "unresolved token diagnostic should keep source snippet, got:\n{rendered_diag}"
        );
    }

    #[test]
    fn test_minify_component_client_template_inline_styles_for_webui_and_fast() {
        use crate::plugin::fast_v3::FastV3ParserPlugin;
        use crate::plugin::webui::WebUIParserPlugin;

        let html = "<template shadowrootmode=\"open\"><!-- drop --><style>/* strip */ .box { padding: 0px 0.5rem; color: /*{{accent}}*/; }</style><div class=\"box\">{{label}}</div></template>";
        let css = "/* banner */\n:host {\n  display: block;\n  gap: 0.5rem;\n}\n";

        let mut webui_parser = HtmlParser::with_plugin_options(
            Box::new(WebUIParserPlugin::new()),
            ParserOptions {
                css_strategy: CssStrategy::Style,
                minify: true,
                ..ParserOptions::default()
            },
        );
        webui_parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "mini-box",
                html,
                Some(css),
                false,
            ))
            .expect("register webui component");
        webui_parser
            .parse("index.html", "<mini-box></mini-box>")
            .expect("parse webui");
        assert_eq!(
            webui_parser
                .component_registry()
                .get("mini-box")
                .and_then(|c| c.css_content.as_deref()),
            Some(":host{display:block;gap:.5rem}")
        );
        let ParserPluginArtifacts::ComponentTemplates(templates) = webui_parser
            .take_plugin_artifacts()
            .expect("webui artifacts")
        else {
            panic!("expected component templates");
        };
        let artifact = templates
            .iter()
            .find(|t| t.tag_name == "mini-box")
            .expect("mini-box artifact");
        assert!(
            artifact.template_json.contains(".box{color:")
                && artifact.template_json.contains("padding:0 .5rem}")
                && !artifact.template_json.contains("/* strip */")
                && !artifact.template_json.contains("0.5rem"),
            "expected minified style inside WebUI client template JSON, got: {}",
            artifact.template_json
        );

        let fast_html = "<f-template name=\"fast-box\"><template shadowrootmode=\"open\"><!-- drop --><style>/* strip */ .box { padding: 0px 0.5rem; }</style><div>{{label}}</div></template></f-template>";
        let mut fast_parser = HtmlParser::with_plugin_options(
            Box::new(FastV3ParserPlugin::new()),
            ParserOptions {
                css_strategy: CssStrategy::Style,
                minify: true,
                ..ParserOptions::default()
            },
        );
        fast_parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "fast-box",
                fast_html,
                Some(css),
                false,
            ))
            .expect("register fast component");
        fast_parser
            .parse("index.html", "<fast-box></fast-box>")
            .expect("parse fast");
        let ParserPluginArtifacts::ComponentTemplates(fast_templates) =
            fast_parser.take_plugin_artifacts().expect("fast artifacts")
        else {
            panic!("expected fast templates");
        };
        let fast_artifact = fast_templates
            .iter()
            .find(|t| t.tag_name == "fast-box")
            .expect("fast-box artifact");
        assert!(
            fast_artifact
                .template
                .contains("<style>.box{padding:0 .5rem}</style>"),
            "expected minified inline style inside FAST artifact, got: {}",
            fast_artifact.template
        );
        assert!(
            fast_artifact
                .template
                .contains("<style>:host{display:block;gap:.5rem}</style>"),
            "expected minified injected component CSS inside FAST artifact, got: {}",
            fast_artifact.template
        );
    }

    #[test]
    fn test_minify_light_dom_still_rejects_shadow_only_selectors() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            minify: true,
            ..ParserOptions::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "light-card",
                "<div>hi</div>",
                Some("/* c */ :host { color: red; }"),
                false,
            ))
            .expect("register light component");
        let err = parser
            .parse("index.html", "<light-card></light-card>")
            .expect_err("Light DOM must reject :host even when minified");
        let ParserError::Template(diag) = err else {
            panic!("expected diagnostic error, got {err:?}");
        };
        assert_eq!(diag.error_code(), Some(codes::UNSUPPORTED_LIGHT_CSS));
    }

    #[test]
    fn test_unclosed_style_element_returns_error() {
        let mut parser = HtmlParser::new();
        let result = parser.parse("index.html", "<style>.x { color: red; ");
        assert!(matches!(result, Err(ParserError::Template(diag)) if
            diag.to_string().contains("unclosed <style> tag")
        ));
    }

    #[test]
    fn test_text_with_binding_after_void_element() {
        // Text nodes containing {{binding}} after void elements like <br>
        // must be preserved. Regression test for content being dropped.
        let (fragments, _) = parse_and_get_fragments(
            "Part A: {{value1}}<button>Click</button><br>Part B: {{value2}}<button>Click2</button>",
        );
        assert_fragments!(
            fragments,
            [
                raw("Part A: "),
                signal("value1"),
                raw("<button>Click</button><br>Part B: "),
                signal("value2"),
                raw("<button>Click2</button>"),
            ]
        );
    }

    #[test]
    fn test_i18n_text_messages_and_canonical_sorted_args() {
        use webui_protocol::i18n::{MessageArg, MessageValue};

        let html = r#"<p>{{@key}} | {{@downloads.remove item.name}} | {{@title "a }} \"b\""}} | {{@files 2}} | {{@results query=term count=n}}</p>"#;
        let (fragments, _) = parse_and_get_fragments(html);
        let messages: Vec<&webui_protocol::i18n::MessageUse> = fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Message(m)) => Some(m.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0].key, "key");
        assert!(messages[0].args.is_empty());

        assert_eq!(messages[1].key, "downloads.remove");
        assert_eq!(
            messages[1].args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Path("item.name".into()),
            }]
        );

        assert_eq!(messages[2].key, "title");
        assert_eq!(
            messages[2].args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text(r#"a }} "b""#.into()),
            }]
        );

        assert_eq!(messages[3].key, "files");
        assert_eq!(
            messages[3].args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Number("2".into()),
            }]
        );

        assert_eq!(messages[4].key, "results");
        assert_eq!(
            messages[4].args,
            vec![
                MessageArg {
                    name: "count".into(),
                    value: MessageValue::Path("n".into()),
                },
                MessageArg {
                    name: "query".into(),
                    value: MessageValue::Path("term".into()),
                },
            ]
        );
    }

    #[test]
    fn test_i18n_allowed_text_attributes_emit_template_fragments() {
        let html = r#"<input title="{{@save}}" aria-label="{{@prefix}}: {{user.name}}" aria-description="{{@desc 'a }} b'}}" placeholder="{{@search.placeholder}}" alt="{{@img.alt}}" label="{{@field.label}}" />"#;
        let mut parser = HtmlParser::new();
        parser
            .parse("index.html", html)
            .expect("allowed inert text attrs should parse");
        let records = parser.into_fragment_records();
        let entry = &records.get("index.html").expect("entry record").fragments;

        let attr_frags: Vec<&WebUIFragmentAttribute> = entry
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Attribute(a)) => Some(a.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(attr_frags.len(), 6);
        for attr in &attr_frags {
            assert!(
                !attr.template.is_empty() && attr.value.is_empty(),
                "localized attribute `{}` must emit an attribute template, not a signal",
                attr.name
            );
            let tmpl = &records
                .get(&attr.template)
                .expect("attr template")
                .fragments;
            assert!(
                tmpl.iter()
                    .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Message(_)))),
                "template for `{}` must contain Fragment::Message",
                attr.name
            );
        }

        // Verify mixed aria-label keeps Message + Raw + Signal
        let aria_label = attr_frags
            .iter()
            .find(|a| a.name == "aria-label")
            .expect("aria-label attr");
        let aria_parts = &records
            .get(&aria_label.template)
            .expect("aria-label template")
            .fragments;
        assert_eq!(aria_parts.len(), 3);
        assert!(matches!(
            aria_parts[0].fragment.as_ref(),
            Some(Fragment::Message(m)) if m.key == "prefix"
        ));
        assert!(matches!(
            aria_parts[1].fragment.as_ref(),
            Some(Fragment::Raw(r)) if r.value == ": "
        ));
        assert!(matches!(
            aria_parts[2].fragment.as_ref(),
            Some(Fragment::Signal(s)) if s.value == "user.name"
        ));
    }

    #[test]
    fn test_i18n_component_whole_value_allowed_attr_emits_template_message() {
        let mut parser = HtmlParser::new();
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "my-card",
                "<div>{{title}}</div>",
                None,
                false,
            ))
            .expect("register component");
        parser
            .parse(
                "index.html",
                r#"<my-card title="{{@card.title}}"></my-card>"#,
            )
            .expect("component allowed localized attr should parse");
        let records = parser.into_fragment_records();
        let entry = &records.get("index.html").expect("entry").fragments;
        let attr = entry
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Attribute(a)) if a.name == "title" => Some(a.as_ref()),
                _ => None,
            })
            .expect("title attribute");
        assert!(attr.attr_start);
        assert!(!attr.template.is_empty());
        assert!(attr.value.is_empty());
        let tmpl = &records
            .get(&attr.template)
            .expect("attr template")
            .fragments;
        assert!(matches!(
            tmpl.first().and_then(|f| f.fragment.as_ref()),
            Some(Fragment::Message(m)) if m.key == "card.title"
        ));
    }

    #[test]
    fn test_i18n_title_element_text_allowed() {
        let html = "<html><head><title>{{@page.title}}</title></head><body></body></html>";
        let (fragments, _) = parse_and_get_fragments(html);
        assert!(fragments.iter().any(|f| matches!(
            f.fragment.as_ref(),
            Some(Fragment::Message(m)) if m.key == "page.title"
        )));
    }

    #[test]
    fn test_i18n_rejects_disallowed_contexts() {
        let disallowed = [
            "<div>{{{@raw.html}}}</div>",
            "<script>const x = \"{{@script.msg}}\";</script>",
            "<style>body::after { content: \"{{@style.msg}}\"; }</style>",
            "<style>/* {{@style.comment}} */</style>",
            "<xmp>{{@xmp.msg}}</xmp>",
            r#"<button onclick="{{@event.msg}}"></button>"#,
            r#"<button @click="{{@event.msg}}"></button>"#,
            r#"<a href="{{@url.msg}}"></a>"#,
            r#"<a href="https://example.com/{{@url.path}}"></a>"#,
            r#"<img src="{{@img.src}}" />"#,
            r#"<form action="{{@form.action}}"></form>"#,
            r#"<div style="{{@css.val}}"></div>"#,
            r#"<div class="{{@css.cls}}"></div>"#,
            r#"<div data-label="{{@data.val}}"></div>"#,
            r#"<button ?disabled="{{@flag.val}}"></button>"#,
            r#"<input :value="{{@prop.val}}" />"#,
            r#"<my-card :data="{{@prop.val}}"></my-card>"#,
        ];

        for html in disallowed {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", html)
                .expect_err(&format!("expected disallowed i18n context to fail: {html}"));
            let ParserError::Template(diag) = err else {
                panic!("expected Template diagnostic for `{html}`, got {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(codes::UNSUPPORTED_MESSAGE_CONTEXT),
                "wrong diagnostic code for `{html}`: {diag}"
            );
            assert!(diag.help_text().is_some(), "missing help for `{html}`");
            assert!(
                diag.position_line_column().is_some(),
                "missing location for `{html}`"
            );
            assert!(
                diag.snippet_text().is_some(),
                "missing snippet for `{html}`"
            );
        }
    }

    #[test]
    fn test_i18n_rejects_malformed_markers_with_location() {
        let malformed = [
            "<div>\n  {{@}}\n</div>",
            "<div>\n  {{@\"quoted\"}}\n</div>",
            "<div>\n  {{@key a b}}\n</div>",
            "<div>\n  {{@key a b=c}}\n</div>",
            "<div>\n  {{@key a=x a=y}}\n</div>",
            "<div>\n  {{@key \"unclosed}}\n</div>",
            "<div>\n  {{@key a+b}}\n</div>",
            "<button\n  title=\"{{@key a=}}\"\n></button>",
        ];

        for html in malformed {
            let mut parser = HtmlParser::new();
            let err = parser
                .parse("index.html", html)
                .expect_err(&format!("expected malformed marker to fail: {html}"));
            let ParserError::Template(diag) = err else {
                panic!("expected Template diagnostic for `{html}`, got {err:?}");
            };
            assert_eq!(
                diag.error_code(),
                Some(codes::INVALID_MESSAGE_EXPRESSION),
                "wrong code for `{html}`: {diag}"
            );
            assert!(diag.help_text().is_some(), "missing help for `{html}`");
            assert_eq!(
                diag.position_line_column().map(|(line, _)| line),
                Some(2),
                "expected line 2 for `{html}`, got {diag}"
            );
        }
    }

    #[test]
    fn test_i18n_rejects_unsupported_legacy_plugins() {
        use crate::plugin::fast_v2::FastV2ParserPlugin;
        use crate::plugin::fast_v3::FastV3ParserPlugin;

        for html in [
            "<div>{{@hello}}</div>",
            r#"<button title="{{@save}}"></button>"#,
        ] {
            let mut fast2 = HtmlParser::with_plugin(Box::new(FastV2ParserPlugin::new()));
            let err2 = fast2
                .parse("index.html", html)
                .expect_err("FAST v2 must reject {{@key}}");
            assert!(
                matches!(err2, ParserError::Template(ref d) if d.error_code() == Some(codes::UNSUPPORTED_MESSAGE_PLUGIN)),
                "unexpected FAST v2 error: {err2:?}"
            );

            let mut fast3 = HtmlParser::with_plugin(Box::new(FastV3ParserPlugin::new()));
            let err3 = fast3
                .parse("index.html", html)
                .expect_err("FAST v3 must reject {{@key}}");
            assert!(
                matches!(err3, ParserError::Template(ref d) if d.error_code() == Some(codes::UNSUPPORTED_MESSAGE_PLUGIN)),
                "unexpected FAST v3 error: {err3:?}"
            );
        }
    }

    #[test]
    fn test_i18n_w_inline_preserves_static_and_lexical_prop_isolation() {
        use webui_protocol::i18n::{MessageArg, MessageValue};

        let mut parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..ParserOptions::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "i18n-badge",
                r#"<template w-inline><span title="{{@badge.tip label}}">{{@badge.body who=who tag=unpassed}}</span></template>"#,
                None,
                false,
            ))
            .expect("register w-inline fragment");

        // Caller passes static `label="New"`, dynamic `who="{{current.name}}"`, and
        // omits `unpassed` (even if caller state had `unpassed`, lexical isolation
        // must rewrite it to empty text literal `""`).
        parser
            .parse(
                "index.html",
                r#"<i18n-badge label="New" who="{{current.name}}"></i18n-badge>"#,
            )
            .expect("w-inline i18n expansion should succeed");
        let records = parser.into_fragment_records();
        let entry = &records.get("index.html").expect("entry").fragments;

        // Check attribute template on expanded <span>
        let title_attr = entry
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Attribute(a)) if a.name == "title" => Some(a.as_ref()),
                _ => None,
            })
            .expect("title attr template");
        let title_tmpl = &records
            .get(&title_attr.template)
            .expect("title tmpl")
            .fragments;
        let Some(Fragment::Message(tip_msg)) = title_tmpl.first().and_then(|f| f.fragment.as_ref())
        else {
            panic!("expected Message in title attr, got {title_tmpl:?}");
        };
        assert_eq!(tip_msg.key, "badge.tip");
        assert_eq!(
            tip_msg.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text("New".into()),
            }]
        );

        // Check body message: `who` rewritten to `current.name`, `tag` isolated to `""`
        let body_msg = entry
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Message(m)) if m.key == "badge.body" => Some(m.as_ref()),
                _ => None,
            })
            .expect("badge.body message");
        assert_eq!(
            body_msg.args,
            vec![
                MessageArg {
                    name: "tag".into(),
                    value: MessageValue::Text(String::new()),
                },
                MessageArg {
                    name: "who".into(),
                    value: MessageValue::Path("current.name".into()),
                },
            ]
        );
    }

    #[test]
    fn test_i18n_auto_inlining_skips_localized_leaves_and_call_sites() {
        let mut parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..ParserOptions::default()
        });
        parser.set_inline_scriptless_light_dom(true);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "loc-leaf",
                "<span>{{@leaf.label}}</span>",
                None,
                false,
            ))
            .expect("register loc-leaf");
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "plain-leaf",
                "<span>{{title}}</span>",
                None,
                false,
            ))
            .expect("register plain-leaf");
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "app-host",
                r#"<div><loc-leaf></loc-leaf><plain-leaf title="{{@caller.title}}"></plain-leaf></div>"#,
                None,
                false,
            ))
            .expect("register app-host");

        parser
            .parse("index.html", "<app-host></app-host>")
            .expect("parse with auto-inlining enabled");
        let records = parser.into_fragment_records();
        let host = &records.get("app-host").expect("app-host record").fragments;
        let component_refs: Vec<&str> = host
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Component(c)) => Some(c.fragment_id.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            component_refs.contains(&"loc-leaf"),
            "localized leaf must not be auto-inlined, refs: {component_refs:?}"
        );
        assert!(
            component_refs.contains(&"plain-leaf"),
            "call site with localized attribute must not be auto-inlined, refs: {component_refs:?}"
        );
    }

    #[test]
    fn test_i18n_multibyte_unicode_diagnostics_do_not_panic() {
        let long_unicode = "é".repeat(60);

        let text_html = format!("<div>{{{{@ab \"{long_unicode}}}}}</div>");
        let mut parser = HtmlParser::new();
        let err = parser
            .parse("index.html", &text_html)
            .expect_err("unterminated unicode quote must fail");
        match err {
            ParserError::Template(diag) => {
                assert_eq!(diag.error_code(), Some(codes::INVALID_MESSAGE_EXPRESSION));
                assert!(diag.snippet_text().is_some());
            }
            other => panic!("expected Template diagnostic, got {other:?}"),
        }

        let style_html =
            format!("<style>body::after {{ content: \"{{{{@ab '{long_unicode}'}}}}\"; }}</style>");
        let mut style_parser = HtmlParser::new();
        let style_err = style_parser
            .parse("index.html", &style_html)
            .expect_err("unicode message in <style> must fail");
        match style_err {
            ParserError::Template(diag) => {
                assert_eq!(diag.error_code(), Some(codes::UNSUPPORTED_MESSAGE_CONTEXT));
                assert!(diag.snippet_text().is_some());
            }
            other => panic!("expected Template diagnostic, got {other:?}"),
        }
    }

    #[test]
    fn test_i18n_w_inline_html_sensitive_and_enclosing_quote_literals() {
        use webui_protocol::i18n::{MessageArg, MessageValue};

        let mut parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..ParserOptions::default()
        });
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "i18n-hint",
                r#"<template w-inline><span title="{{@hint label}}" aria-label='{{@hint2 label2}}'>{{@body text}}</span></template>"#,
                None,
                false,
            ))
            .expect("register w-inline fragment");

        let caller = r#"<i18n-hint label='He said "OK" &lt; &amp; &gt; a }} b' label2="It's &lt;fine&gt; &amp; a }} b" text='5 &lt; 10 &amp; "quoted" a }} b'></i18n-hint>"#;
        parser
            .parse("index.html", caller)
            .expect("w-inline HTML-sensitive literals should parse cleanly");
        let records = parser.into_fragment_records();
        let entry = &records.get("index.html").expect("entry").fragments;

        let title_attr = entry
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Attribute(a)) if a.name == "title" => Some(a.as_ref()),
                _ => None,
            })
            .expect("title attr template");
        let title_tmpl = &records
            .get(&title_attr.template)
            .expect("title tmpl")
            .fragments;
        let Some(Fragment::Message(title_msg)) =
            title_tmpl.first().and_then(|f| f.fragment.as_ref())
        else {
            panic!("expected Message in title attr, got {title_tmpl:?}");
        };
        assert_eq!(
            title_msg.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text(r#"He said "OK" < & > a }} b"#.into()),
            }]
        );

        let aria_attr = entry
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Attribute(a)) if a.name == "aria-label" => Some(a.as_ref()),
                _ => None,
            })
            .expect("aria-label attr template");
        let aria_tmpl = &records
            .get(&aria_attr.template)
            .expect("aria tmpl")
            .fragments;
        let Some(Fragment::Message(aria_msg)) = aria_tmpl.first().and_then(|f| f.fragment.as_ref())
        else {
            panic!("expected Message in aria-label attr, got {aria_tmpl:?}");
        };
        assert_eq!(
            aria_msg.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text("It's <fine> & a }} b".into()),
            }]
        );

        let body_msg = entry
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Message(m)) if m.key == "body" => Some(m.as_ref()),
                _ => None,
            })
            .expect("body message");
        assert_eq!(
            body_msg.args,
            vec![MessageArg {
                name: String::new(),
                value: MessageValue::Text(r#"5 < 10 & "quoted" a }} b"#.into()),
            }]
        );
    }
}
