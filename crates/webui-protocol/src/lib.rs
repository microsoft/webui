// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WebUI Protocol implementation.
//!
//! This crate defines the protocol used by the WebUI framework for cross-platform
//! representation of UI components and templates. Types are generated directly
//! from `proto/webui.proto` using prost for optimal runtime performance —
//! no conversion layer between domain types and protobuf types.

use prost::Message;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use thiserror::Error;

/// Shared zero-allocation HTML5 byte scanner primitives.
pub mod html_scan;

/// Plugin-specific protocol helpers for framework hydration metadata.
pub mod plugin;

/// Bundler-neutral state-projection manifest contract.
#[cfg(feature = "projection-manifest")]
pub mod projection_manifest;

mod asset_base;
/// Attribute-name ↔ property-name mapping for irregular HTML attributes.
pub mod attrs;
pub use asset_base::{validate_asset_base, AssetBaseError, AssetBaseProblem};
mod lazy;
pub use lazy::{lazy_block_id, lazy_fragment_id};
pub mod style_filename;
pub use style_filename::{
    ambiguous_component_stylesheet_message, conflicting_component_stylesheets_message,
    css_strategy_for_template_paths, parse_component_style_filename, COMPONENT_STYLE_SUFFIXES,
};

#[cfg(any(feature = "content-identity", feature = "projection-manifest"))]
mod build_hash;
#[cfg(feature = "content-identity")]
mod content_identity;

/// Generated protobuf types from `proto/webui.proto`.
pub mod proto {
    include!("gen_webui.rs");
}

// Re-export all generated types at the crate root.
pub use plugin::FastElementData;
pub use plugin::WebUIElementData;
pub use proto::*;

/// Canonical static base stylesheet shared across compiler, SSR, and browser
/// runtime for virtualized `<for>` loops.
pub const VIRTUAL_BASE_CSS: &str = concat!(
    "[data-wv-spacer]{display:block;block-size:0;margin:0;padding:0;border:0;",
    "list-style:none;pointer-events:none;user-select:none;contain:strict}",
    "tr[data-wv-spacer]{display:table-row;contain:none}",
    "tr[data-wv-spacer]>td{padding:0;border:0}",
    "tr[data-wv-spacer]>td:empty{line-height:0}",
    "[data-wv-probe]{position:fixed;inset:0;visibility:hidden;pointer-events:none;border:0;padding:0;margin:0;contain:strict}",
    "[data-wv-spacer^=\"grid-\"]{grid-column:1 / -1}",
    "[data-wv-sticky]{position:sticky;inset-block-start:0;z-index:1}",
    ":has(>[data-wv-spacer]){overflow-anchor:none}",
    "table:has(>tbody>tr[data-wv-spacer]){table-layout:fixed}",
);

// Type aliases preserving the `WebUI` naming convention.
// prost generates `WebUi*` from the proto `WebUI*` messages.
pub type WebUIProtocol = WebUiProtocol;
pub type WebUIFragment = WebUiFragment;
pub type WebUIFragmentRaw = WebUiFragmentRaw;
pub type WebUIFragmentComponent = WebUiFragmentComponent;
pub type WebUIFragmentFor = WebUiFragmentFor;
pub type WebUIFragmentSignal = WebUiFragmentSignal;
pub type WebUIFragmentIf = WebUiFragmentIf;
pub type WebUIFragmentAttribute = WebUiFragmentAttribute;
pub type WebUIFragmentPlugin = WebUiFragmentPlugin;
pub type WebUIFragmentRoute = WebUiFragmentRoute;
pub type WebUIFragmentOutlet = WebUiFragmentOutlet;
pub type WebUIFragmentBoundary = WebUiFragmentBoundary;
pub type ComponentData = proto::ComponentData;
pub type ComponentStyleClosure = proto::ComponentStyleClosure;
pub type StyleChunk = proto::StyleChunk;

/// Borrowed client payload for a component template or a hostless template section.
pub struct ClientTemplatePayload<'a> {
    /// Canonical resource identity.
    pub id: &'a str,
    /// JSON-safe metadata, when emitted by the selected compiler plugin.
    pub metadata: &'a str,
    /// Non-WebUI template markup for legacy plugin payloads.
    pub legacy_html: &'a str,
}

/// A mapping of unique fragment identifiers to their corresponding fragment lists.
pub type WebUIFragmentRecords = HashMap<String, FragmentList>;

/// Host-only render state namespace. Never project this key into client state.
pub const STATE_INJECT_KEY: &str = "$webui";

impl ClientFragmentData {
    /// Combine this body's template-read keys with its owner's authored state contract.
    ///
    /// A lazy body keeps the existing owner; it does not introduce an
    /// independent component state boundary. Unproven authored state stays full.
    pub fn inherit_owner_state(&mut self, owner: &ComponentData) {
        match StateProjectionMode::try_from(owner.hydration_mode) {
            Ok(StateProjectionMode::None | StateProjectionMode::Keys) => {
                self.state_keys.extend(owner.hydration_keys.iter().cloned());
                self.state_keys.sort_unstable();
                self.state_keys.dedup();
                self.state_mode = Some(if self.state_keys.is_empty() {
                    StateProjectionMode::None as i32
                } else {
                    StateProjectionMode::Keys as i32
                });
            }
            Ok(StateProjectionMode::All) | Err(_) => {
                self.state_mode = Some(StateProjectionMode::All as i32);
                self.state_keys.clear();
            }
        }
    }
}

impl WebUiProtocol {
    /// Discard build-time read plans that cannot contribute to projected hydration.
    /// Plans whose roots only constrain a root selected by another component are
    /// retained while any component selects that root; dead constrain-only roots
    /// are pruned.
    pub fn retain_projected_read_plans(&mut self) {
        let mut selected = HashSet::new();
        for (owner, plan) in &self.hydration_reads {
            let Some(component) = self.components.get(owner) else {
                continue;
            };
            if component.hydration_mode == StateProjectionMode::All as i32 {
                continue;
            }
            for root in &plan.roots {
                if root.reaches_event
                    && root.key != STATE_INJECT_KEY
                    && component.hydration_keys.binary_search(&root.key).is_err()
                    && !selected.contains(&root.key)
                {
                    selected.insert(root.key.clone());
                }
            }
        }
        self.hydration_reads.retain(|_, plan| {
            plan.roots.retain(|root| selected.contains(&root.key));
            !plan.roots.is_empty()
        });
        self.hydration_reads.shrink_to_fit();
    }
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    #[error("Protocol validation error: {0}")]
    Validation(String),
}

pub type Result<T> = std::result::Result<T, ProtocolError>;

// ── Display implementations ─────────────────────────────────────────────

impl fmt::Display for ComparisonOperator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ComparisonOperator::GreaterThan => write!(f, ">"),
            ComparisonOperator::LessThan => write!(f, "<"),
            ComparisonOperator::Equal => write!(f, "=="),
            ComparisonOperator::NotEqual => write!(f, "!="),
            ComparisonOperator::GreaterThanOrEqual => write!(f, ">="),
            ComparisonOperator::LessThanOrEqual => write!(f, "<="),
            ComparisonOperator::Unspecified => write!(f, "?"),
        }
    }
}

impl fmt::Display for LogicalOperator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogicalOperator::And => write!(f, "&&"),
            LogicalOperator::Or => write!(f, "||"),
            LogicalOperator::Unspecified => write!(f, "?"),
        }
    }
}

impl fmt::Display for ConditionExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.expr {
            Some(condition_expr::Expr::Identifier(id)) => write!(f, "{}", id.value),
            Some(condition_expr::Expr::Predicate(pred)) => {
                let op = ComparisonOperator::try_from(pred.operator)
                    .unwrap_or(ComparisonOperator::Unspecified);
                write!(f, "{} {} {}", pred.left, op, pred.right)
            }
            Some(condition_expr::Expr::Not(not)) => match &not.condition {
                Some(inner) => write!(f, "!({})", inner),
                None => write!(f, "!(?)"),
            },
            Some(condition_expr::Expr::Compound(compound)) => {
                let op =
                    LogicalOperator::try_from(compound.op).unwrap_or(LogicalOperator::Unspecified);
                let left_str = compound
                    .left
                    .as_ref()
                    .map(|l| l.to_string())
                    .unwrap_or_else(|| "?".to_string());
                let right_str = compound
                    .right
                    .as_ref()
                    .map(|r| r.to_string())
                    .unwrap_or_else(|| "?".to_string());
                write!(f, "({} {} {})", left_str, op, right_str)
            }
            None => write!(f, "<empty>"),
        }
    }
}

// ── Convenience constructors ────────────────────────────────────────────

impl WebUiFragment {
    /// Create a raw (static content) fragment.
    pub fn raw(value: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Raw(WebUiFragmentRaw {
                value: value.into(),
            })),
        }
    }

    /// Create a component fragment.
    pub fn component(fragment_id: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Component(
                WebUiFragmentComponent {
                    fragment_id: fragment_id.into(),
                    streaming_style_source: false,
                },
            )),
        }
    }

    /// Create a for-loop fragment.
    pub fn for_loop(
        item: impl Into<String>,
        collection: impl Into<String>,
        fragment_id: impl Into<String>,
    ) -> Self {
        Self::for_loop_with_virtual(item, collection, fragment_id, None)
    }

    /// Create a for-loop fragment with optional compile-time virtualization metadata.
    pub fn for_loop_with_virtual(
        item: impl Into<String>,
        collection: impl Into<String>,
        fragment_id: impl Into<String>,
        virtual_config: Option<VirtualRepeatConfig>,
    ) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::ForLoop(WebUiFragmentFor {
                item: item.into(),
                collection: collection.into(),
                fragment_id: fragment_id.into(),
                virtual_config: virtual_config.map(Box::new),
            })),
        }
    }

    /// Create a signal fragment.
    pub fn signal(value: impl Into<String>, raw: bool) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Signal(WebUiFragmentSignal {
                value: value.into(),
                raw,
                raw_text_context: false,
            })),
        }
    }

    /// Create a signal inside an HTML raw-text context such as `<style>`.
    ///
    /// `raw_text_context` is scoped to **marker ownership only**: it tells the
    /// handler that comment/text sibling markers cannot be inserted around this
    /// signal because they would be inert plain text in a raw-text/RCDATA
    /// element (`<script>`, `<style>`, `<xmp>`, `<title>`, `<textarea>`, ...).
    /// It does **not** change escaping. The rendered value still follows plain
    /// `raw` semantics: `raw = false` (`{{value}}`) HTML-encodes the value via
    /// `encode_safe`, `raw = true` (`{{{value}}}`) writes it verbatim.
    ///
    /// This distinction matters because HTML raw-text elements (`<script>`,
    /// `<style>`, `<xmp>`, `<iframe>`, `<noembed>`, `<noframes>`) never decode
    /// character references, unlike RCDATA elements (`<title>`, `<textarea>`)
    /// which do. Authors who bind a value that may contain `&`, `<`, `>`, or
    /// quotes inside a raw-text element must use the raw (`{{{value}}}`) form;
    /// otherwise the HTML-encoded entities (e.g. `&amp;`) are emitted as literal
    /// text and are never decoded back by the browser, corrupting the CSS/JS.
    /// The parser does not currently reject an escaped binding in these
    /// contexts — this is a known authoring footgun, not a parser bug.
    pub fn raw_text_signal(value: impl Into<String>, raw: bool) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Signal(WebUiFragmentSignal {
                value: value.into(),
                raw,
                raw_text_context: true,
            })),
        }
    }

    /// Create an if-condition fragment.
    pub fn if_cond(condition: ConditionExpr, fragment_id: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::IfCond(WebUiFragmentIf {
                condition: Some(condition),
                fragment_id: fragment_id.into(),
                lazy: false,
            })),
        }
    }

    /// Create a conditional boundary whose client resources are delivered on demand.
    #[must_use]
    pub fn lazy_if(condition: ConditionExpr, fragment_id: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::IfCond(WebUiFragmentIf {
                condition: Some(condition),
                fragment_id: fragment_id.into(),
                lazy: true,
            })),
        }
    }

    /// Create the start marker of an inline streaming boundary tape.
    ///
    /// The body fragments follow this marker in the same record and are closed
    /// by [`Self::boundary_end`] carrying the same `declaration_id`.
    pub fn boundary(
        declaration_id: u32,
        owner_fragment_id: impl Into<String>,
        name: impl Into<String>,
        key: Option<String>,
    ) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Boundary(Box::new(
                WebUiFragmentBoundary {
                    declaration_id,
                    owner_fragment_id: owner_fragment_id.into(),
                    name: name.into(),
                    key,
                    may_repeat: false,
                    fallback_fragment_id: String::new(),
                    deferrable: false,
                },
            ))),
        }
    }

    /// Create the compact end marker that closes an inline streaming boundary tape.
    #[must_use]
    pub const fn boundary_end(declaration_id: u32) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::BoundaryEnd(declaration_id)),
        }
    }

    /// Create a simple dynamic attribute fragment (value is a single signal name).
    pub fn attribute(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(
                WebUiFragmentAttribute {
                    name: name.into(),
                    value: value.into(),
                    ..Default::default()
                },
            )),
        }
    }

    /// Create a template attribute fragment (mixed static + dynamic content).
    pub fn attribute_template(name: impl Into<String>, template: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(
                WebUiFragmentAttribute {
                    name: name.into(),
                    template: template.into(),
                    ..Default::default()
                },
            )),
        }
    }

    /// Create a complex attribute fragment (:-prefixed).
    pub fn attribute_complex(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(
                WebUiFragmentAttribute {
                    name: name.into(),
                    value: value.into(),
                    complex: true,
                    ..Default::default()
                },
            )),
        }
    }

    /// Create a boolean attribute fragment (?-prefixed) with a condition tree.
    pub fn attribute_boolean(name: impl Into<String>, condition_tree: ConditionExpr) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(
                WebUiFragmentAttribute {
                    name: name.into(),
                    condition_tree: Some(condition_tree),
                    ..Default::default()
                },
            )),
        }
    }

    /// Create a plugin data fragment with opaque bytes.
    /// The data is passed through to the handler plugin without interpretation.
    pub fn plugin(data: Vec<u8>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Plugin(WebUiFragmentPlugin {
                data,
            })),
        }
    }

    /// Create a route fragment linking a URL path template to a fragment.
    pub fn route(path: impl Into<String>, fragment_id: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Route(WebUiFragmentRoute {
                path: path.into(),
                fragment_id: fragment_id.into(),
                keep_alive: false,
                ..Default::default()
            })),
        }
    }

    /// Create a route fragment from a pre-built `WebUiFragmentRoute`.
    pub fn route_from(route: WebUiFragmentRoute) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Route(route)),
        }
    }

    /// Create an outlet fragment.
    pub fn outlet() -> Self {
        Self::outlet_with_style_source(false)
    }

    /// Create an outlet fragment carrying its compiler-proven buffered style
    /// source eligibility.
    pub fn outlet_with_style_source(streaming_style_source: bool) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Outlet(WebUiFragmentOutlet {
                streaming_style_source,
            })),
        }
    }
}

impl ConditionExpr {
    /// Create an identifier condition.
    pub fn identifier(value: impl Into<String>) -> Self {
        Self {
            expr: Some(condition_expr::Expr::Identifier(IdentifierCondition {
                value: value.into(),
            })),
        }
    }

    /// Create a predicate condition.
    pub fn predicate(
        left: impl Into<String>,
        operator: ComparisonOperator,
        right: impl Into<String>,
    ) -> Self {
        Self {
            expr: Some(condition_expr::Expr::Predicate(Predicate {
                left: left.into(),
                operator: operator as i32,
                right: right.into(),
            })),
        }
    }

    /// Create a negation condition.
    pub fn negated(inner: ConditionExpr) -> Self {
        Self {
            expr: Some(condition_expr::Expr::Not(Box::new(NotCondition {
                condition: Some(Box::new(inner)),
            }))),
        }
    }

    /// Create a compound condition.
    pub fn compound(left: ConditionExpr, op: LogicalOperator, right: ConditionExpr) -> Self {
        Self {
            expr: Some(condition_expr::Expr::Compound(Box::new(
                CompoundCondition {
                    left: Some(Box::new(left)),
                    op: op as i32,
                    right: Some(Box::new(right)),
                },
            ))),
        }
    }
}

/// Right-hand operand of a template predicate, shared by compilation and SSR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PredicateOperand<'a> {
    Path(&'a str),
    String(&'a str),
    Bool(bool),
    Integer(i64),
    Float(f64),
    Invalid,
}

impl<'a> PredicateOperand<'a> {
    /// Classify an operand without allocating or changing its state path.
    #[must_use]
    pub fn classify(text: &'a str) -> Self {
        match text.as_bytes() {
            [quote @ (b'\'' | b'"'), .., end] if quote == end => {
                Self::String(&text[1..text.len() - 1])
            }
            [b'\'' | b'"', ..] => Self::Invalid,
            [b'0'..=b'9', ..] | [b'-', b'0'..=b'9', ..] => {
                if let Ok(value) = text.parse::<i64>() {
                    Self::Integer(value)
                } else if let Ok(value) = text.parse::<f64>() {
                    Self::Float(value)
                } else {
                    Self::Invalid
                }
            }
            b"true" => Self::Bool(true),
            b"false" => Self::Bool(false),
            _ => Self::Path(text),
        }
    }
}

// ── Constructors ────────────────────────────────────────────────────────

enum StyleClosureOp<'a> {
    Fragment { id: &'a str, in_entry_scope: bool },
    Component(&'a str),
}

/// Upper bound on expanded `EntryStyleOp` instructions and traversal steps per
/// entry document so pathological DAGs of reused named `<for>` loops cannot
/// exhaust memory or CPU during build or protocol loading.
const MAX_ENTRY_STYLE_OPS: usize = 4096;
const MAX_CASCADE_SCAN_STEPS: usize = 8192;

#[derive(Clone, Copy)]
enum EntryTagStep<'a> {
    Slice { start: usize, end: usize },
    If(&'a str),
}

#[derive(Clone, Copy)]
enum EntryCascadeEvent<'a> {
    LightStyle {
        in_boundary: bool,
    },
    BoundaryIf {
        if_id: &'a str,
        in_defer: bool,
        has_style: bool,
        loop_id: Option<u32>,
    },
}

#[derive(Clone, Copy)]
enum EntryUnitStep<'a> {
    Units { start: usize, end: usize },
    If(&'a str),
}

/// One instruction in a precomputed, source-ordered style composition plan for
/// an SSR-only entry document containing entry-scoped `<if>` directives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStyleOp<'a> {
    /// Deliver units `start..end` of `style_closures[owner]` in cascade order.
    Units {
        /// Closure root in `protocol.style_closures`.
        owner: &'a str,
        /// Inclusive start unit position in `owner`'s closure.
        start: usize,
        /// Exclusive end unit position in `owner`'s closure.
        end: usize,
    },
    /// Enter an entry-scoped `<if>` subtree when `if_id` is active; otherwise
    /// jump `pc` directly to `skip_to`.
    EnterIf {
        /// Fragment ID of the entry-scoped `<if>` body.
        if_id: &'a str,
        /// Instruction index immediately after this conditional's ops.
        skip_to: usize,
    },
}

/// One delivery unit of a style closure, resolved in cascade order.
///
/// A bundled build delivers merged chunks; otherwise every component delivers
/// its own stylesheet. Both walk the closure in the same order, so the emitted
/// cascade is identical either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StyleClosureUnit<'a> {
    /// Name the client installs this resource under: a chunk name, or a tag.
    pub name: &'a str,
    /// The delivered resource, or `None` when the protocol holds none.
    pub resource: Option<&'a str>,
    /// Covering chunk index, or `None` for a standalone component stylesheet.
    pub chunk: Option<u32>,
    /// Effective CSS delivery strategy for this unit.
    pub strategy: CssStrategy,
}

impl CssStrategy {
    /// Return the lowercase wire name the client runtime expects.
    ///
    /// prost's generated `as_str_name` yields the uppercase proto identifier
    /// (`"LINK"`), so it cannot serve the JSON payloads. Every host that writes
    /// a strategy onto the wire routes through this so the spellings agree.
    #[must_use]
    pub fn wire_name(self) -> &'static str {
        match self {
            CssStrategy::Link => "link",
            CssStrategy::Style => "style",
            CssStrategy::Module => "module",
        }
    }
}

impl WebUiProtocol {
    /// Borrow a client template payload without assigning a component host to it.
    #[must_use]
    pub fn client_template(&self, id: &str) -> Option<ClientTemplatePayload<'_>> {
        if let Some((name, data)) = self.components.get_key_value(id) {
            return Some(ClientTemplatePayload {
                id: name,
                metadata: &data.template_json,
                legacy_html: &data.template,
            });
        }
        self.client_fragments
            .get_key_value(id)
            .map(|(name, data)| ClientTemplatePayload {
                id: name,
                metadata: &data.template_json,
                legacy_html: "",
            })
    }

    /// Assign a deterministic content identity before publishing an artifact.
    ///
    /// Hashes every protocol field except the identity itself in canonical map
    /// order, borrowing payloads rather than cloning the protocol. This is a
    /// build-time cache-compatibility identity, not an authentication mechanism.
    ///
    /// # Errors
    ///
    /// Returns a validation error if the protocol cannot be serialized.
    #[cfg(feature = "content-identity")]
    pub fn assign_build_id(&mut self) -> Result<()> {
        self.build_id = content_identity::compute(self)?;
        Ok(())
    }

    /// Return whether a component authored a declarative Shadow DOM root.
    #[must_use]
    pub fn component_uses_shadow_dom(&self, tag_name: &str) -> bool {
        self.components
            .get(tag_name)
            .is_some_and(|component| component.uses_shadow_dom)
    }

    /// Return the effective CSS delivery strategy for `component`, falling
    /// back to the protocol default when no per-component override is set.
    #[inline]
    #[must_use]
    pub fn component_data_css_strategy(&self, component: &ComponentData) -> CssStrategy {
        component
            .css_strategy
            .and_then(|value| CssStrategy::try_from(value).ok())
            .unwrap_or_else(|| self.css_strategy())
    }

    /// Return the effective CSS delivery strategy for `tag_name`, falling back
    /// to the protocol default when no per-component override is set.
    #[inline]
    #[must_use]
    pub fn component_css_strategy(&self, tag_name: &str) -> CssStrategy {
        self.components.get(tag_name).map_or_else(
            || self.css_strategy(),
            |c| self.component_data_css_strategy(c),
        )
    }

    /// Return the effective CSS delivery strategy for a bundled `chunk`,
    /// falling back to the protocol default when no override is set.
    #[inline]
    #[must_use]
    pub fn style_chunk_css_strategy(&self, chunk: &StyleChunk) -> CssStrategy {
        chunk
            .css_strategy
            .and_then(|value| CssStrategy::try_from(value).ok())
            .unwrap_or_else(|| self.css_strategy())
    }

    /// Return whether the protocol default, any component/chunk, or any
    /// component-asset style preload uses `strategy`.
    #[must_use]
    pub fn uses_css_strategy(&self, strategy: CssStrategy) -> bool {
        self.css_strategy() == strategy
            || (strategy == CssStrategy::Link && !self.component_asset_style_preloads.is_empty())
            || self
                .components
                .values()
                .any(|c| self.component_data_css_strategy(c) == strategy)
            || self
                .style_chunks
                .iter()
                .any(|c| self.style_chunk_css_strategy(c) == strategy)
    }

    /// Return the stored style resource and effective strategy for `component`.
    #[inline]
    #[must_use]
    pub fn component_data_style_resource<'a>(
        &self,
        component: &'a ComponentData,
    ) -> (Option<&'a str>, CssStrategy) {
        let strategy = self.component_data_css_strategy(component);
        let resource = match strategy {
            CssStrategy::Link => component.css_href.as_str(),
            CssStrategy::Style | CssStrategy::Module => component.css.as_str(),
        };
        ((!resource.is_empty()).then_some(resource), strategy)
    }

    /// Return the stored style resource and effective strategy for a component
    /// in a single lookup.
    #[inline]
    #[must_use]
    pub fn component_style_resource_with_strategy(
        &self,
        tag_name: &str,
    ) -> Option<(&str, CssStrategy)> {
        let component = self.components.get(tag_name)?;
        let (resource, strategy) = self.component_data_style_resource(component);
        resource.map(|res| (res, strategy))
    }

    /// Return the stored style resource for a component.
    ///
    /// Link components identify a resource by `css_href`; Style and Module
    /// components retain the compiled CSS bytes. An empty field means that the
    /// component has no paired style resource.
    #[inline]
    #[must_use]
    pub fn component_style_resource(&self, tag_name: &str) -> Option<&str> {
        let component = self.components.get(tag_name)?;
        self.component_data_style_resource(component).0
    }

    /// Return a precomputed style closure for `root`.
    #[must_use]
    pub fn style_closure(&self, root: &str) -> Option<&[String]> {
        self.style_closures
            .get(root)
            .map(|closure| closure.component_tags.as_slice())
    }

    /// Collect all fragment IDs that are non-entry targets (components, lazy
    /// client fragments, route targets, and child control-flow/template/fallback
    /// subfragments).
    fn non_entry_fragment_ids(&self) -> HashSet<&str> {
        let mut non_entry: HashSet<&str> = HashSet::new();
        for key in self.components.keys() {
            non_entry.insert(key.as_str());
        }
        for key in self.client_fragments.keys() {
            non_entry.insert(key.as_str());
        }
        for list in self.fragments.values() {
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Component(comp)) => {
                        non_entry.insert(comp.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::IfCond(cond)) => {
                        non_entry.insert(cond.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(repeat)) => {
                        non_entry.insert(repeat.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Attribute(attr))
                        if !attr.template.is_empty() =>
                    {
                        non_entry.insert(attr.template.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Boundary(boundary))
                        if !boundary.fallback_fragment_id.is_empty() =>
                    {
                        non_entry.insert(boundary.fallback_fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Route(route)) => {
                        let mut stack = vec![route];
                        while let Some(r) = stack.pop() {
                            for id in [
                                r.fragment_id.as_str(),
                                r.pending_component.as_str(),
                                r.error_component.as_str(),
                                r.content_fragment_id.as_str(),
                            ] {
                                if !id.is_empty() {
                                    non_entry.insert(id);
                                }
                            }
                            stack.extend(r.children.iter());
                        }
                    }
                    _ => {}
                }
            }
        }
        non_entry
    }

    /// Return the set of fragment IDs that are SSR-only entry document roots,
    /// determined from actual protocol ownership and references rather than
    /// fragment-ID spelling.
    #[must_use]
    pub fn entry_document_fragments(&self) -> HashSet<&str> {
        let non_entry = self.non_entry_fragment_ids();
        self.fragments
            .keys()
            .map(String::as_str)
            .filter(|id| !non_entry.contains(*id))
            .collect()
    }

    /// Return whether `fragment_id` names an SSR-only entry document rather
    /// than a compiled component, child subfragment, or client-owned lazy
    /// fragment.
    ///
    /// Entry documents are never compiled into client `TemplateElement`s, so
    /// their `<if>` directives cannot re-evaluate in the browser.
    #[must_use]
    pub fn is_entry_document_fragment(&self, fragment_id: &str) -> bool {
        self.fragments.contains_key(fragment_id)
            && !self.non_entry_fragment_ids().contains(fragment_id)
    }

    /// Collect all non-lazy `<if>` fragment IDs reachable directly from
    /// `entry_fragments` without crossing into any component or route body.
    ///
    /// Traversal is iterative and deterministic (document order, deduplicated).
    #[must_use]
    pub fn entry_if_fragments(&self, entry_fragments: &[&str]) -> Vec<String> {
        let entry_docs = self.entry_document_fragments();
        self.entry_if_fragments_with_docs(entry_fragments, &entry_docs)
    }

    fn entry_if_fragments_with_docs(
        &self,
        entry_fragments: &[&str],
        entry_docs: &HashSet<&str>,
    ) -> Vec<String> {
        let mut entry_ifs = Vec::new();
        let mut seen_ifs = HashSet::new();
        let mut visited = HashSet::new();
        let mut ordered_work: Vec<(&str, bool)> = entry_fragments
            .iter()
            .rev()
            .filter(|entry| entry_docs.contains(**entry))
            .map(|entry| (*entry, false))
            .collect();

        while let Some((fragment_id, is_if_target)) = ordered_work.pop() {
            if is_if_target && seen_ifs.insert(fragment_id) {
                entry_ifs.push(fragment_id.to_string());
            }
            if !visited.insert(fragment_id) {
                continue;
            }
            let Some(fragment_list) = self.fragments.get(fragment_id) else {
                continue;
            };
            for fragment in fragment_list.fragments.iter().rev() {
                match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::ForLoop(for_loop)) => {
                        ordered_work.push((for_loop.fragment_id.as_str(), false));
                    }
                    Some(web_ui_fragment::Fragment::IfCond(if_cond)) => {
                        ordered_work.push((if_cond.fragment_id.as_str(), !if_cond.lazy));
                    }
                    Some(web_ui_fragment::Fragment::Attribute(attribute))
                        if !attribute.template.is_empty() =>
                    {
                        ordered_work.push((attribute.template.as_str(), false));
                    }
                    _ => {}
                }
            }
        }

        entry_ifs
    }

    /// Return whether an entry-scoped `<if>` fragment ID is actively pruned
    /// under this protocol's compiled style-closure metadata.
    ///
    /// Builds compiled with `--keep-client-templates` or FAST plugins omit
    /// entry `<if>` roots from `style_closures` (leaving their styles in the
    /// entry closure), and low-level `WebUIProtocol` callers that have not
    /// populated `style_closures` also retain false-branch templates without
    /// requiring a `.proto` schema change.
    #[must_use]
    pub fn is_prunable_entry_if(&self, if_id: &str) -> bool {
        self.style_closures.contains_key(if_id)
    }

    /// Return the subset of [`Self::entry_if_fragments`] eligible for pruning
    /// under this protocol's compiled `style_closures`.
    #[must_use]
    pub fn prunable_entry_if_fragments(&self, entry_fragments: &[&str]) -> Vec<String> {
        self.entry_if_fragments(entry_fragments)
            .into_iter()
            .filter(|id| self.is_prunable_entry_if(id))
            .collect()
    }

    /// Compute split positions in `style_closures[root].component_tags` where a
    /// detached entry-scoped `<if>` with styles sits between tags `pos - 1` and `pos`.
    ///
    /// Used by CSS bundling so chunks never merge stylesheets from before and
    /// after a detached entry `<if>`, preserving exact source-order cascade
    /// when the conditional activates.
    #[must_use]
    pub fn entry_style_tag_splits(&self, root: &str) -> Vec<usize> {
        let Some(closure) = self.style_closures.get(root) else {
            return Vec::new();
        };
        if closure.component_tags.len() <= 1 {
            return Vec::new();
        }
        let steps = self.entry_root_tag_steps(root, &closure.component_tags);
        let mut splits = Vec::new();
        let mut pending_split: Option<usize> = None;
        for step in steps {
            match step {
                EntryTagStep::Slice { end, .. } => {
                    if end > 0 && end < closure.component_tags.len() {
                        pending_split = Some(end);
                    }
                }
                EntryTagStep::If(if_id) => {
                    if let Some(pos) = pending_split {
                        if self.entry_if_has_detached_styles(if_id) && splits.last() != Some(&pos) {
                            splits.push(pos);
                            pending_split = None;
                        }
                    }
                }
            }
        }
        splits
    }

    fn entry_if_has_detached_styles(&self, root_if: &str) -> bool {
        let mut visited = HashSet::new();
        let mut stack = vec![root_if];
        while let Some(fid) = stack.pop() {
            if !visited.insert(fid) {
                continue;
            }
            if self
                .style_closures
                .get(fid)
                .is_some_and(|closure| !closure.component_tags.is_empty())
            {
                return true;
            }
            let Some(list) = self.fragments.get(fid) else {
                continue;
            };
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                        stack.push(fl.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Attribute(attr))
                        if !attr.template.is_empty() =>
                    {
                        stack.push(attr.template.as_str());
                    }
                    Some(web_ui_fragment::Fragment::IfCond(cond)) if !cond.lazy => {
                        stack.push(cond.fragment_id.as_str());
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Precompute a flat, iterative, source-ordered style composition plan for
    /// an entry document root `entry_id` and all nested prunable entry `<if>`s.
    ///
    /// Returns an empty `Vec` when `entry_id` has no prunable entry `<if>`s or
    /// no `style_closures`.
    #[must_use]
    pub fn entry_style_plan<'a>(&'a self, entry_id: &'a str) -> Vec<EntryStyleOp<'a>> {
        if self.style_closures.is_empty() || !self.is_entry_document_fragment(entry_id) {
            return Vec::new();
        }
        let prunable = self.prunable_entry_if_fragments(&[entry_id]);
        if prunable.is_empty() {
            return Vec::new();
        }
        let Some((entry_key, _)) = self.fragments.get_key_value(entry_id) else {
            return Vec::new();
        };

        enum ExpandFrame<'p> {
            Steps {
                owner: &'p str,
                steps: Vec<EntryUnitStep<'p>>,
                index: usize,
            },
            PatchIf {
                enter_idx: usize,
                if_id: &'p str,
            },
        }

        let mut ops: Vec<EntryStyleOp<'a>> = Vec::new();
        let mut active_path: HashSet<&'a str> = HashSet::new();
        let root_steps = self.entry_root_unit_steps(entry_key.as_str());
        let mut expand: Vec<ExpandFrame<'a>> = vec![ExpandFrame::Steps {
            owner: entry_key.as_str(),
            steps: root_steps,
            index: 0,
        }];
        active_path.insert(entry_key.as_str());
        let mut total_steps = 0usize;

        while let Some(frame) = expand.pop() {
            match frame {
                ExpandFrame::PatchIf { enter_idx, if_id } => {
                    active_path.remove(if_id);
                    let target = ops.len();
                    if target == enter_idx + 1 {
                        ops.pop();
                    } else if let Some(EntryStyleOp::EnterIf { skip_to, .. }) =
                        ops.get_mut(enter_idx)
                    {
                        *skip_to = target;
                    }
                }
                ExpandFrame::Steps {
                    owner,
                    steps,
                    mut index,
                } => {
                    while index < steps.len() {
                        total_steps += 1;
                        if total_steps > MAX_ENTRY_STYLE_OPS {
                            return Vec::new();
                        }
                        let step = steps[index];
                        index += 1;
                        match step {
                            EntryUnitStep::Units { start, end } => {
                                if start < end {
                                    ops.push(EntryStyleOp::Units { owner, start, end });
                                }
                            }
                            EntryUnitStep::If(if_id) => {
                                if !active_path.insert(if_id) {
                                    continue;
                                }
                                let enter_idx = ops.len();
                                ops.push(EntryStyleOp::EnterIf {
                                    if_id,
                                    skip_to: enter_idx + 1,
                                });
                                expand.push(ExpandFrame::Steps {
                                    owner,
                                    steps,
                                    index,
                                });
                                expand.push(ExpandFrame::PatchIf { enter_idx, if_id });
                                let child_steps = self.entry_root_unit_steps(if_id);
                                expand.push(ExpandFrame::Steps {
                                    owner: if_id,
                                    steps: child_steps,
                                    index: 0,
                                });
                                break;
                            }
                        }
                    }
                }
            }
        }

        ops
    }

    fn entry_root_unit_steps<'a>(&'a self, root: &'a str) -> Vec<EntryUnitStep<'a>> {
        let Some(closure) = self.style_closures.get(root) else {
            return Vec::new();
        };
        let tag_steps = self.entry_root_tag_steps(root, &closure.component_tags);
        self.map_tag_steps_to_units(closure, &tag_steps)
    }

    fn is_absorbed_entry_if(&self, if_id: &str, tag_positions: &HashMap<&str, usize>) -> bool {
        let Some(closure) = self.style_closures.get(if_id) else {
            return true;
        };
        if !closure.component_tags.is_empty() {
            return false;
        }
        let mut visited = HashSet::new();
        let mut stack = vec![if_id];
        while let Some(fid) = stack.pop() {
            if !visited.insert(fid) {
                continue;
            }
            let Some(list) = self.fragments.get(fid) else {
                continue;
            };
            for fragment in &list.fragments {
                match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Component(comp)) => {
                        let tag = comp.fragment_id.as_str();
                        if !self.component_uses_shadow_dom(tag)
                            && (tag_positions.contains_key(tag)
                                || self.style_closures.get(tag).is_some_and(|c| {
                                    c.component_tags
                                        .iter()
                                        .any(|d| tag_positions.contains_key(d.as_str()))
                                }))
                        {
                            return true;
                        }
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                        stack.push(fl.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Attribute(attr))
                        if !attr.template.is_empty() =>
                    {
                        stack.push(attr.template.as_str());
                    }
                    Some(web_ui_fragment::Fragment::IfCond(cond)) if !cond.lazy => {
                        let child_detached = self
                            .style_closures
                            .get(&cond.fragment_id)
                            .is_some_and(|c| !c.component_tags.is_empty());
                        if !child_detached {
                            stack.push(cond.fragment_id.as_str());
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }

    fn entry_root_tag_steps<'a>(
        &'a self,
        root: &'a str,
        closure_tags: &[String],
    ) -> Vec<EntryTagStep<'a>> {
        let mut tag_positions: HashMap<&str, usize> = HashMap::with_capacity(closure_tags.len());
        for (pos, tag) in closure_tags.iter().enumerate() {
            tag_positions.insert(tag.as_str(), pos);
        }

        // Collect source-ordered component tags and detached entry `<if>` sites
        // within `root` (following `<for>`, template attributes, and absorbed
        // entry `<if>`s, without crossing components, routes, or detached
        // entry `<if>` bodies).
        enum ScanOp<'p> {
            EntryFrag(&'p str),
            LightComp(&'p str),
            PrunableIf(&'p str),
        }

        let mut steps: Vec<EntryTagStep<'a>> = Vec::new();
        let mut seen_ifs: HashSet<&'a str> = HashSet::new();
        let mut visited_entry: HashSet<&'a str> = HashSet::new();
        let mut emitted_up_to = 0usize;
        let mut seen_end = 0usize;
        let mut stack: Vec<ScanOp<'a>> = vec![ScanOp::EntryFrag(root)];

        while let Some(op) = stack.pop() {
            match op {
                ScanOp::EntryFrag(fid) => {
                    if !visited_entry.insert(fid) {
                        continue;
                    }
                    let Some(list) = self.fragments.get(fid) else {
                        continue;
                    };
                    for fragment in list.fragments.iter().rev() {
                        match fragment.fragment.as_ref() {
                            Some(web_ui_fragment::Fragment::Component(comp)) => {
                                stack.push(ScanOp::LightComp(comp.fragment_id.as_str()));
                            }
                            Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                                stack.push(ScanOp::EntryFrag(fl.fragment_id.as_str()));
                            }
                            Some(web_ui_fragment::Fragment::Attribute(attr))
                                if !attr.template.is_empty() =>
                            {
                                stack.push(ScanOp::EntryFrag(attr.template.as_str()));
                            }
                            Some(web_ui_fragment::Fragment::IfCond(cond)) if !cond.lazy => {
                                if self.is_prunable_entry_if(&cond.fragment_id)
                                    && !self.is_absorbed_entry_if(&cond.fragment_id, &tag_positions)
                                {
                                    stack.push(ScanOp::PrunableIf(cond.fragment_id.as_str()));
                                } else {
                                    stack.push(ScanOp::EntryFrag(cond.fragment_id.as_str()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ScanOp::PrunableIf(if_id) => {
                    if seen_ifs.insert(if_id) {
                        if seen_end > emitted_up_to {
                            steps.push(EntryTagStep::Slice {
                                start: emitted_up_to,
                                end: seen_end,
                            });
                            emitted_up_to = seen_end;
                        }
                        steps.push(EntryTagStep::If(if_id));
                    }
                }
                ScanOp::LightComp(tag) => {
                    if self.component_uses_shadow_dom(tag) {
                        continue;
                    }
                    if let Some(&pos) = tag_positions.get(tag) {
                        if pos + 1 > seen_end {
                            seen_end = pos + 1;
                        }
                    }
                    // Each Light component's own precomputed closure already
                    // includes every Light descendant (including compile-time
                    // inlined `#762` leaf styles) discovered when `build_style_closure`
                    // first visited `tag`.
                    if let Some(comp_closure) = self.style_closures.get(tag) {
                        for descendant_tag in &comp_closure.component_tags {
                            if let Some(&pos) = tag_positions.get(descendant_tag.as_str()) {
                                if pos + 1 > seen_end {
                                    seen_end = pos + 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        if emitted_up_to < closure_tags.len() {
            steps.push(EntryTagStep::Slice {
                start: emitted_up_to,
                end: closure_tags.len(),
            });
        }
        steps
    }

    fn map_tag_steps_to_units<'a>(
        &'a self,
        closure: &ComponentStyleClosure,
        tag_steps: &[EntryTagStep<'a>],
    ) -> Vec<EntryUnitStep<'a>> {
        if closure.style_chunks.is_empty() {
            return tag_steps
                .iter()
                .map(|step| match *step {
                    EntryTagStep::Slice { start, end } => EntryUnitStep::Units { start, end },
                    EntryTagStep::If(id) => EntryUnitStep::If(id),
                })
                .collect();
        }
        // Map each tag position in `closure.component_tags` to its chunk index
        // position in `0..closure.style_chunks.len()`.
        let mut tag_to_unit = vec![0usize; closure.component_tags.len()];
        let mut chunk_pos = 0usize;
        for (tag_idx, tag) in closure.component_tags.iter().enumerate() {
            while chunk_pos + 1 < closure.style_chunks.len() {
                let cur_chunk = closure.style_chunks[chunk_pos];
                if self
                    .style_chunk_members(cur_chunk)
                    .is_some_and(|members| members.iter().any(|m| m == tag))
                {
                    break;
                }
                chunk_pos += 1;
            }
            tag_to_unit[tag_idx] = chunk_pos;
        }

        let mut out = Vec::with_capacity(tag_steps.len());
        let mut unit_emitted = 0usize;
        for step in tag_steps {
            match *step {
                EntryTagStep::Slice { start, end } => {
                    if start < end {
                        let unit_start = tag_to_unit[start].max(unit_emitted);
                        let unit_end = (tag_to_unit[end - 1] + 1).min(closure.style_chunks.len());
                        if unit_start < unit_end {
                            out.push(EntryUnitStep::Units {
                                start: unit_start,
                                end: unit_end,
                            });
                            unit_emitted = unit_end;
                        }
                    }
                }
                EntryTagStep::If(id) => out.push(EntryUnitStep::If(id)),
            }
        }
        if unit_emitted < closure.style_chunks.len() {
            out.push(EntryUnitStep::Units {
                start: unit_emitted,
                end: closure.style_chunks.len(),
            });
        }
        out
    }

    /// Collect entry `<if>` IDs that lie inside a streaming `<boundary>` and
    /// reach a hostless `style_only_inlined` stylesheet on a routed Link build.
    ///
    /// Retaining those closures on the entry document preserves permanent
    /// `RouteLinks` document ownership without mutating an immutable catalog
    /// closure after the first streaming checkpoint.
    fn boundary_hostless_routed_link_ifs(
        &self,
        entry_fragments: &[&str],
        entry_docs: &HashSet<&str>,
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
    ) -> HashSet<String> {
        let mut retained = HashSet::new();
        if !self.uses_css_strategy(CssStrategy::Link) {
            return retained;
        }
        let has_routes = self.fragments.values().any(|list| {
            list.fragments.iter().any(|f| {
                matches!(
                    f.fragment.as_ref(),
                    Some(web_ui_fragment::Fragment::Route(_))
                )
            })
        });
        let has_boundaries = self.fragments.values().any(|list| list.contains_boundary);
        if !has_routes || !has_boundaries {
            return retained;
        }

        // Collect all entry `<if>`s reached inside or after any streaming
        // suspension point (`<boundary>` or boundary-bearing component/route).
        let mut visited: HashSet<(&str, bool)> = HashSet::new();
        let mut stack: Vec<(&str, bool)> = entry_fragments
            .iter()
            .filter(|entry| entry_docs.contains(**entry))
            .map(|entry| (*entry, false))
            .collect();
        let mut boundary_ifs: Vec<&str> = Vec::new();

        while let Some((fid, in_or_after_boundary)) = stack.pop() {
            if !visited.insert((fid, in_or_after_boundary)) {
                continue;
            }
            let Some(list) = self.fragments.get(fid) else {
                continue;
            };
            let mut suspended = in_or_after_boundary;
            for frag in &list.fragments {
                match frag.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Boundary(_)) => suspended = true,
                    Some(web_ui_fragment::Fragment::Component(comp)) => {
                        if self
                            .fragments
                            .get(&comp.fragment_id)
                            .is_some_and(|l| l.contains_boundary)
                        {
                            suspended = true;
                        }
                    }
                    Some(web_ui_fragment::Fragment::Route(r)) => {
                        if self.route_subtree_contains_boundary(r) {
                            suspended = true;
                        }
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                        stack.push((fl.fragment_id.as_str(), suspended));
                        if self
                            .fragments
                            .get(&fl.fragment_id)
                            .is_some_and(|l| l.contains_boundary)
                        {
                            suspended = true;
                        }
                    }
                    Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                        stack.push((a.template.as_str(), suspended));
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic)) if !ic.lazy => {
                        if suspended {
                            boundary_ifs.push(ic.fragment_id.as_str());
                        }
                        stack.push((ic.fragment_id.as_str(), suspended));
                        if self
                            .fragments
                            .get(&ic.fragment_id)
                            .is_some_and(|l| l.contains_boundary)
                        {
                            suspended = true;
                        }
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic))
                        if self
                            .fragments
                            .get(&ic.fragment_id)
                            .is_some_and(|l| l.contains_boundary) =>
                    {
                        suspended = true;
                    }
                    _ => {}
                }
            }
        }

        // Retain any boundary-enclosed entry `<if>` that reaches a Light-DOM
        // stylesheet (dormant shell component or hostless `w-inline`) so
        // Checkpoint 1's immutable `index.html` closure preserves permanent
        // `RouteLinks` document ownership across later route navigations while
        // false-branch templates and projected state remain pruned.
        for if_id in boundary_ifs {
            if self.fragment_has_light_style(if_id, inlined_style_deps) {
                retained.insert(if_id.to_owned());
            }
        }
        retained
    }

    /// Return whether `route` or any nested child route references a fragment
    /// containing a streaming `<boundary>` (component or inline route content).
    #[must_use]
    pub fn route_subtree_contains_boundary(&self, route: &WebUiFragmentRoute) -> bool {
        let mut stack = vec![route];
        while let Some(cur) = stack.pop() {
            if (!cur.fragment_id.is_empty()
                && self
                    .fragments
                    .get(&cur.fragment_id)
                    .is_some_and(|l| l.contains_boundary))
                || (!cur.content_fragment_id.is_empty()
                    && self
                        .fragments
                        .get(&cur.content_fragment_id)
                        .is_some_and(|l| l.contains_boundary))
            {
                return true;
            }
            stack.extend(&cur.children);
        }
        false
    }

    fn push_light_route_scan_children<'a>(
        &'a self,
        fid: &'a str,
        routes: &mut Vec<&'a WebUiFragmentRoute>,
        frags: &mut Vec<&'a str>,
    ) {
        let Some(list) = self.fragments.get(fid) else {
            return;
        };
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(web_ui_fragment::Fragment::Route(r)) => routes.push(r),
                Some(web_ui_fragment::Fragment::Component(comp))
                    if !self.component_uses_shadow_dom(&comp.fragment_id) =>
                {
                    frags.push(comp.fragment_id.as_str());
                }
                Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                    frags.push(fl.fragment_id.as_str());
                }
                Some(web_ui_fragment::Fragment::IfCond(ic)) => {
                    frags.push(ic.fragment_id.as_str());
                }
                Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                    frags.push(a.template.as_str());
                }
                _ => {}
            }
        }
    }

    fn has_document_light_route_style<'a>(
        &'a self,
        mut routes: Vec<&'a WebUiFragmentRoute>,
        mut frags: Vec<&'a str>,
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
    ) -> bool {
        let mut visited = HashSet::new();
        loop {
            if let Some(cur) = routes.pop() {
                let content = cur.content_fragment_id.as_str();
                if !content.is_empty() {
                    if self.fragment_has_light_style(content, inlined_style_deps) {
                        return true;
                    }
                    frags.push(content);
                }
                let comp = cur.fragment_id.as_str();
                if !comp.is_empty() {
                    if self.component_uses_shadow_dom(comp) {
                        continue;
                    }
                    if self.fragment_has_light_style(comp, inlined_style_deps) {
                        return true;
                    }
                    frags.push(comp);
                }
                routes.extend(&cur.children);
            } else if let Some(fid) = frags.pop() {
                if visited.insert(fid) {
                    self.push_light_route_scan_children(fid, &mut routes, &mut frags);
                }
            } else {
                return false;
            }
        }
    }

    fn fragment_has_light_style(
        &self,
        root: &str,
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
    ) -> bool {
        let mut visited = HashSet::new();
        let mut stack = vec![root];
        while let Some(fid) = stack.pop() {
            if !visited.insert(fid) {
                continue;
            }
            if !self.component_uses_shadow_dom(fid) && self.component_style_resource(fid).is_some()
            {
                return true;
            }
            if let Some(deps) = inlined_style_deps.get(fid) {
                if deps.iter().any(|(_, tag)| {
                    !self.component_uses_shadow_dom(tag)
                        && self.component_style_resource(tag).is_some()
                }) {
                    return true;
                }
            }
            let Some(list) = self.fragments.get(fid) else {
                continue;
            };
            for frag in &list.fragments {
                match frag.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Component(comp)) => {
                        if !self.component_uses_shadow_dom(&comp.fragment_id) {
                            stack.push(comp.fragment_id.as_str());
                        }
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                        stack.push(fl.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic)) if !ic.lazy => {
                        stack.push(ic.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                        stack.push(a.template.as_str());
                    }
                    _ => {}
                }
            }
        }
        false
    }

    fn collect_entry_cascade_events<'a>(
        &'a self,
        root: &'a str,
        inlined_style_deps: &'a HashMap<String, Vec<(usize, String)>>,
        initial_boundary: (usize, usize),
        budget: &mut usize,
    ) -> Option<Vec<EntryCascadeEvent<'a>>> {
        enum Op<'p> {
            Enter { fid: &'p str, index: usize },
            ExitLoop,
        }
        let mut events = Vec::new();
        let mut active = HashSet::new();
        let mut stack = vec![Op::Enter {
            fid: root,
            index: 0,
        }];
        active.insert(root);
        let (mut b_depth, mut d_depth) = initial_boundary;
        let mut seen_boundary = b_depth > 0;
        let mut loop_depth = 0usize;
        let mut next_loop_id = 0u32;
        let mut outer_loop_id: Option<u32> = None;
        let mut defer_stack: Vec<bool> = Vec::new();

        while let Some(op) = stack.pop() {
            let (fid, mut index) = match op {
                Op::ExitLoop => {
                    loop_depth = loop_depth.saturating_sub(1);
                    if loop_depth == 0 {
                        outer_loop_id = None;
                    }
                    continue;
                }
                Op::Enter { fid, index } => (fid, index),
            };
            let Some(list) = self.fragments.get(fid) else {
                active.remove(fid);
                continue;
            };
            let inlined = inlined_style_deps.get(fid).map_or(&[][..], Vec::as_slice);
            let mut descended = false;
            while index < list.fragments.len() {
                *budget += 1;
                if *budget > MAX_CASCADE_SCAN_STEPS {
                    return None;
                }
                let frag_index = index;
                index += 1;
                if inlined.iter().any(|(pos, tag)| {
                    *pos == frag_index
                        && !self.component_uses_shadow_dom(tag)
                        && self.component_style_resource(tag).is_some()
                }) {
                    events.push(EntryCascadeEvent::LightStyle {
                        in_boundary: b_depth > 0,
                    });
                }
                match list.fragments[frag_index].fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Boundary(b)) => {
                        b_depth += 1;
                        seen_boundary = true;
                        if b.deferrable {
                            d_depth += 1;
                        }
                        defer_stack.push(b.deferrable);
                    }
                    Some(web_ui_fragment::Fragment::BoundaryEnd(_)) => {
                        b_depth = b_depth.saturating_sub(1);
                        if defer_stack.pop().unwrap_or(false) {
                            d_depth = d_depth.saturating_sub(1);
                        }
                    }
                    Some(web_ui_fragment::Fragment::Component(comp)) => {
                        if self
                            .fragments
                            .get(&comp.fragment_id)
                            .is_some_and(|l| l.contains_boundary)
                        {
                            seen_boundary = true;
                        }
                        if !self.component_uses_shadow_dom(&comp.fragment_id)
                            && self.fragment_has_light_style(&comp.fragment_id, inlined_style_deps)
                        {
                            events.push(EntryCascadeEvent::LightStyle {
                                in_boundary: b_depth > 0,
                            });
                        }
                    }
                    Some(web_ui_fragment::Fragment::Route(r)) => {
                        if self.route_subtree_contains_boundary(r) {
                            seen_boundary = true;
                        }
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                        let target = fl.fragment_id.as_str();
                        if active.insert(target) {
                            if loop_depth == 0 {
                                outer_loop_id = Some(next_loop_id);
                                next_loop_id = next_loop_id.wrapping_add(1);
                            }
                            loop_depth += 1;
                            stack.push(Op::Enter { fid, index });
                            stack.push(Op::ExitLoop);
                            stack.push(Op::Enter {
                                fid: target,
                                index: 0,
                            });
                            descended = true;
                            break;
                        }
                    }
                    Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                        let target = a.template.as_str();
                        if active.insert(target) {
                            stack.push(Op::Enter { fid, index });
                            stack.push(Op::Enter {
                                fid: target,
                                index: 0,
                            });
                            descended = true;
                            break;
                        }
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic)) if !ic.lazy => {
                        let target = ic.fragment_id.as_str();
                        let descends_for_boundary = b_depth == 0
                            && !seen_boundary
                            && self
                                .fragments
                                .get(target)
                                .is_some_and(|l| l.contains_boundary);
                        if b_depth > 0 || seen_boundary {
                            events.push(EntryCascadeEvent::BoundaryIf {
                                if_id: target,
                                in_defer: d_depth > 0 || seen_boundary,
                                has_style: self
                                    .fragment_has_light_style(target, inlined_style_deps),
                                loop_id: outer_loop_id,
                            });
                        } else if !descends_for_boundary
                            && self.fragment_has_light_style(target, inlined_style_deps)
                        {
                            events.push(EntryCascadeEvent::LightStyle { in_boundary: false });
                        }
                        if descends_for_boundary && active.insert(target) {
                            stack.push(Op::Enter { fid, index });
                            stack.push(Op::Enter {
                                fid: target,
                                index: 0,
                            });
                            descended = true;
                            break;
                        }
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic))
                        if self
                            .fragments
                            .get(&ic.fragment_id)
                            .is_some_and(|l| l.contains_boundary) =>
                    {
                        seen_boundary = true;
                    }
                    _ => {}
                }
            }
            if !descended {
                active.remove(fid);
            }
        }
        Some(events)
    }

    /// Collect boundary-enclosed or post-boundary entry `<if>` IDs whose
    /// Light-DOM CSS would be emitted out of source order if deferred until
    /// streaming resume:
    /// - inside or after a `<boundary>` before a later Light-DOM style;
    /// - sibling styled entry `<if>`s inside a `<for>` within a streaming boundary;
    /// - nested inside a boundary `<if>` before a later Light-DOM sibling.
    fn boundary_cascade_unsafe_ifs(
        &self,
        entry_fragments: &[&str],
        entry_docs: &HashSet<&str>,
        all_entry_ifs: &[String],
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
    ) -> HashSet<String> {
        let mut eager = HashSet::new();
        if all_entry_ifs.is_empty() || !self.fragments.values().any(|list| list.contains_boundary) {
            return eager;
        }
        let mut queue: Vec<(&str, bool)> = Vec::new();
        let mut queued_eager: HashMap<&str, bool> = HashMap::new();
        let mut budget = 0usize;

        for &entry in entry_fragments {
            if !entry_docs.contains(entry) {
                continue;
            }
            let Some(mut events) =
                self.collect_entry_cascade_events(entry, inlined_style_deps, (0, 0), &mut budget)
            else {
                return all_entry_ifs.iter().cloned().collect();
            };
            // `emit_active_route_styles` runs after the entire entry style plan
            // in `<head>`, so any entry-reachable document-target Light-DOM
            // route CSS acts as a trailing document style for every post-stop
            // `BoundaryIf` in this entry document.
            if self.has_document_light_route_style(Vec::new(), vec![entry], inlined_style_deps) {
                events.push(EntryCascadeEvent::LightStyle { in_boundary: false });
            }
            let mut loop_styled_counts: HashMap<u32, usize> = HashMap::new();
            for event in &events {
                if let EntryCascadeEvent::BoundaryIf {
                    has_style: true,
                    loop_id: Some(lid),
                    ..
                } = *event
                {
                    *loop_styled_counts.entry(lid).or_insert(0) += 1;
                }
            }
            let mut seen_later_doc_style = false;
            let mut seen_later_any_style = false;
            for event in events.iter().rev() {
                match *event {
                    EntryCascadeEvent::LightStyle { in_boundary } => {
                        if !in_boundary {
                            seen_later_doc_style = true;
                        }
                        seen_later_any_style = true;
                    }
                    EntryCascadeEvent::BoundaryIf {
                        if_id,
                        in_defer,
                        has_style,
                        loop_id,
                    } => {
                        let multi_loop_if = loop_id.is_some_and(|lid| {
                            loop_styled_counts.get(&lid).copied().unwrap_or(0) >= 2
                        });
                        let parent_eager = has_style
                            && (seen_later_doc_style
                                || (in_defer && seen_later_any_style)
                                || multi_loop_if);
                        if parent_eager {
                            eager.insert(if_id.to_owned());
                        }
                        let prev = queued_eager.get(if_id).copied();
                        if prev.is_none() || (parent_eager && prev == Some(false)) {
                            queued_eager.insert(if_id, parent_eager);
                            queue.push((if_id, parent_eager));
                        }
                        if has_style {
                            seen_later_any_style = true;
                        }
                    }
                }
            }
        }

        // Propagate eagerness to nested `<if>`s inside eager boundary `<if>`s
        // (including false-to-true upgrades for shared loops) and keep any
        // nested `<if>` preceding a later Light-DOM style inside a detached
        // outer boundary `<if>` eager in that outer closure.
        while let Some((if_id, parent_eager)) = queue.pop() {
            let Some(events) =
                self.collect_entry_cascade_events(if_id, inlined_style_deps, (1, 0), &mut budget)
            else {
                return all_entry_ifs.iter().cloned().collect();
            };
            let mut loop_styled_counts: HashMap<u32, usize> = HashMap::new();
            for event in &events {
                if let EntryCascadeEvent::BoundaryIf {
                    has_style: true,
                    loop_id: Some(lid),
                    ..
                } = *event
                {
                    *loop_styled_counts.entry(lid).or_insert(0) += 1;
                }
            }
            let mut seen_later_style = false;
            for event in events.iter().rev() {
                match *event {
                    EntryCascadeEvent::LightStyle { .. } => {
                        seen_later_style = true;
                    }
                    EntryCascadeEvent::BoundaryIf {
                        if_id: child_id,
                        has_style,
                        loop_id,
                        ..
                    } => {
                        let multi_loop_if = loop_id.is_some_and(|lid| {
                            loop_styled_counts.get(&lid).copied().unwrap_or(0) >= 2
                        });
                        let child_eager =
                            has_style && (parent_eager || seen_later_style || multi_loop_if);
                        if child_eager {
                            eager.insert(child_id.to_owned());
                        }
                        let prev = queued_eager.get(child_id).copied();
                        if prev.is_none() || (child_eager && prev == Some(false)) {
                            queued_eager.insert(child_id, child_eager);
                            queue.push((child_id, child_eager));
                        }
                        if has_style {
                            seen_later_style = true;
                        }
                    }
                }
            }
        }
        eager
    }

    /// Record all Light-DOM style tags reachable from component `root_tag` into
    /// `seen_styles` and return whether at least one tag was newly discovered.
    fn record_component_light_styles<'a>(
        &'a self,
        root_tag: &'a str,
        inlined_style_deps: &'a HashMap<String, Vec<(usize, String)>>,
        seen_styles: &mut HashSet<&'a str>,
    ) -> bool {
        let mut added_new = false;
        let mut visited = HashSet::new();
        let mut stack = vec![root_tag];
        while let Some(fid) = stack.pop() {
            if !visited.insert(fid) {
                continue;
            }
            if !self.component_uses_shadow_dom(fid) && self.component_style_resource(fid).is_some()
            {
                added_new |= seen_styles.insert(fid);
            }
            if let Some(deps) = inlined_style_deps.get(fid) {
                for (_, tag) in deps {
                    if !self.component_uses_shadow_dom(tag)
                        && self.component_style_resource(tag).is_some()
                    {
                        added_new |= seen_styles.insert(tag.as_str());
                    }
                }
            }
            let Some(list) = self.fragments.get(fid) else {
                continue;
            };
            for frag in &list.fragments {
                match frag.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Component(comp)) => {
                        if !self.component_uses_shadow_dom(&comp.fragment_id) {
                            stack.push(comp.fragment_id.as_str());
                        }
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                        stack.push(fl.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic)) if !ic.lazy => {
                        stack.push(ic.fragment_id.as_str());
                    }
                    Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                        stack.push(a.template.as_str());
                    }
                    _ => {}
                }
            }
        }
        added_new
    }

    /// Extend `eager` with entry `<if>` IDs immediately preceded (without an
    /// intervening newly discovered styled `Fragment::Component` anchor) by a
    /// direct hostless styled `<template w-inline>` dependency in an
    /// entry-scope fragment, carrying ordering state through retained eager
    /// conditional bodies.
    fn extend_hostless_preceded_entry_ifs(
        &self,
        entry_roots: &[&str],
        all_entry_ifs: &[String],
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
        eager: &mut HashSet<String>,
    ) {
        if inlined_style_deps.is_empty() || all_entry_ifs.is_empty() {
            return;
        }
        let mut roots: Vec<&str> = entry_roots.to_vec();
        roots.extend(
            all_entry_ifs
                .iter()
                .map(String::as_str)
                .filter(|id| !eager.contains(*id)),
        );

        let mut budget = 0usize;
        for root in roots {
            let mut active = HashSet::new();
            let mut stack = vec![(root, 0usize)];
            active.insert(root);
            let mut seen_styles: HashSet<&str> = HashSet::new();
            let mut ambiguous_hostless = false;
            while let Some((fid, mut index)) = stack.pop() {
                let Some(list) = self.fragments.get(fid) else {
                    active.remove(fid);
                    continue;
                };
                let inlined = inlined_style_deps.get(fid).map_or(&[][..], Vec::as_slice);
                let mut descended = false;
                while index < list.fragments.len() {
                    budget += 1;
                    if budget > MAX_CASCADE_SCAN_STEPS {
                        eager.extend(all_entry_ifs.iter().cloned());
                        return;
                    }
                    let frag_index = index;
                    index += 1;
                    for (pos, tag) in inlined {
                        if *pos == frag_index
                            && !self.fragments.contains_key(tag)
                            && !self.component_uses_shadow_dom(tag)
                            && self.component_style_resource(tag).is_some()
                            && seen_styles.insert(tag.as_str())
                        {
                            ambiguous_hostless = true;
                        }
                    }
                    match list.fragments[frag_index].fragment.as_ref() {
                        Some(web_ui_fragment::Fragment::Component(comp)) => {
                            if !self.component_uses_shadow_dom(&comp.fragment_id)
                                && self.record_component_light_styles(
                                    &comp.fragment_id,
                                    inlined_style_deps,
                                    &mut seen_styles,
                                )
                            {
                                ambiguous_hostless = false;
                            }
                        }
                        Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                            let target = fl.fragment_id.as_str();
                            if active.insert(target) {
                                stack.push((fid, index));
                                stack.push((target, 0));
                                descended = true;
                                break;
                            }
                        }
                        Some(web_ui_fragment::Fragment::Attribute(a)) if !a.template.is_empty() => {
                            let target = a.template.as_str();
                            if active.insert(target) {
                                stack.push((fid, index));
                                stack.push((target, 0));
                                descended = true;
                                break;
                            }
                        }
                        Some(web_ui_fragment::Fragment::IfCond(ic)) if !ic.lazy => {
                            let target = ic.fragment_id.as_str();
                            let retained = eager.contains(target)
                                || (ambiguous_hostless
                                    && self.fragment_has_light_style(target, inlined_style_deps));
                            if retained {
                                eager.insert(target.to_owned());
                                if active.insert(target) {
                                    stack.push((fid, index));
                                    stack.push((target, 0));
                                    descended = true;
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !descended {
                    active.remove(fid);
                }
            }
        }
    }

    /// Precompute ordered style-resource closures for entry fragments and every
    /// compiled component, lazy-region, and entry-conditional root.
    ///
    /// Traversal is iterative, follows source order, stops at Shadow
    /// children, lazy bodies, entry-document `<if>` bodies, and route
    /// activation edges, and deduplicates resources at first discovery.
    /// Activated roots install their own closures.
    pub fn populate_style_closures(&mut self, entry_fragments: &[&str]) {
        let empty = HashMap::new();
        self.populate_style_closures_with_options(entry_fragments, &empty, true);
    }

    /// Precompute ordered style-resource closures while incorporating
    /// interleaved `(fragment_index, css_tag)` style dependencies from
    /// compile-time inlined Light-DOM leaf components.
    pub fn populate_style_closures_with_inlined(
        &mut self,
        entry_fragments: &[&str],
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
    ) {
        self.populate_style_closures_with_options(entry_fragments, inlined_style_deps, true);
    }

    /// Precompute ordered style-resource closures with explicit control over
    /// entry-document `<if>` pruning (`prune_entry_ifs = false` when
    /// `--keep-client-templates` is enabled for imperative client mounting).
    pub fn populate_style_closures_with_options(
        &mut self,
        entry_fragments: &[&str],
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
        prune_entry_ifs: bool,
    ) {
        // Chunks are planned from the closures this call rebuilds, so any
        // previously planned bundle is stale the moment closures change.
        self.style_chunks.clear();
        let entry_docs = self.entry_document_fragments();
        let all_entry_ifs: Vec<String> = if prune_entry_ifs {
            self.entry_if_fragments_with_docs(entry_fragments, &entry_docs)
        } else {
            Vec::new()
        };
        let mut eager_css_ifs: HashSet<String> = if prune_entry_ifs {
            let mut set = self.boundary_hostless_routed_link_ifs(
                entry_fragments,
                &entry_docs,
                inlined_style_deps,
            );
            set.extend(self.boundary_cascade_unsafe_ifs(
                entry_fragments,
                &entry_docs,
                &all_entry_ifs,
                inlined_style_deps,
            ));
            let entry_roots: Vec<&str> = entry_fragments
                .iter()
                .copied()
                .filter(|entry| entry_docs.contains(*entry))
                .collect();
            self.extend_hostless_preceded_entry_ifs(
                &entry_roots,
                &all_entry_ifs,
                inlined_style_deps,
                &mut set,
            );
            set
        } else {
            HashSet::new()
        };
        let detached_entry_ifs: HashSet<&str> = all_entry_ifs
            .iter()
            .map(String::as_str)
            .filter(|id| !eager_css_ifs.contains(*id))
            .collect();
        let entry_doc_set: HashSet<&str> = entry_fragments
            .iter()
            .copied()
            .filter(|entry| entry_docs.contains(*entry))
            .collect();

        // Always include every prunable entry `<if>` in `style_closures` (with
        // an empty closure when its CSS stays eager in an enclosing root) so
        // `is_prunable_entry_if()` continues to prune false-branch templates
        // and projected hydration state while keeping CSS ownership safe.
        let mut roots: Vec<String> = entry_fragments
            .iter()
            .map(|root| (*root).to_string())
            .collect();
        roots.extend(all_entry_ifs.iter().cloned());
        roots.extend(
            self.components
                .keys()
                .filter(|tag| self.fragments.contains_key(*tag))
                .cloned(),
        );
        roots.extend(self.fragments.values().flat_map(|list| {
            list.fragments
                .iter()
                .filter_map(|fragment| match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::IfCond(condition)) if condition.lazy => {
                        Some(condition.fragment_id.clone())
                    }
                    _ => None,
                })
        }));
        roots.sort_unstable();
        roots.dedup();

        let has_style_resources = self
            .components
            .values()
            .any(|component| self.component_data_style_resource(component).0.is_some());
        if !has_style_resources {
            eager_css_ifs.clear();
            self.style_closures = roots
                .into_iter()
                .map(|root| (root, ComponentStyleClosure::default()))
                .collect();
            return;
        }

        let check_plan_overflow = prune_entry_ifs && !detached_entry_ifs.is_empty();
        let checked_entries: Vec<String> = if check_plan_overflow {
            entry_fragments
                .iter()
                .copied()
                .filter(|entry| entry_doc_set.contains(*entry))
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };

        self.style_closures = roots
            .into_iter()
            .map(|root| {
                if eager_css_ifs.contains(root.as_str()) {
                    return (root, ComponentStyleClosure::default());
                }
                let stop_at_entry_if = prune_entry_ifs
                    && (entry_doc_set.contains(root.as_str())
                        || detached_entry_ifs.contains(root.as_str()));
                let closure = self.build_style_closure(
                    &root,
                    inlined_style_deps,
                    stop_at_entry_if,
                    &detached_entry_ifs,
                );
                (root, closure)
            })
            .collect();

        // Guard against pathological DAGs of reused named `<for>` loops whose
        // expanded `entry_style_plan` would exceed `MAX_ENTRY_STYLE_OPS`: keep
        // CSS eager in the entry closure while keeping templates/state prunable.
        if !checked_entries.is_empty() {
            let mut overflowed_entries: Vec<String> = Vec::new();
            for entry in &checked_entries {
                if self.entry_style_plan(entry).is_empty() {
                    let has_detached =
                        self.entry_if_fragments(&[entry.as_str()]).iter().any(|id| {
                            self.style_closures
                                .get(id)
                                .is_some_and(|c| !c.component_tags.is_empty())
                        });
                    if has_detached {
                        overflowed_entries.push(entry.clone());
                    }
                }
            }
            if !overflowed_entries.is_empty() {
                let empty_detached: HashSet<&str> = HashSet::new();
                for entry in &checked_entries {
                    let closure =
                        self.build_style_closure(entry, inlined_style_deps, false, &empty_detached);
                    let entry_ifs = self.entry_if_fragments(&[entry.as_str()]);
                    self.style_closures.insert(entry.clone(), closure);
                    for if_id in entry_ifs {
                        self.style_closures
                            .insert(if_id, ComponentStyleClosure::default());
                    }
                }
            }
        }
    }

    fn build_style_closure<'a>(
        &'a self,
        root: &'a str,
        inlined_style_deps: &'a HashMap<String, Vec<(usize, String)>>,
        stop_at_entry_if: bool,
        detached_entry_ifs: &HashSet<&str>,
    ) -> ComponentStyleClosure {
        let mut component_tags = Vec::new();
        let mut seen_styles = HashSet::new();
        let mut visited_fragments = HashSet::new();
        let mut work = Vec::new();

        // A component-root closure owns its paired CSS regardless of whether
        // callers normally encounter that component as a Light or Shadow child.
        if self.component_style_resource(root).is_some() {
            seen_styles.insert(root);
            component_tags.push(root.to_string());
        }
        work.push(StyleClosureOp::Fragment {
            id: root,
            in_entry_scope: stop_at_entry_if,
        });

        while let Some(op) = work.pop() {
            match op {
                StyleClosureOp::Fragment {
                    id: fragment_id,
                    in_entry_scope,
                } => {
                    if !visited_fragments.insert((fragment_id, in_entry_scope)) {
                        continue;
                    }
                    let Some(fragment_list) = self.fragments.get(fragment_id) else {
                        continue;
                    };
                    let inlined = inlined_style_deps
                        .get(fragment_id)
                        .map_or(&[][..], Vec::as_slice);
                    let mut style_cursor = inlined.len();
                    for (frag_index, fragment) in fragment_list.fragments.iter().enumerate().rev() {
                        while style_cursor > 0 && inlined[style_cursor - 1].0 > frag_index {
                            style_cursor -= 1;
                            work.push(StyleClosureOp::Component(inlined[style_cursor].1.as_str()));
                        }
                        match fragment.fragment.as_ref() {
                            Some(web_ui_fragment::Fragment::Component(component)) => {
                                work.push(StyleClosureOp::Component(&component.fragment_id));
                            }
                            Some(web_ui_fragment::Fragment::ForLoop(for_loop)) => {
                                work.push(StyleClosureOp::Fragment {
                                    id: &for_loop.fragment_id,
                                    in_entry_scope,
                                });
                            }
                            Some(web_ui_fragment::Fragment::IfCond(if_cond)) if !if_cond.lazy => {
                                if !in_entry_scope
                                    || !detached_entry_ifs.contains(if_cond.fragment_id.as_str())
                                {
                                    work.push(StyleClosureOp::Fragment {
                                        id: &if_cond.fragment_id,
                                        in_entry_scope,
                                    });
                                }
                            }
                            Some(web_ui_fragment::Fragment::Attribute(attribute))
                                if !attribute.template.is_empty() =>
                            {
                                work.push(StyleClosureOp::Fragment {
                                    id: &attribute.template,
                                    in_entry_scope,
                                });
                            }
                            _ => {}
                        }
                        while style_cursor > 0 && inlined[style_cursor - 1].0 == frag_index {
                            style_cursor -= 1;
                            work.push(StyleClosureOp::Component(inlined[style_cursor].1.as_str()));
                        }
                    }
                    while style_cursor > 0 {
                        style_cursor -= 1;
                        work.push(StyleClosureOp::Component(inlined[style_cursor].1.as_str()));
                    }
                }
                StyleClosureOp::Component(tag_name) => {
                    if self.component_uses_shadow_dom(tag_name) {
                        continue;
                    }
                    if self.component_style_resource(tag_name).is_some()
                        && seen_styles.insert(tag_name)
                    {
                        component_tags.push(tag_name.to_string());
                    }
                    work.push(StyleClosureOp::Fragment {
                        id: tag_name,
                        in_entry_scope: false,
                    });
                }
            }
        }

        ComponentStyleClosure {
            component_tags,
            style_chunks: Vec::new(),
        }
    }

    /// Return the delivered style resource for a bundled chunk index.
    ///
    /// Mirrors [`Self::component_style_resource`]: Link protocols identify a
    /// chunk by `css_href`, Style and Module protocols carry the concatenated
    /// CSS bytes.
    #[must_use]
    pub fn style_chunk_resource(&self, chunk: u32) -> Option<(&str, &str)> {
        let chunk = self.style_chunks.get(chunk as usize)?;
        let resource = match self.style_chunk_css_strategy(chunk) {
            CssStrategy::Link => chunk.css_href.as_str(),
            CssStrategy::Style | CssStrategy::Module => chunk.css.as_str(),
        };
        (!resource.is_empty()).then_some((chunk.name.as_str(), resource))
    }

    /// Return the component tags merged into `chunk`, in cascade order.
    #[must_use]
    pub fn style_chunk_members(&self, chunk: u32) -> Option<&[String]> {
        self.style_chunks
            .get(chunk as usize)
            .map(|chunk| chunk.component_tags.as_slice())
    }

    /// Map every component whose stylesheet a bundled chunk already ships to
    /// that chunk's index.
    ///
    /// This is the single definition of "already covered by a chunk", and every
    /// delivery path must agree on it. A closure carries `style_chunks` only
    /// when the bundler treated it as a root; other closures still list their
    /// members individually, and delivering those members verbatim in a bundled
    /// build re-ships bytes the covering chunk already contains. Resolving a
    /// member through this map instead keeps each closure self-sufficient, so
    /// correctness never depends on which closure happens to install first.
    ///
    /// Empty for unbundled builds. Build it once per render: it allocates.
    #[must_use]
    pub fn style_chunk_index(&self) -> HashMap<&str, u32> {
        let mut index = HashMap::new();
        for (position, chunk) in self.style_chunks.iter().enumerate() {
            let Ok(position) = u32::try_from(position) else {
                break;
            };
            index.reserve(chunk.component_tags.len());
            for tag in &chunk.component_tags {
                index.insert(tag.as_str(), position);
            }
        }
        index
    }

    /// Return the bundled chunk indices for `root`, in cascade order.
    ///
    /// Empty when the build did not bundle CSS, in which case callers deliver
    /// [`Self::style_closure`] component resources individually.
    #[must_use]
    pub fn style_closure_chunks(&self, root: &str) -> Option<&[u32]> {
        self.style_closures
            .get(root)
            .map(|closure| closure.style_chunks.as_slice())
    }

    /// Number of delivery units `closure` walks, in cascade order.
    ///
    /// A closure the bundler treated as a root ships one unit per chunk;
    /// every other closure ships one unit per member.
    #[must_use]
    pub fn style_closure_unit_count(closure: &ComponentStyleClosure) -> usize {
        if closure.style_chunks.is_empty() {
            closure.component_tags.len()
        } else {
            closure.style_chunks.len()
        }
    }

    /// Resolve one position of `closure` to the resource that delivers it.
    ///
    /// This is the single walk shared by every delivery path, so all of them
    /// agree on [`Self::style_chunk_index`]'s definition of "already covered by
    /// a chunk". A closure that was not a bundler root uses a chunk only when
    /// the chunk's complete ordered membership is present; otherwise it falls
    /// back to the individual component resource. `chunk_index` must come from
    /// that accessor; pass an empty map for an unbundled protocol.
    ///
    /// Returns `None` only when `position` is out of range. A unit whose
    /// `resource` is `None` names a resource the protocol does not hold, which
    /// callers report or skip according to their own delivery contract.
    #[must_use]
    pub fn style_closure_unit<'a>(
        &'a self,
        closure: &'a ComponentStyleClosure,
        chunk_index: &HashMap<&str, u32>,
        position: usize,
    ) -> Option<StyleClosureUnit<'a>> {
        let chunk = if closure.style_chunks.is_empty() {
            let tag = closure.component_tags.get(position)?.as_str();
            let fallback = || {
                let (resource, strategy) = self.components.get(tag).map_or_else(
                    || (None, self.css_strategy()),
                    |component| self.component_data_style_resource(component),
                );
                Some(StyleClosureUnit {
                    name: tag,
                    resource,
                    chunk: None,
                    strategy,
                })
            };
            let Some(index) = chunk_index.get(tag).copied() else {
                return fallback();
            };
            let Some(members) = self.style_chunk_members(index) else {
                return fallback();
            };
            let Some(member_position) = members.iter().position(|member| member == tag) else {
                return fallback();
            };
            let Some(start) = position.checked_sub(member_position) else {
                return fallback();
            };
            let Some(end) = start.checked_add(members.len()) else {
                return fallback();
            };
            if closure.component_tags.get(start..end) != Some(members) {
                return fallback();
            }
            index
        } else {
            *closure.style_chunks.get(position)?
        };
        let record = self.style_chunks.get(chunk as usize)?;
        let strategy = self.style_chunk_css_strategy(record);
        let raw_resource = match strategy {
            CssStrategy::Link => record.css_href.as_str(),
            CssStrategy::Style | CssStrategy::Module => record.css.as_str(),
        };
        Some(StyleClosureUnit {
            name: record.name.as_str(),
            resource: (!raw_resource.is_empty()).then_some(raw_resource),
            chunk: Some(chunk),
            strategy,
        })
    }

    /// Create a protocol from fragment records with no CSS tokens.
    pub fn new(fragments: WebUIFragmentRecords) -> Self {
        Self {
            fragments,
            tokens: Vec::new(),
            components: HashMap::new(),
            css_strategy: 0,
            initial_state_strategy: InitialStateStrategy::Full as i32,
            module_preloads: Vec::new(),
            component_render_css: String::new(),
            style_closures: HashMap::new(),
            style_chunks: Vec::new(),
            component_asset_style_preloads: Vec::new(),
            build_id: String::new(),
            client_fragments: HashMap::new(),
            asset_base: String::new(),
            hydration_reads: HashMap::new(),
        }
    }

    /// Create a protocol from fragment records with CSS tokens.
    pub fn with_tokens(fragments: WebUIFragmentRecords, tokens: Vec<String>) -> Self {
        Self {
            fragments,
            tokens,
            components: HashMap::new(),
            css_strategy: 0,
            initial_state_strategy: InitialStateStrategy::Full as i32,
            module_preloads: Vec::new(),
            component_render_css: String::new(),
            style_closures: HashMap::new(),
            style_chunks: Vec::new(),
            component_asset_style_preloads: Vec::new(),
            build_id: String::new(),
            client_fragments: HashMap::new(),
            asset_base: String::new(),
            hydration_reads: HashMap::new(),
        }
    }
}

// ── Serialization / deserialization / validation ────────────────────────

impl WebUiProtocol {
    /// Validate protocol invariants (CSS strategy, asset base, fragment/route
    /// references, hydration read plans, and balanced boundary tapes).
    pub fn validate(&self) -> Result<()> {
        CssStrategy::try_from(self.css_strategy).map_err(|_| {
            ProtocolError::Validation(format!("unknown CSS strategy value: {}", self.css_strategy))
        })?;
        for (tag, component) in &self.components {
            if let Some(value) = component.css_strategy {
                CssStrategy::try_from(value).map_err(|_| {
                    ProtocolError::Validation(format!(
                        "unknown CSS strategy value for component `{tag}`: {value}"
                    ))
                })?;
            }
        }
        for chunk in &self.style_chunks {
            if let Some(value) = chunk.css_strategy {
                CssStrategy::try_from(value).map_err(|_| {
                    ProtocolError::Validation(format!(
                        "unknown CSS strategy value for style chunk `{}`: {value}",
                        chunk.name
                    ))
                })?;
            }
        }
        if !self.asset_base.is_empty() {
            validate_asset_base(&self.asset_base)
                .map_err(|error| ProtocolError::Validation(error.to_string()))?;
        }
        let fragments = &self.fragments;

        let invalid_ref = fragments.iter().find_map(|(_, fragment_list)| {
            fragment_list
                .fragments
                .iter()
                .find_map(|frag| match frag.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Component(comp))
                        if !fragments.contains_key(&comp.fragment_id) =>
                    {
                        Some(ProtocolError::Validation(format!(
                            "Component references non-existent fragment ID: {}",
                            comp.fragment_id
                        )))
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl))
                        if !fragments.contains_key(&fl.fragment_id) =>
                    {
                        Some(ProtocolError::Validation(format!(
                            "For loop references non-existent fragment ID: {}",
                            fl.fragment_id
                        )))
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic))
                        if !fragments.contains_key(&ic.fragment_id) =>
                    {
                        Some(ProtocolError::Validation(format!(
                            "If condition references non-existent fragment ID: {}",
                            ic.fragment_id
                        )))
                    }
                    Some(web_ui_fragment::Fragment::Attribute(attr))
                        if !attr.template.is_empty() && !fragments.contains_key(&attr.template) =>
                    {
                        Some(ProtocolError::Validation(format!(
                            "Attribute references non-existent template fragment ID: {}",
                            attr.template
                        )))
                    }
                    Some(web_ui_fragment::Fragment::Boundary(boundary))
                        if !fragments.contains_key(&boundary.owner_fragment_id) =>
                    {
                        Some(Self::missing_boundary_owner_error(boundary))
                    }
                    Some(web_ui_fragment::Fragment::Boundary(boundary))
                        if !boundary.fallback_fragment_id.is_empty()
                            && !fragments.contains_key(&boundary.fallback_fragment_id) =>
                    {
                        Some(Self::missing_boundary_fallback_error(boundary))
                    }
                    Some(web_ui_fragment::Fragment::Route(route)) => {
                        Self::validate_route_references(route, fragments)
                    }
                    _ => None,
                })
        });

        if let Some(err) = invalid_ref {
            return Err(err);
        }
        if !self.hydration_reads.is_empty() {
            self.validate_hydration_reads()?;
        }

        let mut declaration_ids = HashSet::new();
        let mut owner_names = HashSet::new();
        for fragment_list in fragments.values() {
            let mut open: Option<u32> = None;
            for fragment in &fragment_list.fragments {
                match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::BoundaryEnd(declaration_id)) => {
                        match open.take() {
                            Some(open_id) if open_id == *declaration_id => {}
                            _ => {
                                return Err(Self::unbalanced_boundary_tape_error(*declaration_id));
                            }
                        }
                    }
                    Some(web_ui_fragment::Fragment::Boundary(boundary)) => {
                        if open.is_some() {
                            return Err(Self::unbalanced_boundary_tape_error(
                                boundary.declaration_id,
                            ));
                        }
                        open = Some(boundary.declaration_id);
                        if boundary.name.trim().is_empty() {
                            return Err(Self::empty_boundary_name_error(boundary));
                        }
                        if boundary
                            .key
                            .as_ref()
                            .is_some_and(|key| key.trim().is_empty())
                        {
                            return Err(Self::empty_boundary_key_error(boundary));
                        }
                        if !declaration_ids.insert(boundary.declaration_id) {
                            return Err(Self::duplicate_boundary_id_error(boundary));
                        }
                        if !owner_names.insert((&boundary.owner_fragment_id, &boundary.name)) {
                            return Err(Self::duplicate_boundary_name_error(boundary));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(declaration_id) = open {
                return Err(Self::unterminated_boundary_tape_error(declaration_id));
            }
        }

        Ok(())
    }

    /// Validate that all fragment references point to existing fragment IDs.
    fn validate_protocol(protocol: Self) -> Result<Self> {
        protocol.validate()?;
        Ok(protocol)
    }

    fn validate_hydration_reads(&self) -> Result<()> {
        for (owner, plan) in &self.hydration_reads {
            let valid_node = |node: u32| (node as usize) < plan.nodes.len();
            let valid_owner = self.components.contains_key(owner);
            let sorted_roots = plan.roots.windows(2).all(|pair| pair[0].key < pair[1].key);
            let valid_roots = plan.roots.iter().all(|root| {
                !root.key.is_empty() && !root.key.contains('.') && valid_node(root.node)
            });
            let valid_edges = plan.nodes.iter().all(|node| {
                node.repeats.iter().all(|edge| valid_node(edge.item))
                    && node.scopes.iter().all(|edge| {
                        valid_node(edge.node)
                            && (edge.lazy_fragment.is_empty()
                                || (plan.has_lazy_edges
                                    && self.client_fragments.get(&edge.lazy_fragment).is_some_and(
                                        |fragment| {
                                            fragment.entry
                                                && self.components.contains_key(&fragment.owner)
                                        },
                                    )))
                    })
            });
            if !valid_owner || !sorted_roots || !valid_roots || !valid_edges {
                return Err(ProtocolError::Validation(format!(
                    "invalid compiled hydration read plan for component '{owner}'"
                )));
            }
        }
        Ok(())
    }

    fn validate_route_references(
        root: &WebUiFragmentRoute,
        fragments: &WebUIFragmentRecords,
    ) -> Option<ProtocolError> {
        let mut pending = vec![root];
        while let Some(route) = pending.pop() {
            for (kind, fragment_id) in [
                ("component", route.fragment_id.as_str()),
                ("content", route.content_fragment_id.as_str()),
            ] {
                if !fragment_id.is_empty() && !fragments.contains_key(fragment_id) {
                    return Some(Self::missing_route_reference_error(kind, fragment_id));
                }
            }
            pending.extend(route.children.iter());
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn unbalanced_boundary_tape_error(declaration_id: u32) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Boundary declaration {declaration_id} has an unbalanced inline tape marker"
        ))
    }

    #[cold]
    #[inline(never)]
    fn unterminated_boundary_tape_error(declaration_id: u32) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Boundary declaration {declaration_id} is missing its end marker"
        ))
    }

    #[cold]
    #[inline(never)]
    fn missing_boundary_owner_error(boundary: &WebUiFragmentBoundary) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Boundary declaration {} references non-existent owner fragment ID: {}",
            boundary.declaration_id, boundary.owner_fragment_id
        ))
    }

    #[cold]
    #[inline(never)]
    fn missing_boundary_fallback_error(boundary: &WebUiFragmentBoundary) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Boundary declaration {} references non-existent fallback fragment ID: {}",
            boundary.declaration_id, boundary.fallback_fragment_id
        ))
    }

    #[cold]
    #[inline(never)]
    fn empty_boundary_name_error(boundary: &WebUiFragmentBoundary) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Boundary declaration {} has an empty authored name",
            boundary.declaration_id
        ))
    }

    #[cold]
    #[inline(never)]
    fn empty_boundary_key_error(boundary: &WebUiFragmentBoundary) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Boundary declaration {} has an empty key expression",
            boundary.declaration_id
        ))
    }

    #[cold]
    #[inline(never)]
    fn duplicate_boundary_id_error(boundary: &WebUiFragmentBoundary) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Duplicate boundary declaration ID: {}",
            boundary.declaration_id
        ))
    }

    #[cold]
    #[inline(never)]
    fn duplicate_boundary_name_error(boundary: &WebUiFragmentBoundary) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Duplicate boundary name '{}' in owner fragment '{}'",
            boundary.name, boundary.owner_fragment_id
        ))
    }

    #[cold]
    #[inline(never)]
    fn missing_route_reference_error(kind: &str, fragment_id: &str) -> ProtocolError {
        ProtocolError::Validation(format!(
            "Route {kind} references non-existent fragment ID: {fragment_id}"
        ))
    }

    /// Serialize protocol to pretty JSON (for debug/inspect output only).
    pub fn to_json_pretty(&self) -> std::result::Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Serialize protocol to protobuf binary format.
    pub fn to_protobuf(&self) -> Result<Vec<u8>> {
        let len = self.encoded_len();
        let mut buf = Vec::with_capacity(len);
        self.encode(&mut buf)
            .map_err(|e| ProtocolError::Validation(format!("Protobuf encode error: {e}")))?;
        Ok(buf)
    }

    /// Serialize protocol to deterministic protobuf binary format with all map
    /// entries emitted in ascending key order.
    pub fn to_protobuf_deterministic(&self) -> Result<Vec<u8>> {
        let Self {
            fragments,
            tokens,
            components,
            css_strategy,
            initial_state_strategy,
            module_preloads,
            component_render_css,
            style_closures,
            style_chunks,
            component_asset_style_preloads,
            build_id,
            client_fragments,
            asset_base,
            hydration_reads,
        } = self;

        let mut buf = Vec::with_capacity(self.encoded_len());
        encode_sorted_message_map(1, fragments, &mut buf);
        prost::encoding::string::encode_repeated(2, tokens, &mut buf);
        encode_sorted_message_map(3, components, &mut buf);
        if *css_strategy != 0 {
            prost::encoding::int32::encode(4, css_strategy, &mut buf);
        }
        if *initial_state_strategy != 0 {
            prost::encoding::int32::encode(6, initial_state_strategy, &mut buf);
        }
        prost::encoding::string::encode_repeated(7, module_preloads, &mut buf);
        if !component_render_css.is_empty() {
            prost::encoding::string::encode(9, component_render_css, &mut buf);
        }
        encode_sorted_message_map(10, style_closures, &mut buf);
        prost::encoding::message::encode_repeated(11, style_chunks, &mut buf);
        prost::encoding::message::encode_repeated(12, component_asset_style_preloads, &mut buf);
        if !build_id.is_empty() {
            prost::encoding::string::encode(13, build_id, &mut buf);
        }
        encode_sorted_message_map(14, client_fragments, &mut buf);
        if !asset_base.is_empty() {
            prost::encoding::string::encode(15, asset_base, &mut buf);
        }
        encode_sorted_message_map(16, hydration_reads, &mut buf);
        Ok(buf)
    }

    /// Deserialize protocol from protobuf binary bytes with validation.
    pub fn from_protobuf(bytes: &[u8]) -> Result<Self> {
        let protocol = Self::decode(bytes)
            .map_err(|e| ProtocolError::Validation(format!("Protobuf decode error: {e}")))?;
        Self::validate_protocol(protocol)
    }

    /// Read and deserialize a protobuf file with validation.
    pub fn from_protobuf_file<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_protobuf(&bytes)
    }

    /// Write protocol to a protobuf file.
    pub fn to_protobuf_file<P: AsRef<std::path::Path>>(&self, path: P) -> Result<()> {
        let bytes = self.to_protobuf()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }
}

fn encode_sorted_message_map<V: Message>(tag: u32, map: &HashMap<String, V>, buf: &mut Vec<u8>) {
    if map.is_empty() {
        return;
    }
    let mut entries: Vec<(&String, &V)> = map.iter().collect();
    entries.sort_unstable_by_key(|(a, _)| *a);
    for (key, value) in entries {
        let key_len = if key.is_empty() {
            0
        } else {
            prost::encoding::string::encoded_len(1, key)
        };
        let val_len = prost::encoding::message::encoded_len(2, value);
        let entry_len = key_len + val_len;
        prost::encoding::encode_key(tag, prost::encoding::WireType::LengthDelimited, buf);
        prost::encoding::encode_varint(entry_len as u64, buf);
        if !key.is_empty() {
            prost::encoding::string::encode(1, key, buf);
        }
        prost::encoding::message::encode(2, value, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_is_an_extended_if_without_legacy_json_aliases() {
        let lazy = WebUIFragment::lazy_if(ConditionExpr::identifier("shown"), "body");
        assert!(
            matches!(lazy.fragment, Some(web_ui_fragment::Fragment::IfCond(ref condition)) if condition.lazy)
        );
        for legacy in [
            r#"{"condition":null,"fragment_id":"body"}"#,
            r#"{"condition":null,"fragment_id":"body","deferred":true}"#,
            r#"{"condition":null,"fragment_id":"body","lazy":true,"deferred":true}"#,
        ] {
            assert!(serde_json::from_str::<WebUIFragmentIf>(legacy).is_err());
        }
        let current: WebUIFragmentIf =
            serde_json::from_str(r#"{"condition":null,"fragment_id":"body","lazy":true}"#).unwrap();
        assert!(current.lazy);
    }

    #[test]
    fn client_fragments_are_payloads_without_component_ownership() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.client_fragments.insert(
            "owner::lazy:body".into(),
            ClientFragmentData {
                owner: "owner".into(),
                template_json: r#"{"h":"<p>Body</p>"}"#.into(),
                ..Default::default()
            },
        );
        let payload = protocol.client_template("owner::lazy:body").unwrap();
        assert_eq!(payload.metadata, r#"{"h":"<p>Body</p>"}"#);
        assert!(payload.legacy_html.is_empty());
        assert!(protocol.components.is_empty());
    }

    #[test]
    fn fragment_state_inherits_authored_owner_contract_without_a_new_state_boundary() {
        let mut fragment = ClientFragmentData {
            state_keys: vec!["body".into()],
            ..Default::default()
        };
        let mut owner = ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["owner".into(), "body".into()],
            ..Default::default()
        };
        fragment.inherit_owner_state(&owner);
        assert_eq!(fragment.state_keys, ["body", "owner"]);
        assert_eq!(fragment.state_mode, Some(StateProjectionMode::Keys as i32));
        owner.hydration_mode = StateProjectionMode::All as i32;
        fragment.inherit_owner_state(&owner);
        assert_eq!(fragment.state_mode, Some(StateProjectionMode::All as i32));
        assert!(fragment.state_keys.is_empty());
    }

    fn sample_protocol() -> WebUIProtocol {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Hello, WebUI!\n"),
                    WebUIFragment::for_loop("person", "people", "for-1"),
                    WebUIFragment::signal("description", true),
                    WebUIFragment::if_cond(ConditionExpr::identifier("contact"), "if-1"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "for-1".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("person.name", false)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-1".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("contact-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "contact-card".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Hello, "),
                    WebUIFragment::signal("name", false),
                ],
                contains_boundary: false,
            },
        );
        WebUIProtocol::new(fragments)
    }

    fn add_style_component(
        protocol: &mut WebUIProtocol,
        tag: &str,
        uses_shadow_dom: bool,
        has_css: bool,
    ) {
        protocol
            .fragments
            .entry(tag.to_string())
            .or_insert_with(|| FragmentList {
                fragments: Vec::new(),
                contains_boundary: false,
            });
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                css: has_css.then(|| format!(".{tag}{{}}")).unwrap_or_default(),
                uses_shadow_dom,
                ..Default::default()
            },
        );
    }

    #[test]
    fn style_closure_preserves_order_deduplicates_and_cuts_at_shadow() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("light-a"),
                    WebUIFragment::component("light-b"),
                    WebUIFragment::component("no-css"),
                    WebUIFragment::component("shadow-cut"),
                    WebUIFragment::component("after-cut"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "light-a".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("shared-light")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "light-b".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("shared-light")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "no-css".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("styled-descendant")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "shadow-cut".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("shadow-descendant")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        for tag in [
            "light-a",
            "light-b",
            "shared-light",
            "styled-descendant",
            "shadow-descendant",
            "after-cut",
        ] {
            add_style_component(&mut protocol, tag, false, true);
        }
        add_style_component(&mut protocol, "no-css", false, false);
        add_style_component(&mut protocol, "shadow-cut", true, true);

        protocol.populate_style_closures(&["index.html"]);

        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            [
                "light-a",
                "shared-light",
                "light-b",
                "styled-descendant",
                "after-cut",
            ]
        );
        assert_eq!(
            protocol
                .style_closure("shadow-cut")
                .expect("Shadow closure"),
            ["shadow-cut", "shadow-descendant"]
        );
    }

    #[test]
    fn style_closure_follows_dynamic_dependencies_but_not_routes() {
        let nested_route = WebUiFragmentRoute {
            fragment_id: "nested-route".to_string(),
            ..Default::default()
        };
        let route = WebUiFragmentRoute {
            fragment_id: "route-body".to_string(),
            children: vec![nested_route],
            pending_component: "route-pending".to_string(),
            error_component: "route-error".to_string(),
            ..Default::default()
        };
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::for_loop("item", "items", "for-body"),
                    WebUIFragment::if_cond(ConditionExpr::identifier("show"), "if-body"),
                    WebUIFragment::attribute_template("title", "attribute-body"),
                    WebUIFragment::route_from(route),
                ],
                contains_boundary: false,
            },
        );
        for (fragment, component) in [
            ("for-body", "for-card"),
            ("if-body", "if-card"),
            ("attribute-body", "attribute-card"),
        ] {
            fragments.insert(
                fragment.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component(component)],
                    contains_boundary: false,
                },
            );
        }
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        for tag in [
            "for-card",
            "if-card",
            "attribute-card",
            "route-body",
            "nested-route",
            "route-pending",
            "route-error",
        ] {
            add_style_component(&mut protocol, tag, false, true);
        }
        protocol.fragments.insert(
            "route-body".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );

        protocol.populate_style_closures(&["index.html"]);

        // Entry-level `<if>` bodies get their own closure so false branches do
        // not leak exclusive Light CSS into the entry document's static closure.
        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            ["for-card", "attribute-card"]
        );
        assert_eq!(
            protocol.style_closure("if-body").expect("entry if closure"),
            ["if-card"]
        );
        assert_eq!(
            protocol
                .style_closure("route-body")
                .expect("route body closure"),
            ["route-body"]
        );
        assert_eq!(
            protocol
                .style_closure("nested-route")
                .expect("nested route closure"),
            ["nested-route"]
        );
    }

    #[test]
    fn style_closure_keeps_nested_routes_out_of_shadow_outlet_tree() {
        let child_route = WebUiFragmentRoute {
            fragment_id: "dashboard-page".to_string(),
            pending_component: "dashboard-pending".to_string(),
            error_component: "dashboard-error".to_string(),
            ..Default::default()
        };
        let route = WebUiFragmentRoute {
            fragment_id: "app-shell".to_string(),
            children: vec![child_route],
            pending_component: "shell-pending".to_string(),
            error_component: "shell-error".to_string(),
            ..Default::default()
        };
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(route)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("shell-header"),
                    WebUIFragment::component("route-layout"),
                    WebUIFragment::component("shell-footer"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "route-layout".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "dashboard-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("contact-card")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        for tag in [
            "shell-header",
            "route-layout",
            "shell-footer",
            "dashboard-page",
            "contact-card",
            "dashboard-pending",
            "dashboard-error",
            "shell-pending",
            "shell-error",
        ] {
            add_style_component(&mut protocol, tag, false, true);
        }
        add_style_component(&mut protocol, "app-shell", true, true);

        protocol.populate_style_closures(&["index.html"]);

        assert!(protocol
            .style_closure("index.html")
            .expect("entry closure")
            .is_empty());
        assert_eq!(
            protocol
                .style_closure("app-shell")
                .expect("Shadow shell closure"),
            ["app-shell", "shell-header", "route-layout", "shell-footer"]
        );
        assert_eq!(
            protocol
                .style_closure("dashboard-page")
                .expect("active route closure"),
            ["dashboard-page", "contact-card"]
        );
    }

    #[test]
    fn style_closure_keeps_routes_out_of_nested_shadow_outlet_component() {
        let route = WebUiFragmentRoute {
            fragment_id: "light-shell".to_string(),
            children: vec![WebUiFragmentRoute {
                fragment_id: "dashboard-page".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(route)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "light-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("shadow-layout")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "shadow-layout".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "dashboard-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("contact-card")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        for tag in ["light-shell", "dashboard-page", "contact-card"] {
            add_style_component(&mut protocol, tag, false, true);
        }
        add_style_component(&mut protocol, "shadow-layout", true, true);

        protocol.populate_style_closures(&["index.html"]);

        assert!(protocol
            .style_closure("index.html")
            .expect("entry closure")
            .is_empty());
        assert_eq!(
            protocol
                .style_closure("light-shell")
                .expect("route shell closure"),
            ["light-shell"]
        );
        assert_eq!(
            protocol
                .style_closure("shadow-layout")
                .expect("nested Shadow closure"),
            ["shadow-layout"]
        );
        assert_eq!(
            protocol
                .style_closure("dashboard-page")
                .expect("active route closure"),
            ["dashboard-page", "contact-card"]
        );
    }

    #[test]
    fn style_closure_guards_same_tag_cycles_and_is_deterministic() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("cycle-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "cycle-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("cycle-card")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        add_style_component(&mut protocol, "cycle-card", false, true);

        protocol.populate_style_closures(&["index.html"]);
        let first = protocol.style_closures.clone();
        protocol.populate_style_closures(&["index.html"]);

        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            ["cycle-card"]
        );
        assert_eq!(
            protocol
                .style_closure("cycle-card")
                .expect("component closure"),
            ["cycle-card"]
        );
        assert_eq!(protocol.style_closures, first);
    }

    #[test]
    fn style_closure_populates_empty_roots_without_resources() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("light-shell")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "light-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("shadow-card")],
                contains_boundary: false,
            },
        );
        fragments.insert("shadow-card".to_string(), FragmentList::default());
        let mut protocol = WebUIProtocol::new(fragments);
        add_style_component(&mut protocol, "light-shell", false, false);
        add_style_component(&mut protocol, "shadow-card", true, false);

        protocol.populate_style_closures(&["index.html"]);

        assert_eq!(protocol.style_closures.len(), 3);
        for root in ["index.html", "light-shell", "shadow-card"] {
            assert_eq!(protocol.style_closure(root), Some([].as_slice()));
        }
    }

    #[test]
    fn style_closure_roundtrips() {
        let mut protocol = sample_protocol();
        protocol.set_css_strategy(CssStrategy::Link);
        protocol.components.insert(
            "contact-card".to_string(),
            ComponentData {
                css_href: "/contact-card.css".to_string(),
                ..Default::default()
            },
        );
        protocol.populate_style_closures(&["index.html"]);

        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");
        assert_eq!(
            decoded.style_closure("index.html").expect("entry closure"),
            &[] as &[String]
        );
        assert_eq!(
            decoded.style_closure("if-1").expect("entry if closure"),
            ["contact-card"]
        );
    }

    #[test]
    fn current_json_requires_style_and_component_shadow_metadata() {
        let mut protocol = sample_protocol();
        protocol.components.insert(
            "my-card".to_string(),
            ComponentData {
                uses_shadow_dom: false,
                ..Default::default()
            },
        );
        protocol.populate_style_closures(&["index.html"]);
        let current = serde_json::to_value(&protocol).expect("JSON encode failed");

        let mut missing_closures = current.clone();
        missing_closures
            .as_object_mut()
            .expect("protocol JSON object")
            .remove("style_closures");
        assert!(serde_json::from_value::<WebUIProtocol>(missing_closures).is_err());

        let mut missing_shadow_dom = current;
        missing_shadow_dom["components"]["my-card"]
            .as_object_mut()
            .expect("component JSON object")
            .remove("uses_shadow_dom");
        assert!(serde_json::from_value::<WebUIProtocol>(missing_shadow_dom).is_err());

        let mut legacy_root = serde_json::to_value(&protocol).expect("JSON encode failed");
        legacy_root["dom_strategy"] = serde_json::json!(0);
        assert!(serde_json::from_value::<WebUIProtocol>(legacy_root).is_err());

        let mut legacy_component = serde_json::to_value(&protocol).expect("JSON encode failed");
        legacy_component["components"]["my-card"]["effective_dom_strategy"] = serde_json::json!(0);
        assert!(serde_json::from_value::<WebUIProtocol>(legacy_component).is_err());
    }

    #[test]
    fn component_style_resource_uses_the_active_strategy_field() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.components.insert(
            "my-card".to_string(),
            ComponentData {
                css: ".card{}".to_string(),
                css_href: "/my-card.css".to_string(),
                ..Default::default()
            },
        );

        protocol.set_css_strategy(CssStrategy::Link);
        assert_eq!(
            protocol.component_style_resource("my-card"),
            Some("/my-card.css")
        );
        protocol.set_css_strategy(CssStrategy::Style);
        assert_eq!(
            protocol.component_style_resource("my-card"),
            Some(".card{}")
        );
        protocol.set_css_strategy(CssStrategy::Module);
        assert_eq!(
            protocol.component_style_resource("my-card"),
            Some(".card{}")
        );
        assert_eq!(protocol.component_style_resource("missing-card"), None);
    }

    #[test]
    fn declared_link_strategy_does_not_infer_module_from_css_bytes() {
        let mut protocol = WebUIProtocol::default();
        protocol.components.insert(
            "my-card".to_string(),
            ComponentData {
                css: ".card{}".to_string(),
                ..Default::default()
            },
        );
        assert_eq!(protocol.css_strategy(), CssStrategy::Link);
        assert_eq!(protocol.component_style_resource("my-card"), None);
    }

    #[test]
    fn test_protobuf_module_preloads_roundtrip_preserves_order() {
        // Order is load-bearing: preloads are issued in document order over one
        // connection, and a measured 125 ms swing separates largest-first from
        // smallest-first. A reordering encoder would silently erase the win.
        let mut protocol = sample_protocol();
        protocol.module_preloads = vec![
            "/chunk-big.js".to_string(),
            "/chunk-mid.js".to_string(),
            "/chunk-small.js".to_string(),
        ];

        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");

        assert_eq!(decoded.module_preloads, protocol.module_preloads);
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protobuf_no_module_preloads_is_absent_from_the_wire() {
        // Builds without hints must not pay a byte for the field.
        let protocol = sample_protocol();
        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");

        assert!(decoded.module_preloads.is_empty());
        assert!(
            !bytes.windows(2).any(|w| w == [0x3a, 0x00]),
            "an empty repeated field must not be encoded"
        );
    }

    #[test]
    fn test_protobuf_asset_base_roundtrips_and_is_free_when_unset() {
        let mut protocol = sample_protocol();
        let without = protocol.to_protobuf().expect("encode failed");
        assert!(WebUIProtocol::from_protobuf(&without)
            .expect("decode failed")
            .asset_base
            .is_empty());

        protocol.asset_base = "https://cdn.example.com/app/".to_string();
        let with = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&with).expect("decode failed");
        assert_eq!(decoded.asset_base, "https://cdn.example.com/app/");
        assert_eq!(protocol, decoded);
        // One tag byte and one length byte: an unset base costs nothing.
        assert_eq!(with.len(), without.len() + 2 + protocol.asset_base.len());
    }

    #[test]
    fn test_protobuf_decode_rejects_an_invalid_asset_base() {
        for (base, rule) in [
            ("https://cdn.example.com/app", "must end with '/'"),
            ("/static\"><script>/", "must not contain"),
            ("javascript:alert(1)/", "only http:// and https://"),
        ] {
            let mut protocol = sample_protocol();
            protocol.asset_base = base.to_string();
            let bytes = protocol.to_protobuf().expect("encode failed");
            let error = WebUIProtocol::from_protobuf(&bytes).expect_err(base);
            assert!(error.to_string().contains(rule), "{error}");
        }
    }

    #[test]
    fn test_component_asset_style_preloads_roundtrip_preserves_generated_hrefs() {
        let mut protocol = sample_protocol();
        protocol.component_asset_style_preloads = vec![ComponentAssetStylePreload {
            root: "lazy-panel".to_string(),
            style_hrefs: vec![
                "/assets/lazy-panel-e5f6a7b8.css".to_string(),
                "/assets/shared-detail-10203040.css".to_string(),
            ],
        }];

        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");

        assert_eq!(
            decoded.component_asset_style_preloads,
            protocol.component_asset_style_preloads
        );
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protobuf_boundary_fragment_roundtrip() {
        let mut protocol = sample_protocol();
        let main = protocol
            .fragments
            .get_mut("index.html")
            .expect("sample entry exists");
        main.fragments.push(WebUIFragment::boundary(
            7,
            "index.html",
            "weather shell",
            Some("forecast.id".to_string()),
        ));
        main.fragments
            .push(WebUIFragment::raw("<weather-panel></weather-panel>"));
        main.fragments.push(WebUIFragment::boundary_end(7));
        main.contains_boundary = true;

        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");

        let starts: Vec<&WebUiFragmentBoundary> = decoded.fragments["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(web_ui_fragment::Fragment::Boundary(boundary)) => Some(boundary.as_ref()),
                _ => None,
            })
            .collect();
        let ends: Vec<u32> = decoded.fragments["index.html"]
            .fragments
            .iter()
            .filter_map(|fragment| match fragment.fragment.as_ref() {
                Some(web_ui_fragment::Fragment::BoundaryEnd(id)) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(starts.len(), 1, "start marker survives roundtrip");
        assert_eq!(ends, vec![7], "compact end marker survives roundtrip");
        let boundary = starts[0];
        assert_eq!(boundary.declaration_id, 7);
        assert_eq!(boundary.owner_fragment_id, "index.html");
        assert_eq!(boundary.name, "weather shell");
        assert_eq!(boundary.key.as_deref(), Some("forecast.id"));
        assert!(boundary.fallback_fragment_id.is_empty());
        assert!(!boundary.deferrable);
        assert!(decoded.fragments["index.html"].contains_boundary);
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protobuf_boundary_deferrable_and_fallback_roundtrip() {
        let mut protocol = sample_protocol();
        protocol.fragments.insert(
            "boundary_fallback_0".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>loading</span>")],
                contains_boundary: false,
            },
        );
        let main = protocol
            .fragments
            .get_mut("index.html")
            .expect("sample entry exists");
        main.fragments.push(WebUIFragment {
            fragment: Some(web_ui_fragment::Fragment::Boundary(Box::new(
                WebUiFragmentBoundary {
                    declaration_id: 2,
                    owner_fragment_id: "index.html".to_string(),
                    name: "hero".to_string(),
                    key: None,
                    may_repeat: false,
                    fallback_fragment_id: "boundary_fallback_0".to_string(),
                    deferrable: true,
                },
            ))),
        });
        main.fragments.push(WebUIFragment::raw("<p>real</p>"));
        main.fragments.push(WebUIFragment::boundary_end(2));
        main.contains_boundary = true;

        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");
        let Some(web_ui_fragment::Fragment::Boundary(boundary)) = decoded.fragments["index.html"]
            .fragments
            .iter()
            .find_map(|f| {
                matches!(
                    f.fragment.as_ref(),
                    Some(web_ui_fragment::Fragment::Boundary(_))
                )
                .then_some(f.fragment.as_ref())
            })
            .flatten()
        else {
            panic!("expected boundary start fragment");
        };
        assert_eq!(boundary.fallback_fragment_id, "boundary_fallback_0");
        assert!(boundary.deferrable);
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protocol_rejects_missing_boundary_fallback_fragment() {
        let mut protocol = sample_protocol();
        let main = protocol
            .fragments
            .get_mut("index.html")
            .expect("sample entry exists");
        main.fragments.push(WebUIFragment {
            fragment: Some(web_ui_fragment::Fragment::Boundary(Box::new(
                WebUiFragmentBoundary {
                    declaration_id: 0,
                    owner_fragment_id: "index.html".to_string(),
                    name: "hero".to_string(),
                    key: None,
                    may_repeat: false,
                    fallback_fragment_id: "missing_fallback".to_string(),
                    deferrable: true,
                },
            ))),
        });
        main.fragments.push(WebUIFragment::boundary_end(0));
        let bytes = protocol.to_protobuf().expect("encode failed");
        let err = WebUIProtocol::from_protobuf(&bytes)
            .expect_err("missing fallback fragment must fail validation");
        assert!(err.to_string().contains("missing_fallback"));
    }

    #[test]
    fn test_protocol_rejects_unbalanced_boundary_tape() {
        let tape_cases: [(&str, Vec<WebUIFragment>); 3] = [
            (
                "start without end",
                vec![WebUIFragment::boundary(0, "index.html", "ready", None)],
            ),
            ("end without start", vec![WebUIFragment::boundary_end(0)]),
            (
                "nested start",
                vec![
                    WebUIFragment::boundary(0, "index.html", "outer", None),
                    WebUIFragment::boundary(1, "index.html", "inner", None),
                    WebUIFragment::boundary_end(1),
                    WebUIFragment::boundary_end(0),
                ],
            ),
        ];
        for (label, fragments) in tape_cases {
            let protocol = WebUIProtocol::new(HashMap::from([(
                "index.html".to_string(),
                FragmentList {
                    fragments,
                    contains_boundary: true,
                },
            )]));
            let bytes = protocol.to_protobuf().expect("encode failed");
            let error =
                WebUIProtocol::from_protobuf(&bytes).expect_err("unbalanced tape must be rejected");
            assert!(
                error.to_string().contains("Boundary"),
                "{label}: unexpected error {error}"
            );
        }
    }

    #[test]
    fn test_protocol_has_no_fixed_streaming_boundary_table() {
        let json = sample_protocol().to_json_pretty().expect("serialize JSON");
        assert!(!json.contains("streaming_boundaries"));
        assert!(!json.contains("StreamingBoundaryList"));
    }

    #[test]
    fn test_per_component_and_chunk_css_strategy_roundtrip_and_validation() {
        let mut protocol = sample_protocol();
        protocol.css_strategy = CssStrategy::Link as i32;
        protocol.components.insert(
            "inline-badge".to_string(),
            ComponentData {
                css: ".badge { color: red; }".to_string(),
                css_strategy: Some(CssStrategy::Style as i32),
                ..Default::default()
            },
        );
        protocol.style_chunks.push(StyleChunk {
            name: "chunk_style_0".to_string(),
            css: ".badge { color: red; }".to_string(),
            css_strategy: Some(CssStrategy::Style as i32),
            ..Default::default()
        });

        let bytes = protocol.to_protobuf().expect("encode valid overrides");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode valid overrides");
        assert_eq!(
            decoded.component_css_strategy("inline-badge"),
            CssStrategy::Style
        );
        assert_eq!(
            decoded.style_chunk_css_strategy(&decoded.style_chunks[0]),
            CssStrategy::Style
        );

        let mut bad_comp = protocol.clone();
        bad_comp
            .components
            .get_mut("inline-badge")
            .expect("component exists")
            .css_strategy = Some(99);
        let bad_comp_bytes = bad_comp.to_protobuf().expect("encode bad component");
        let comp_err = WebUIProtocol::from_protobuf(&bad_comp_bytes)
            .expect_err("unknown component css_strategy must fail validation");
        assert!(comp_err.to_string().contains("inline-badge"));

        let mut bad_chunk = protocol;
        bad_chunk.style_chunks[0].css_strategy = Some(77);
        let bad_chunk_bytes = bad_chunk.to_protobuf().expect("encode bad chunk");
        let chunk_err = WebUIProtocol::from_protobuf(&bad_chunk_bytes)
            .expect_err("unknown style chunk css_strategy must fail validation");
        assert!(chunk_err.to_string().contains("chunk_style_0"));
    }

    #[test]
    fn test_protobuf_all_fragment_types() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("text"),
                    WebUIFragment::component("comp"),
                    WebUIFragment::for_loop("x", "xs", "loop"),
                    WebUIFragment::signal("sig", true),
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate("a", ComparisonOperator::GreaterThan, "1"),
                        "cond",
                    ),
                    WebUIFragment::boundary(0, "main", "ready", None),
                    WebUIFragment::boundary_end(0),
                ],
                contains_boundary: true,
            },
        );
        fragments.insert(
            "comp".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("c")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "loop".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("l")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "cond".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("i")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "boundary".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("b")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let bytes = protocol.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protobuf_all_comparison_operators() {
        let ops = [
            ComparisonOperator::GreaterThan,
            ComparisonOperator::LessThan,
            ComparisonOperator::Equal,
            ComparisonOperator::NotEqual,
            ComparisonOperator::GreaterThanOrEqual,
            ComparisonOperator::LessThanOrEqual,
        ];
        for op in &ops {
            let mut fragments = HashMap::new();
            fragments.insert(
                "main".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::if_cond(
                        ConditionExpr::predicate("a", *op, "b"),
                        "then",
                    )],
                    contains_boundary: false,
                },
            );
            fragments.insert(
                "then".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("ok")],
                    contains_boundary: false,
                },
            );
            let p = WebUIProtocol::new(fragments);
            let bytes = p.to_protobuf().unwrap();
            let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
            assert_eq!(p, decoded);
        }
    }

    #[test]
    fn test_protobuf_nested_conditions() {
        let nested = ConditionExpr::compound(
            ConditionExpr::predicate("user.role", ComparisonOperator::Equal, "admin"),
            LogicalOperator::And,
            ConditionExpr::negated(ConditionExpr::predicate(
                "user.disabled",
                ComparisonOperator::Equal,
                "true",
            )),
        );

        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(nested, "then")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "then".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("ok")],
                contains_boundary: false,
            },
        );
        let p = WebUIProtocol::new(fragments);
        let bytes = p.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        assert_eq!(p, decoded);
    }

    #[test]
    fn test_protobuf_compound_or_condition() {
        let compound = ConditionExpr::compound(
            ConditionExpr::identifier("isAdmin"),
            LogicalOperator::Or,
            ConditionExpr::identifier("isEditor"),
        );

        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(compound, "body")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "body".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("yes")],
                contains_boundary: false,
            },
        );
        let p = WebUIProtocol::new(fragments);
        let bytes = p.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        assert_eq!(p, decoded);
    }

    #[test]
    fn test_protobuf_invalid_bytes() {
        let result = WebUIProtocol::from_protobuf(&[0xFF, 0xFF, 0xFF]);
        assert!(result.is_err());
    }

    #[test]
    fn test_protobuf_empty_bytes() {
        let result = WebUIProtocol::from_protobuf(&[]);
        assert!(result.is_ok());
        assert!(result.unwrap().fragments.is_empty());
    }

    #[test]
    fn test_protobuf_file_roundtrip() {
        let protocol = sample_protocol();
        let dir = std::env::temp_dir().join("webui-proto-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.bin");

        protocol.to_protobuf_file(&path).unwrap();
        let decoded = WebUIProtocol::from_protobuf_file(&path).unwrap();
        assert_eq!(protocol, decoded);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_protobuf_validation_catches_missing_reference() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("does-not-exist")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let buf = protocol.to_protobuf().unwrap();

        let result = WebUIProtocol::from_protobuf(&buf);
        assert!(result.is_err());
    }

    #[test]
    fn test_protobuf_validation_catches_missing_for_reference() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "missing-for")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let buf = protocol.to_protobuf().unwrap();

        let result = WebUIProtocol::from_protobuf(&buf);
        assert!(result.is_err());
        if let Err(ProtocolError::Validation(msg)) = result {
            assert!(msg.contains("missing-for"));
        }
    }

    #[test]
    fn test_protobuf_validation_catches_missing_if_reference() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("flag"),
                    "missing-if",
                )],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let buf = protocol.to_protobuf().unwrap();

        let result = WebUIProtocol::from_protobuf(&buf);
        assert!(result.is_err());
        if let Err(ProtocolError::Validation(msg)) = result {
            assert!(msg.contains("missing-if"));
        }
    }

    #[test]
    fn test_protobuf_signal_default_raw_false() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("name", false)],
                contains_boundary: false,
            },
        );
        let p = WebUIProtocol::new(fragments);
        let bytes = p.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        let frag = &decoded.fragments["main"].fragments[0];
        match frag.fragment.as_ref() {
            Some(web_ui_fragment::Fragment::Signal(s)) => {
                assert!(!s.raw);
                assert!(!s.raw_text_context);
            }
            _ => panic!("expected signal"),
        }
    }

    #[test]
    fn raw_text_signal_does_not_own_html_range() {
        let fragment = WebUIFragment::raw_text_signal("tokens.light", true);
        match fragment.fragment.as_ref() {
            Some(web_ui_fragment::Fragment::Signal(signal)) => {
                assert!(signal.raw);
                assert!(signal.raw_text_context);
            }
            _ => panic!("expected signal"),
        }
    }

    #[test]
    fn test_protocol_new_has_empty_tokens() {
        let protocol = WebUIProtocol::new(HashMap::new());
        assert!(protocol.tokens.is_empty());
        assert!(protocol.fragments.is_empty());
        assert_eq!(
            protocol.initial_state_strategy,
            InitialStateStrategy::Full as i32
        );
    }

    #[test]
    fn test_projection_metadata_roundtrips() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "my-card".to_string(),
            ComponentData {
                hydration_keys: vec!["name".to_string()],
                hydration_mode: StateProjectionMode::Keys as i32,
                navigation_mode: Some(StateProjectionMode::All as i32),
                ..Default::default()
            },
        );

        let bytes = protocol.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        assert_eq!(
            decoded.initial_state_strategy,
            InitialStateStrategy::Components as i32
        );
        let component = &decoded.components["my-card"];
        assert_eq!(component.hydration_mode, StateProjectionMode::Keys as i32);
        assert_eq!(component.hydration_keys, ["name"]);
        assert_eq!(
            component.navigation_mode,
            Some(StateProjectionMode::All as i32)
        );
        assert!(component.navigation_keys.is_empty());
    }

    #[test]
    fn hydration_read_plan_is_versioned_by_build_identity_and_checks_edges() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol
            .components
            .insert("my-card".into(), ComponentData::default());
        let mut plan = HydrationReadPlan {
            roots: vec![HydrationReadRoot {
                key: "selection".into(),
                node: 0,
                reaches_event: true,
            }],
            nodes: vec![HydrationReadNode {
                values: vec![HydrationReadPath {
                    path: vec![HydrationReadField {
                        key: "id".into(),
                        array_index: None,
                    }],
                    truthy: false,
                }],
                reads_event: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        protocol
            .hydration_reads
            .insert("my-card".into(), plan.clone());
        #[cfg(feature = "content-identity")]
        {
            let mut without_reads = protocol.clone();
            without_reads.hydration_reads.clear();
            without_reads.assign_build_id().unwrap();
            protocol.assign_build_id().unwrap();
            assert_ne!(protocol.build_id, without_reads.build_id);
        }
        let bytes = protocol.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        assert_eq!(decoded.hydration_reads, protocol.hydration_reads);
        protocol.retain_projected_read_plans();
        assert!(protocol.hydration_reads.contains_key("my-card"));
        protocol
            .components
            .get_mut("my-card")
            .unwrap()
            .hydration_keys = vec!["selection".into()];
        protocol.retain_projected_read_plans();
        assert!(protocol.hydration_reads.is_empty());

        let mut reserved = plan.clone();
        reserved.roots[0].key = "$webui".into();
        protocol.hydration_reads.insert("my-card".into(), reserved);
        protocol.retain_projected_read_plans();
        assert!(protocol.hydration_reads.is_empty());

        // A parent plan may gate a descendant's reads behind a valid entry lazy
        // fragment owned by that descendant, but must still reject non-entry or
        // unknown lazy fragments.
        protocol
            .components
            .insert("child-box".to_string(), ComponentData::default());
        protocol.client_fragments.insert(
            "child-box::lazy:@0".to_string(),
            ClientFragmentData {
                owner: "child-box".to_string(),
                entry: true,
                ..Default::default()
            },
        );
        protocol.client_fragments.insert(
            "child-box::block:0".to_string(),
            ClientFragmentData {
                owner: "child-box".to_string(),
                entry: false,
                ..Default::default()
            },
        );
        let mut valid_descendant_lazy = plan.clone();
        valid_descendant_lazy.has_lazy_edges = true;
        valid_descendant_lazy.nodes[0]
            .scopes
            .push(HydrationReadScope {
                node: 0,
                lazy_fragment: "child-box::lazy:@0".to_string(),
            });
        protocol
            .hydration_reads
            .insert("my-card".into(), valid_descendant_lazy);
        let bytes = protocol.to_protobuf().unwrap();
        assert!(WebUIProtocol::from_protobuf(&bytes).is_ok());

        let mut invalid_non_entry = plan.clone();
        invalid_non_entry.has_lazy_edges = true;
        invalid_non_entry.nodes[0].scopes.push(HydrationReadScope {
            node: 0,
            lazy_fragment: "child-box::block:0".to_string(),
        });
        protocol
            .hydration_reads
            .insert("my-card".into(), invalid_non_entry);
        let bytes = protocol.to_protobuf().unwrap();
        assert!(matches!(
            WebUIProtocol::from_protobuf(&bytes),
            Err(ProtocolError::Validation(message)) if message.contains("invalid compiled hydration read plan")
        ));

        plan.nodes[0].scopes.push(HydrationReadScope {
            node: 1,
            lazy_fragment: String::new(),
        });
        protocol.hydration_reads.insert("my-card".into(), plan);
        let bytes = protocol.to_protobuf().unwrap();
        assert!(matches!(
            WebUIProtocol::from_protobuf(&bytes),
            Err(ProtocolError::Validation(message)) if message.contains("invalid compiled hydration read plan")
        ));
    }

    #[test]
    fn test_component_uses_shadow_dom_roundtrips() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.components.insert(
            "my-card".to_string(),
            ComponentData {
                uses_shadow_dom: true,
                ..Default::default()
            },
        );

        let bytes = protocol.to_protobuf().unwrap();
        let decoded = WebUIProtocol::from_protobuf(&bytes).unwrap();
        assert!(decoded.component_uses_shadow_dom("my-card"));
        assert!(!decoded.component_uses_shadow_dom("missing-card"));
    }

    #[test]
    fn test_protobuf_route_fragment_all_fields() {
        let mut fragments = HashMap::new();
        let route_frag = WebUiFragment {
            fragment: Some(web_ui_fragment::Fragment::Route(WebUiFragmentRoute {
                path: "/users/:id/posts/:postId".to_string(),
                fragment_id: "user-posts".to_string(),
                exact: true,
                children: Vec::new(),
                allowed_query: "action,to,subject".to_string(),
                keep_alive: false,
                cache_tags: vec!["user:{id}".to_string(), "posts".to_string()],
                invalidates: vec!["posts".to_string(), "counts".to_string()],
                pending_component: "loading-skeleton".to_string(),
                error_component: "error-page".to_string(),
                content_fragment_id: String::new(),
                streaming_style_source: false,
            })),
        };
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![route_frag],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "user-posts".into(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("posts")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protobuf_route_validation_missing_fragment() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route("/test", "missing-fragment")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let buf = protocol.to_protobuf().expect("encode failed");
        let result = WebUIProtocol::from_protobuf(&buf);
        assert!(result.is_err());
        if let Err(ProtocolError::Validation(msg)) = result {
            assert!(msg.contains("missing-fragment"));
        }
    }

    #[test]
    fn test_protobuf_route_no_fragment_id_roundtrip() {
        let mut fragments = HashMap::new();
        let route_frag = WebUiFragment {
            fragment: Some(web_ui_fragment::Fragment::Route(WebUiFragmentRoute {
                path: "/old-path".to_string(),
                keep_alive: false,
                ..Default::default()
            })),
        };
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![route_frag],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_protobuf_roundtrip_with_tokens() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("Hello")],
                contains_boundary: false,
            },
        );
        let tokens = vec!["border-radius-m".to_string(), "color-primary".to_string()];
        let protocol = WebUIProtocol::with_tokens(fragments, tokens.clone());

        let bytes = protocol.to_protobuf().expect("encode failed");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode failed");

        assert_eq!(decoded.tokens, tokens);
        assert!(decoded.fragments.contains_key("index.html"));
    }

    #[test]
    fn test_fragment_size_stays_compact_with_boxed_virtual_config() {
        // Optional rare sub-configs (such as `WebUiFragmentFor.virtual_config`) must stay boxed so
        // they do not inflate every fragment in every decoded protocol.
        assert!(
            std::mem::size_of::<WebUIFragment>() <= 224,
            "WebUIFragment grew to {} bytes (expected <= 224)",
            std::mem::size_of::<WebUIFragment>()
        );
    }

    #[test]
    fn test_virtual_config_protobuf_and_json_roundtrip() {
        let vcfg = VirtualRepeatConfig {
            row_size: 48.0,
            table_cols: 3,
            count_path: "totalCount".to_string(),
            start_path: "windowStart".to_string(),
            row_unit: "px".to_string(),
            ..Default::default()
        };
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::for_loop_with_virtual("row", "rows", "for-virtual", Some(vcfg)),
                    WebUIFragment::for_loop("item", "items", "for-plain"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "for-virtual".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>row</div>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "for-plain".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<li>item</li>")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);

        let bytes = protocol.to_protobuf().expect("protobuf encode failed");
        let decoded_pb = WebUIProtocol::from_protobuf(&bytes).expect("protobuf decode failed");
        assert_eq!(protocol, decoded_pb);

        let json = protocol.to_json_pretty().expect("json encode failed");
        let decoded_json: WebUIProtocol = serde_json::from_str(&json).expect("json decode failed");
        assert_eq!(protocol, decoded_json);
    }

    #[test]
    fn test_to_protobuf_deterministic_roundtrip() {
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "z.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>z</p>")],
                    contains_boundary: false,
                },
            ),
            (
                "a.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>a</p>")],
                    contains_boundary: false,
                },
            ),
        ]));
        protocol
            .components
            .insert("x-b".to_string(), ComponentData::default());
        protocol
            .components
            .insert("x-a".to_string(), ComponentData::default());
        protocol.build_id = "det-test".to_string();

        let bytes_first = protocol
            .to_protobuf_deterministic()
            .expect("deterministic encode failed");
        let bytes_second = protocol
            .to_protobuf_deterministic()
            .expect("deterministic encode failed");
        assert_eq!(bytes_first, bytes_second);

        let decoded = WebUIProtocol::from_protobuf(&bytes_first).expect("decode failed");
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn uses_css_strategy_recognizes_component_asset_style_preloads_as_link() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.set_css_strategy(CssStrategy::Style);
        assert!(!protocol.uses_css_strategy(CssStrategy::Link));

        protocol
            .component_asset_style_preloads
            .push(ComponentAssetStylePreload {
                root: "remote-card".to_string(),
                style_hrefs: vec!["remote-card.css".to_string()],
            });

        assert!(
            protocol.uses_css_strategy(CssStrategy::Link),
            "component_asset_style_preloads must count as Link strategy usage even under --css style"
        );
        assert!(protocol.uses_css_strategy(CssStrategy::Style));
        assert!(!protocol.uses_css_strategy(CssStrategy::Module));
    }
}
