// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WebUI Protocol implementation.
//!
//! Defines the compact `WUP2` binary wire format and flat runtime arena
//! ([`compact::CompactProtocol`]) alongside the optional build-time compiler IR
//! (`compiler-ir` feature, [`WebUIProtocol`]).

#[cfg(feature = "compiler-ir")]
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;

/// Compact `WUP2` section-tagged binary codec and flat runtime arena.
pub mod compact;

/// Immutable message operands and the compiler's locale scope contract.
pub mod i18n;

/// Shared protocol enum definitions.
pub mod enums;

/// Mutable build-time compiler IR (disabled in runtime-only WASM/FFI/Node builds).
#[cfg(feature = "compiler-ir")]
pub mod ir;

/// Byte-scanning helpers (SIMD `memchr` on native, zero-dep on `wasm32`).
pub mod byte_scan;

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

#[cfg(any(
    feature = "content-identity",
    feature = "projection-manifest",
    feature = "shards"
))]
mod build_hash;
#[cfg(feature = "content-identity")]
mod content_identity;
#[cfg(feature = "shards")]
pub mod shards;

// Compile-time guard verified on both 64-bit native and 32-bit wasm32 targets.
#[cfg(feature = "compiler-ir")]
const _: () = {
    const MAX_FRAGMENT_BYTES: usize = if std::mem::size_of::<usize>() == 4 {
        20
    } else {
        40
    };
    const MAX_CONDITION_BYTES: usize = if std::mem::size_of::<usize>() == 4 {
        16
    } else {
        32
    };
    assert!(std::mem::size_of::<web_ui_fragment::Fragment>() <= MAX_FRAGMENT_BYTES);
    assert!(std::mem::size_of::<WebUIFragment>() <= MAX_FRAGMENT_BYTES);
    assert!(std::mem::size_of::<ConditionExpr>() <= MAX_CONDITION_BYTES);
};

// Re-export shared enums, compact runtime types, and build-time IR at crate root.
pub use compact::{
    CompId, CompactBodyBlock, CompactComponent, CompactOp, CompactProtocol, CondId, FragId, StrId,
    StringPool, PROTOCOL_SHARD_V2_MAGIC, PROTOCOL_SHELL_V2_MAGIC, PROTOCOL_SHELL_V2_VERSION,
    PROTOCOL_V2_MAGIC, PROTOCOL_V2_VERSION,
};
pub use enums::*;
#[cfg(feature = "compiler-ir")]
pub use ir::*;
pub use plugin::FastElementData;
#[cfg(feature = "shards")]
pub use shards::{
    ProtocolShard, ProtocolShardDescriptor, ProtocolShell, ShardBoundaryClass, ShardBoundaryInfo,
    ShardEdgeKind, ShardFragmentInfo,
};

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
    "[data-wv-list]{overflow-anchor:none}",
    "table[data-wv-table]{table-layout:fixed}",
);

// Type aliases preserving the `WebUI` naming convention.
#[cfg(feature = "compiler-ir")]
pub type WebUIFragment = WebUiFragment;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentRaw = WebUiFragmentRaw;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentComponent = WebUiFragmentComponent;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentFor = WebUiFragmentFor;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentSignal = WebUiFragmentSignal;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentIf = WebUiFragmentIf;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentAttribute = WebUiFragmentAttribute;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentPlugin = WebUiFragmentPlugin;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentRoute = WebUiFragmentRoute;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentOutlet = WebUiFragmentOutlet;
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentBoundary = WebUiFragmentBoundary;
#[cfg(feature = "compiler-ir")]
pub type ComponentData = ir::ComponentData;
#[cfg(feature = "compiler-ir")]
pub type ComponentStyleClosure = ir::ComponentStyleClosure;
#[cfg(feature = "compiler-ir")]
pub type StyleChunk = ir::StyleChunk;

/// Borrowed client payload for a component template or a hostless template section.
pub struct ClientTemplatePayload<'a> {
    /// Canonical resource identity.
    pub id: &'a str,
    /// Non-WebUI template markup for legacy plugin payloads.
    pub legacy_html: &'a str,
    /// Whether this resource is a compiled WebUI AOT template.
    pub has_webui_template: bool,
    /// Whether this component is a scriptless static template host (`"th":1`).
    pub is_template_host: bool,
}

#[cfg(feature = "compiler-ir")]
impl ComponentData {
    /// Whether this component is a scriptless static template host (`"th":1`).
    #[must_use]
    pub fn is_static_template_host(&self) -> bool {
        self.is_template_host
    }

    /// Whether this component has a compiled WebUI AOT client template.
    #[must_use]
    pub fn has_webui_template(&self) -> bool {
        self.has_client_template
    }
}

/// A mapping of unique fragment identifiers to their corresponding fragment lists.
#[cfg(feature = "compiler-ir")]
pub type WebUIFragmentRecords = HashMap<String, FragmentList>;

/// Host-only render state namespace. Never project this key into client state.
pub const STATE_INJECT_KEY: &str = "$webui";

#[cfg(feature = "compiler-ir")]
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

#[cfg(feature = "compiler-ir")]
impl WebUIProtocol {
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

#[derive(Debug)]
pub enum ProtocolError {
    Io(io::Error),
    Validation(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "IO error: {err}"),
            Self::Validation(msg) => write!(f, "Protocol validation error: {msg}"),
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Validation(_) => None,
        }
    }
}

impl From<io::Error> for ProtocolError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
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

#[cfg(feature = "compiler-ir")]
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

#[cfg(feature = "compiler-ir")]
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
            fragment: Some(web_ui_fragment::Fragment::ForLoop(Box::new(
                WebUiFragmentFor {
                    item: item.into(),
                    collection: collection.into(),
                    fragment_id: fragment_id.into(),
                    virtual_config: virtual_config.map(Box::new),
                },
            ))),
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
            fragment: Some(web_ui_fragment::Fragment::IfCond(Box::new(
                WebUiFragmentIf {
                    condition: Some(condition),
                    fragment_id: fragment_id.into(),
                    lazy: false,
                },
            ))),
        }
    }

    /// Create a conditional boundary whose client resources are delivered on demand.
    #[must_use]
    pub fn lazy_if(condition: ConditionExpr, fragment_id: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::IfCond(Box::new(
                WebUiFragmentIf {
                    condition: Some(condition),
                    fragment_id: fragment_id.into(),
                    lazy: true,
                },
            ))),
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
            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                WebUiFragmentAttribute {
                    name: name.into(),
                    value: value.into(),
                    ..Default::default()
                },
            ))),
        }
    }

    /// Create a template attribute fragment (mixed static + dynamic content).
    pub fn attribute_template(name: impl Into<String>, template: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                WebUiFragmentAttribute {
                    name: name.into(),
                    template: template.into(),
                    ..Default::default()
                },
            ))),
        }
    }

    /// Create a complex attribute fragment (:-prefixed).
    pub fn attribute_complex(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                WebUiFragmentAttribute {
                    name: name.into(),
                    value: value.into(),
                    complex: true,
                    ..Default::default()
                },
            ))),
        }
    }

    /// Create a boolean attribute fragment (?-prefixed) with a condition tree.
    pub fn attribute_boolean(name: impl Into<String>, condition_tree: ConditionExpr) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                WebUiFragmentAttribute {
                    name: name.into(),
                    condition_tree: Some(condition_tree),
                    ..Default::default()
                },
            ))),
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
            fragment: Some(web_ui_fragment::Fragment::Route(Box::new(
                WebUiFragmentRoute {
                    path: path.into(),
                    fragment_id: fragment_id.into(),
                    keep_alive: false,
                    ..Default::default()
                },
            ))),
        }
    }

    /// Create a route fragment from a pre-built `WebUiFragmentRoute`.
    pub fn route_from(route: WebUiFragmentRoute) -> Self {
        Self {
            fragment: Some(web_ui_fragment::Fragment::Route(Box::new(route))),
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

#[cfg(feature = "compiler-ir")]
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
            expr: Some(condition_expr::Expr::Predicate(Box::new(Predicate {
                left: left.into(),
                operator: operator as i32,
                right: right.into(),
            }))),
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
    Uint(u64),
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
                    return Self::Integer(value);
                }
                // Unsigned integers strictly greater than `i64::MAX` (`9223372036854775807`)
                // always have at least 19 ASCII digits and no leading `-`.
                if text.len() >= 19 && !text.starts_with('-') {
                    if let Ok(value) = text.parse::<u64>() {
                        return Self::Uint(value);
                    }
                }
                text.parse::<f64>().map_or(Self::Invalid, Self::Float)
            }
            b"true" => Self::Bool(true),
            b"false" => Self::Bool(false),
            _ => Self::Path(text),
        }
    }
}

// ── Constructors ────────────────────────────────────────────────────────

/// Cascade order used when constructing Light-DOM component style closures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StyleClosureOrder {
    /// Emit enclosing components before their Light-DOM descendants (default,
    /// preserving historical first-discovery order).
    #[default]
    PreOrder,
    /// Emit Light-DOM dependencies (leaves/atoms) before their dependents
    /// (organisms/pages) so higher-level components naturally override shared
    /// primitives in Light DOM without relying on `@layer`.
    PostOrder,
}

impl StyleClosureOrder {
    /// Return the canonical kebab-case identifier for this order.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreOrder => "pre-order",
            Self::PostOrder => "post-order",
        }
    }
}

impl std::fmt::Display for StyleClosureOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for StyleClosureOrder {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "pre-order" => Ok(Self::PreOrder),
            "post-order" => Ok(Self::PostOrder),
            other => Err(format!(
                "Invalid CSS cascade order '{other}': expected \"pre-order\" or \"post-order\"."
            )),
        }
    }
}

#[cfg(feature = "compiler-ir")]
enum StyleClosureOp<'a> {
    Fragment(&'a str),
    Component(&'a str),
    Emit(&'a str),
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

#[cfg(feature = "compiler-ir")]
impl WebUIProtocol {
    /// Borrow a client template payload without assigning a component host to it.
    #[must_use]
    pub fn client_template(&self, id: &str) -> Option<ClientTemplatePayload<'_>> {
        if let Some((name, data)) = self.components.get_key_value(id) {
            return Some(ClientTemplatePayload {
                id: name,
                legacy_html: &data.template,
                has_webui_template: data.has_client_template,
                is_template_host: data.is_template_host,
            });
        }
        self.client_fragments
            .get_key_value(id)
            .map(|(name, _)| ClientTemplatePayload {
                id: name,
                legacy_html: "",
                has_webui_template: true,
                is_template_host: false,
            })
    }

    /// Deduplicate repeated static HTML tag-boundary spans inside `Fragment::Raw`
    /// instructions when splitting strictly reduces both wire bytes and runtime RAM.
    pub fn deduplicate_raw_fragments(&mut self) {
        compact::raw_dedup::deduplicate_raw_fragments(self);
    }

    /// Return the minimal set of externally addressable fragment root IDs
    /// retained in `SEC_NAMED_ROOTS` (entries, components, style/client roots,
    /// lazy `<if>` targets, route targets, and boundary owners) that have an
    /// emitted fragment list in `self.fragments`.
    #[must_use]
    pub fn named_root_ids(&self) -> HashSet<&str> {
        self.named_root_ids_with_entry(None)
    }

    /// Like [`Self::named_root_ids`], also guaranteeing that an explicit
    /// `entry_id` (even one targeted by an incoming edge such as `<if>`) is
    /// included when present in `self.fragments`.
    #[must_use]
    pub fn named_root_ids_with_entry<'a>(&'a self, entry_id: Option<&'a str>) -> HashSet<&'a str> {
        let keys: Vec<&str> = self.fragments.keys().map(String::as_str).collect();
        let (mut named, _) = compact::encode::collect_named_root_ids(self, &keys);
        if let Some(entry) = entry_id {
            if let Some((stored, _)) = self.fragments.get_key_value(entry) {
                named.insert(stored.as_str());
            }
        }
        named.retain(|id| self.fragments.contains_key(*id));
        named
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

    /// Compute the deterministic 23-char (`"sha256:<16-hex>"`) pre-projection
    /// client build identity prefix shared by `prepare_build()` and `finish()`.
    ///
    /// # Errors
    ///
    /// Returns a validation error if the protocol cannot be serialized.
    #[cfg(feature = "content-identity")]
    pub fn client_build_id(&self) -> Result<String> {
        content_identity::compute_client(self)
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

    /// Precompute ordered style-resource closures for entry fragments and every
    /// compiled component and lazy-region root.
    ///
    /// Traversal is iterative, follows source order, stops at Shadow
    /// children, lazy bodies, and route activation edges, and deduplicates
    /// resources at first discovery. Activated roots install their own closures.
    pub fn populate_style_closures(&mut self, entry_fragments: &[&str]) {
        let empty = HashMap::new();
        self.populate_style_closures_with_inlined(entry_fragments, &empty);
    }

    /// Precompute ordered style-resource closures while incorporating
    /// interleaved `(fragment_index, css_tag)` style dependencies from
    /// compile-time inlined Light-DOM leaf components.
    pub fn populate_style_closures_with_inlined(
        &mut self,
        entry_fragments: &[&str],
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
    ) {
        self.populate_style_closures_with_inlined_and_order(
            entry_fragments,
            inlined_style_deps,
            StyleClosureOrder::PreOrder,
        );
    }

    /// Precompute ordered style-resource closures using an explicit
    /// [`StyleClosureOrder`].
    pub fn populate_style_closures_with_order(
        &mut self,
        entry_fragments: &[&str],
        order: StyleClosureOrder,
    ) {
        let empty = HashMap::new();
        self.populate_style_closures_with_inlined_and_order(entry_fragments, &empty, order);
    }

    /// Precompute ordered style-resource closures with interleaved inlined
    /// Light-DOM style dependencies and an explicit [`StyleClosureOrder`].
    pub fn populate_style_closures_with_inlined_and_order(
        &mut self,
        entry_fragments: &[&str],
        inlined_style_deps: &HashMap<String, Vec<(usize, String)>>,
        order: StyleClosureOrder,
    ) {
        // Chunks are planned from the closures this call rebuilds, so any
        // previously planned bundle is stale the moment closures change.
        self.style_chunks.clear();
        let mut roots: Vec<String> = entry_fragments
            .iter()
            .map(|root| (*root).to_string())
            .collect();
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
            self.style_closures = roots
                .into_iter()
                .map(|root| (root, ComponentStyleClosure::default()))
                .collect();
            return;
        }

        self.style_closures = roots
            .into_iter()
            .map(|root| {
                let closure = match order {
                    StyleClosureOrder::PreOrder => {
                        self.build_style_closure(&root, inlined_style_deps)
                    }
                    StyleClosureOrder::PostOrder => {
                        self.build_style_closure_post_order(&root, inlined_style_deps)
                    }
                };
                (root, closure)
            })
            .collect();
    }

    fn push_style_closure_children<'a>(
        &'a self,
        fragment_id: &'a str,
        inlined_style_deps: &'a HashMap<String, Vec<(usize, String)>>,
        work: &mut Vec<StyleClosureOp<'a>>,
    ) {
        let Some(fragment_list) = self.fragments.get(fragment_id) else {
            return;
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
                    work.push(StyleClosureOp::Fragment(&for_loop.fragment_id));
                }
                Some(web_ui_fragment::Fragment::IfCond(if_cond)) if !if_cond.lazy => {
                    work.push(StyleClosureOp::Fragment(&if_cond.fragment_id));
                }
                Some(web_ui_fragment::Fragment::Attribute(attribute))
                    if !attribute.template.is_empty() =>
                {
                    work.push(StyleClosureOp::Fragment(&attribute.template));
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

    fn build_style_closure<'a>(
        &'a self,
        root: &'a str,
        inlined_style_deps: &'a HashMap<String, Vec<(usize, String)>>,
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
        work.push(StyleClosureOp::Fragment(root));

        while let Some(op) = work.pop() {
            match op {
                StyleClosureOp::Fragment(fragment_id) => {
                    if !visited_fragments.insert(fragment_id) {
                        continue;
                    }
                    self.push_style_closure_children(fragment_id, inlined_style_deps, &mut work);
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
                    work.push(StyleClosureOp::Fragment(tag_name));
                }
                StyleClosureOp::Emit(_) => {}
            }
        }

        ComponentStyleClosure {
            component_tags,
            style_chunks: Vec::new(),
        }
    }

    fn build_style_closure_post_order<'a>(
        &'a self,
        root: &'a str,
        inlined_style_deps: &'a HashMap<String, Vec<(usize, String)>>,
    ) -> ComponentStyleClosure {
        let mut component_tags = Vec::new();
        let mut seen_styles = HashSet::new();
        let mut visited_fragments = HashSet::new();
        let mut visited_components = HashSet::new();
        let mut work = Vec::new();

        // A component-root closure owns its paired CSS and emits it after its
        // Light-DOM descendants so higher-level components naturally override
        // shared primitives.
        visited_components.insert(root);
        if self.component_style_resource(root).is_some() {
            work.push(StyleClosureOp::Emit(root));
        }
        work.push(StyleClosureOp::Fragment(root));

        while let Some(op) = work.pop() {
            match op {
                StyleClosureOp::Fragment(fragment_id) => {
                    if !visited_fragments.insert(fragment_id) {
                        continue;
                    }
                    self.push_style_closure_children(fragment_id, inlined_style_deps, &mut work);
                }
                StyleClosureOp::Component(tag_name) => {
                    if self.component_uses_shadow_dom(tag_name) {
                        continue;
                    }
                    if !visited_components.insert(tag_name) {
                        continue;
                    }
                    if self.component_style_resource(tag_name).is_some() {
                        work.push(StyleClosureOp::Emit(tag_name));
                    }
                    work.push(StyleClosureOp::Fragment(tag_name));
                }
                StyleClosureOp::Emit(tag_name) => {
                    if seen_styles.insert(tag_name) {
                        component_tags.push(tag_name.to_string());
                    }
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

#[cfg(feature = "compiler-ir")]
impl WebUIProtocol {
    /// Validate catalog-only invariants (CSS strategy, asset base, and
    /// hydration read plans). Used by both monolithic `validate()` and
    /// sharded `ProtocolShell` validation where `fragments` is intentionally empty.
    pub(crate) fn validate_catalog(&self) -> Result<()> {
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
        if !self.hydration_reads.is_empty() {
            self.validate_hydration_reads()?;
        }
        Ok(())
    }

    /// Validate protocol invariants (CSS strategy, asset base, fragment/route
    /// references, hydration read plans, and balanced boundary tapes).
    pub fn validate(&self) -> Result<()> {
        self.validate_catalog()?;
        let fragments = &self.fragments;
        let mut declaration_ids: Vec<u32> = Vec::new();
        let mut owner_names: Vec<(&str, &str)> = Vec::new();

        for fragment_list in fragments.values() {
            let mut open: Option<u32> = None;
            for fragment in &fragment_list.fragments {
                match fragment.fragment.as_ref() {
                    Some(web_ui_fragment::Fragment::Component(comp))
                        if !fragments.contains_key(&comp.fragment_id) =>
                    {
                        return Err(ProtocolError::Validation(format!(
                            "Component references non-existent fragment ID: {}",
                            comp.fragment_id
                        )));
                    }
                    Some(web_ui_fragment::Fragment::ForLoop(fl))
                        if !fragments.contains_key(&fl.fragment_id) =>
                    {
                        return Err(ProtocolError::Validation(format!(
                            "For loop references non-existent fragment ID: {}",
                            fl.fragment_id
                        )));
                    }
                    Some(web_ui_fragment::Fragment::IfCond(ic))
                        if !fragments.contains_key(&ic.fragment_id) =>
                    {
                        return Err(ProtocolError::Validation(format!(
                            "If condition references non-existent fragment ID: {}",
                            ic.fragment_id
                        )));
                    }
                    Some(web_ui_fragment::Fragment::Attribute(attr))
                        if !attr.template.is_empty() && !fragments.contains_key(&attr.template) =>
                    {
                        return Err(ProtocolError::Validation(format!(
                            "Attribute references non-existent template fragment ID: {}",
                            attr.template
                        )));
                    }
                    Some(web_ui_fragment::Fragment::Route(route)) => {
                        if let Some(err) = Self::validate_route_references(route, fragments) {
                            return Err(err);
                        }
                    }
                    Some(web_ui_fragment::Fragment::BoundaryEnd(declaration_id)) => {
                        match open.take() {
                            Some(open_id) if open_id == *declaration_id => {}
                            _ => {
                                return Err(Self::unbalanced_boundary_tape_error(*declaration_id));
                            }
                        }
                    }
                    Some(web_ui_fragment::Fragment::Boundary(boundary)) => {
                        if !fragments.contains_key(&boundary.owner_fragment_id) {
                            return Err(Self::missing_boundary_owner_error(boundary));
                        }
                        if !boundary.fallback_fragment_id.is_empty()
                            && !fragments.contains_key(&boundary.fallback_fragment_id)
                        {
                            return Err(Self::missing_boundary_fallback_error(boundary));
                        }
                        if open.is_some() {
                            return Err(Self::unbalanced_boundary_tape_error(
                                boundary.declaration_id,
                            ));
                        }
                        open = Some(boundary.declaration_id);
                        if boundary.name.trim_ascii().is_empty() {
                            return Err(Self::empty_boundary_name_error(boundary));
                        }
                        if boundary
                            .key
                            .as_ref()
                            .is_some_and(|key| key.trim_ascii().is_empty())
                        {
                            return Err(Self::empty_boundary_key_error(boundary));
                        }
                        match declaration_ids.binary_search(&boundary.declaration_id) {
                            Ok(_) => return Err(Self::duplicate_boundary_id_error(boundary)),
                            Err(pos) => declaration_ids.insert(pos, boundary.declaration_id),
                        }
                        let owner_name =
                            (boundary.owner_fragment_id.as_str(), boundary.name.as_str());
                        match owner_names.binary_search(&owner_name) {
                            Ok(_) => return Err(Self::duplicate_boundary_name_error(boundary)),
                            Err(pos) => owner_names.insert(pos, owner_name),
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
    #[cfg(feature = "serde")]
    pub fn to_json_pretty(&self) -> std::result::Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Serialize protocol to compact `WUP2` binary format (inherently deterministic).
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        CompactProtocol::from_ir(self)?.to_bytes()
    }

    /// Deserialize protocol from compact `WUP2` binary bytes with validation.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let compact = CompactProtocol::from_bytes(bytes)?;
        let protocol = compact.to_ir();
        Self::validate_protocol(protocol)
    }

    /// Read and deserialize a `WUP2` protocol file with validation.
    pub fn from_file<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }

    /// Write protocol to a `WUP2` protocol file.
    pub fn write_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> Result<()> {
        let bytes = self.to_bytes()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }
}

#[cfg(all(test, feature = "compiler-ir"))]
mod tests {
    use super::*;

    #[cfg(feature = "serde")]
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
                ..Default::default()
            },
        );
        let payload = protocol.client_template("owner::lazy:body").unwrap();
        assert!(payload.has_webui_template);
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

        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            ["for-card", "if-card", "attribute-card"]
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

        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");
        assert_eq!(
            decoded.style_closure("index.html").expect("entry closure"),
            ["contact-card"]
        );
    }

    #[test]
    fn style_closure_post_order_emits_leaves_before_dependents_and_handles_diamonds() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("app-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-page".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("header-bar"),
                    WebUIFragment::component("action-card"),
                    WebUIFragment::component("shadow-box"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "header-bar".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("ui-button"),
                    WebUIFragment::component("ui-icon"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "action-card".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::component("unstyled-wrap"),
                    WebUIFragment::component("ui-badge"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "unstyled-wrap".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("ui-button")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "shadow-box".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("shadow-child")],
                contains_boundary: false,
            },
        );
        for leaf in ["ui-button", "ui-icon", "ui-badge", "shadow-child"] {
            fragments.insert(leaf.to_string(), FragmentList::default());
        }

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        for tag in [
            "app-page",
            "header-bar",
            "action-card",
            "ui-button",
            "ui-icon",
            "ui-badge",
            "shadow-child",
        ] {
            add_style_component(&mut protocol, tag, false, true);
        }
        add_style_component(&mut protocol, "unstyled-wrap", false, false);
        add_style_component(&mut protocol, "shadow-box", true, true);

        protocol.populate_style_closures_with_order(&["index.html"], StyleClosureOrder::PostOrder);

        // Leaves appear before their parents, shared diamond leaf `ui-button`
        // appears once before both `header-bar` and `action-card`, and Shadow
        // boundaries still cut the Light tree.
        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            [
                "ui-button",
                "ui-icon",
                "header-bar",
                "ui-badge",
                "action-card",
                "app-page"
            ]
        );
        assert_eq!(
            protocol
                .style_closure("shadow-box")
                .expect("shadow closure"),
            ["shadow-child", "shadow-box"]
        );
    }

    #[test]
    fn style_closure_post_order_handles_cycles_and_inlined_style_deps() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("comp-a")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "comp-a".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::component("comp-b"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "comp-b".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("comp-a")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(CssStrategy::Style);
        add_style_component(&mut protocol, "comp-a", false, true);
        add_style_component(&mut protocol, "comp-b", false, true);
        // Style-only inlined component with no fragment record.
        add_style_component(&mut protocol, "inlined-atom", false, true);

        let mut inlined = HashMap::new();
        inlined.insert(
            "comp-a".to_string(),
            vec![(0usize, "inlined-atom".to_string())],
        );

        protocol.populate_style_closures_with_inlined_and_order(
            &["index.html"],
            &inlined,
            StyleClosureOrder::PostOrder,
        );
        let first = protocol.style_closures.clone();
        protocol.populate_style_closures_with_inlined_and_order(
            &["index.html"],
            &inlined,
            StyleClosureOrder::PostOrder,
        );

        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            ["inlined-atom", "comp-b", "comp-a"]
        );
        assert_eq!(
            protocol.style_closure("comp-a").expect("comp-a closure"),
            ["inlined-atom", "comp-b", "comp-a"]
        );
        assert_eq!(protocol.style_closures, first);
    }

    #[test]
    fn style_closure_order_parses_and_displays_canonical_names() {
        assert_eq!(
            "pre-order".parse::<StyleClosureOrder>(),
            Ok(StyleClosureOrder::PreOrder)
        );
        assert_eq!(
            "post-order".parse::<StyleClosureOrder>(),
            Ok(StyleClosureOrder::PostOrder)
        );
        assert_eq!(StyleClosureOrder::PreOrder.to_string(), "pre-order");
        assert_eq!(StyleClosureOrder::PostOrder.to_string(), "post-order");
        assert!("invalid".parse::<StyleClosureOrder>().is_err());
    }

    #[cfg(feature = "serde")]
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

    fn assert_wup2_roundtrip(protocol: &WebUIProtocol, decoded: &WebUIProtocol) {
        let left = CompactProtocol::from_ir(protocol).expect("lower original");
        let right = CompactProtocol::from_ir(decoded).expect("lower decoded");
        assert_eq!(left, right);
    }

    #[test]
    fn test_wup2_module_preloads_roundtrip_preserves_order() {
        // Order is load-bearing: preloads are issued in document order over one
        // connection, and a measured 125 ms swing separates largest-first from
        // smallest-first. A reordering encoder would silently erase the win.
        let mut protocol = sample_protocol();
        protocol.module_preloads = vec![
            "/chunk-big.js".to_string(),
            "/chunk-mid.js".to_string(),
            "/chunk-small.js".to_string(),
        ];

        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");

        assert_eq!(decoded.module_preloads, protocol.module_preloads);
        assert_wup2_roundtrip(&protocol, &decoded);
    }

    #[test]
    fn test_wup2_no_module_preloads_is_absent_from_the_wire() {
        // Builds without hints must not pay a byte for the field.
        let protocol = sample_protocol();
        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");

        assert!(decoded.module_preloads.is_empty());
        assert_wup2_roundtrip(&protocol, &decoded);
    }

    #[test]
    fn test_wup2_asset_base_roundtrips_and_is_free_when_unset() {
        let mut protocol = sample_protocol();
        let without = protocol.to_bytes().expect("encode failed");
        assert!(WebUIProtocol::from_bytes(&without)
            .expect("decode failed")
            .asset_base
            .is_empty());

        protocol.asset_base = "https://cdn.example.com/app/".to_string();
        let with = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&with).expect("decode failed");
        assert_eq!(decoded.asset_base, "https://cdn.example.com/app/");
        assert_wup2_roundtrip(&protocol, &decoded);
        // Header stores `asset_base` as length-prefixed UTF-8: unset costs only the 1-byte zero length.
        assert_eq!(with.len(), without.len() + protocol.asset_base.len());
    }

    #[test]
    fn test_wup2_decode_rejects_an_invalid_asset_base() {
        for (base, rule) in [
            ("https://cdn.example.com/app", "must end with '/'"),
            ("/static\"><script>/", "must not contain"),
            ("javascript:alert(1)/", "only http:// and https://"),
        ] {
            let mut protocol = sample_protocol();
            protocol.asset_base = base.to_string();
            let error = protocol.to_bytes().expect_err(base);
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

        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");

        assert_eq!(
            decoded.component_asset_style_preloads,
            protocol.component_asset_style_preloads
        );
        assert_wup2_roundtrip(&protocol, &decoded);
    }

    #[test]
    fn test_wup2_boundary_fragment_roundtrip() {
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

        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");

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
        assert_wup2_roundtrip(&protocol, &decoded);
    }

    #[test]
    fn test_wup2_boundary_deferrable_and_fallback_roundtrip() {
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

        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");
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
        assert!(!boundary.fallback_fragment_id.is_empty());
        assert!(decoded
            .fragments
            .contains_key(&boundary.fallback_fragment_id));
        assert!(boundary.deferrable);
        assert_wup2_roundtrip(&protocol, &decoded);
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
        let err = protocol
            .to_bytes()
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
            let error = protocol
                .to_bytes()
                .expect_err("unbalanced tape must be rejected");
            assert!(
                error.to_string().contains("Boundary"),
                "{label}: unexpected error {error}"
            );
        }
    }

    #[cfg(feature = "serde")]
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

        let bytes = protocol.to_bytes().expect("encode valid overrides");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode valid overrides");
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
        let comp_err = bad_comp
            .to_bytes()
            .expect_err("unknown component css_strategy must fail validation");
        assert!(comp_err.to_string().contains("inline-badge"));

        let mut bad_chunk = protocol;
        bad_chunk.style_chunks[0].css_strategy = Some(77);
        let chunk_err = bad_chunk
            .to_bytes()
            .expect_err("unknown style chunk css_strategy must fail validation");
        assert!(chunk_err.to_string().contains("chunk_style_0"));
    }

    #[test]
    fn test_wup2_all_fragment_types() {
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
        let bytes = protocol.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert_wup2_roundtrip(&protocol, &decoded);
    }

    #[test]
    fn test_wup2_all_comparison_operators() {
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
            let bytes = p.to_bytes().unwrap();
            let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
            assert_wup2_roundtrip(&p, &decoded);
        }
    }

    #[test]
    fn test_wup2_nested_conditions() {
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
                fragments: vec![WebUIFragment::if_cond(nested.clone(), "then")],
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
        let bytes = p.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert_wup2_roundtrip(&p, &decoded);
        let Some(web_ui_fragment::Fragment::IfCond(ic)) =
            decoded.fragments["main"].fragments[0].fragment.as_ref()
        else {
            panic!("expected IfCond");
        };
        assert_eq!(ic.condition.as_ref(), Some(&nested));
    }

    #[test]
    fn test_wup2_compound_or_condition() {
        let compound = ConditionExpr::compound(
            ConditionExpr::identifier("isAdmin"),
            LogicalOperator::Or,
            ConditionExpr::identifier("isEditor"),
        );

        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(compound.clone(), "body")],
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
        let bytes = p.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert_wup2_roundtrip(&p, &decoded);
        let Some(web_ui_fragment::Fragment::IfCond(ic)) =
            decoded.fragments["main"].fragments[0].fragment.as_ref()
        else {
            panic!("expected IfCond");
        };
        assert_eq!(ic.condition.as_ref(), Some(&compound));
    }

    #[test]
    fn test_wup2_invalid_bytes() {
        let result = WebUIProtocol::from_bytes(&[0xFF, 0xFF, 0xFF]);
        assert!(result.is_err());
    }

    #[test]
    fn test_wup2_empty_bytes() {
        // WUP2 requires the 12-byte magic+version header; empty bytes must fail fast.
        let result = WebUIProtocol::from_bytes(&[]);
        assert!(result.is_err());
    }

    #[test]
    fn test_wup2_file_roundtrip() {
        let protocol = sample_protocol();
        let dir = std::env::temp_dir().join("webui-proto-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.bin");

        protocol.write_to_file(&path).unwrap();
        let decoded = WebUIProtocol::from_file(&path).unwrap();
        assert_wup2_roundtrip(&protocol, &decoded);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_wup2_validation_catches_missing_reference() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("does-not-exist")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        assert!(protocol.to_bytes().is_err());
    }

    #[test]
    fn test_wup2_validation_catches_missing_for_reference() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "missing-for")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let result = protocol.to_bytes();
        assert!(result.is_err());
        if let Err(ProtocolError::Validation(msg)) = result {
            assert!(msg.contains("missing-for"));
        }
    }

    #[test]
    fn test_wup2_validation_catches_missing_if_reference() {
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
        let result = protocol.to_bytes();
        assert!(result.is_err());
        if let Err(ProtocolError::Validation(msg)) = result {
            assert!(msg.contains("missing-if"));
        }
    }

    #[test]
    fn test_wup2_signal_default_raw_false() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("name", false)],
                contains_boundary: false,
            },
        );
        let p = WebUIProtocol::new(fragments);
        let bytes = p.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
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

        let bytes = protocol.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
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
        let bytes = protocol.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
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
        let bytes = protocol.to_bytes().unwrap();
        assert!(WebUIProtocol::from_bytes(&bytes).is_ok());

        let mut invalid_non_entry = plan.clone();
        invalid_non_entry.has_lazy_edges = true;
        invalid_non_entry.nodes[0].scopes.push(HydrationReadScope {
            node: 0,
            lazy_fragment: "child-box::block:0".to_string(),
        });
        protocol
            .hydration_reads
            .insert("my-card".into(), invalid_non_entry);
        assert!(matches!(
            protocol.to_bytes(),
            Err(ProtocolError::Validation(message)) if message.contains("invalid compiled hydration read plan")
        ));

        plan.nodes[0].scopes.push(HydrationReadScope {
            node: 1,
            lazy_fragment: String::new(),
        });
        protocol.hydration_reads.insert("my-card".into(), plan);
        assert!(matches!(
            protocol.to_bytes(),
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

        let bytes = protocol.to_bytes().unwrap();
        let decoded = WebUIProtocol::from_bytes(&bytes).unwrap();
        assert!(decoded.component_uses_shadow_dom("my-card"));
        assert!(!decoded.component_uses_shadow_dom("missing-card"));
    }

    #[test]
    fn test_wup2_route_fragment_all_fields() {
        let mut fragments = HashMap::new();
        let route_frag = WebUiFragment::route_from(WebUiFragmentRoute {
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
        });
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
        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_wup2_route_validation_missing_fragment() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route("/test", "missing-fragment")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let result = protocol.to_bytes();
        assert!(result.is_err());
        if let Err(ProtocolError::Validation(msg)) = result {
            assert!(msg.contains("missing-fragment"));
        }
    }

    #[test]
    fn test_wup2_route_no_fragment_id_roundtrip() {
        let mut fragments = HashMap::new();
        let route_frag = WebUiFragment::route_from(WebUiFragmentRoute {
            path: "/old-path".to_string(),
            keep_alive: false,
            ..Default::default()
        });
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![route_frag],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");
        assert_eq!(protocol, decoded);
    }

    #[test]
    fn test_wup2_roundtrip_with_tokens() {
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

        let bytes = protocol.to_bytes().expect("encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode failed");

        assert_eq!(decoded.tokens, tokens);
        assert!(decoded.fragments.contains_key("index.html"));
    }

    #[test]
    fn test_fragment_size_stays_compact_with_boxed_variants() {
        // Large/infrequent Fragment variants (`Route`, `Attribute`, `ForLoop`, `IfCond`,
        // `Boundary`) and `Predicate` must stay boxed so every fragment slot in every
        // decoded protocol stays compact (<= 40 B on 64-bit, <= 20 B on 32-bit/wasm32).
        const MAX_FRAGMENT_BYTES: usize = if std::mem::size_of::<usize>() == 4 {
            20
        } else {
            40
        };
        const MAX_CONDITION_BYTES: usize = if std::mem::size_of::<usize>() == 4 {
            16
        } else {
            32
        };
        assert!(
            std::mem::size_of::<web_ui_fragment::Fragment>() <= MAX_FRAGMENT_BYTES,
            "Fragment grew to {} bytes (expected <= {MAX_FRAGMENT_BYTES})",
            std::mem::size_of::<web_ui_fragment::Fragment>()
        );
        assert!(
            std::mem::size_of::<WebUIFragment>() <= MAX_FRAGMENT_BYTES,
            "WebUIFragment grew to {} bytes (expected <= {MAX_FRAGMENT_BYTES})",
            std::mem::size_of::<WebUIFragment>()
        );
        assert!(
            std::mem::size_of::<ConditionExpr>() <= MAX_CONDITION_BYTES,
            "ConditionExpr grew to {} bytes (expected <= {MAX_CONDITION_BYTES})",
            std::mem::size_of::<ConditionExpr>()
        );
    }

    #[test]
    fn test_virtual_config_wup2_and_json_roundtrip() {
        let vcfg = VirtualRepeatConfig {
            row_size: 48.0,
            table_cols: 3,
            count_path: "totalCount".to_string(),
            start_path: "windowStart".to_string(),
            row_unit: "px".to_string(),
            ssr_window_rows: Some(16),
            ..Default::default()
        };
        let vcfg_zero = VirtualRepeatConfig {
            row_size: 40.0,
            ssr_window_rows: Some(0),
            ..Default::default()
        };
        let vcfg_unset = VirtualRepeatConfig {
            row_size: 40.0,
            ..Default::default()
        };
        let mut fragments = HashMap::new();
        fragments.insert(
            "main".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::for_loop_with_virtual("row", "rows", "for-virtual", Some(vcfg)),
                    WebUIFragment::for_loop_with_virtual(
                        "row",
                        "rows",
                        "for-virtual",
                        Some(vcfg_zero),
                    ),
                    WebUIFragment::for_loop_with_virtual(
                        "row",
                        "rows",
                        "for-virtual",
                        Some(vcfg_unset),
                    ),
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

        let bytes = protocol.to_bytes().expect("WUP2 encode failed");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("WUP2 decode failed");
        assert_wup2_roundtrip(&protocol, &decoded);

        // Verify `Some(0)` stays distinct from `None` and `None` costs 0 wire bytes.
        let main_frags = &decoded.fragments["main"].fragments;
        let get_ssr_rows = |idx: usize| match main_frags[idx].fragment.as_ref() {
            Some(web_ui_fragment::Fragment::ForLoop(fl)) => {
                fl.virtual_config.as_ref().and_then(|c| c.ssr_window_rows)
            }
            _ => None,
        };
        assert_eq!(get_ssr_rows(0), Some(16));
        assert_eq!(get_ssr_rows(1), Some(0));
        assert_eq!(get_ssr_rows(2), None);

        let make_single = |ssr_window_rows: Option<u32>| {
            let mut f = HashMap::new();
            f.insert(
                "main".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::for_loop_with_virtual(
                        "x",
                        "xs",
                        "row",
                        Some(VirtualRepeatConfig {
                            row_size: 40.0,
                            ssr_window_rows,
                            ..Default::default()
                        }),
                    )],
                    contains_boundary: false,
                },
            );
            f.insert(
                "row".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<li></li>")],
                    contains_boundary: false,
                },
            );
            WebUIProtocol::new(f).to_bytes().expect("encode WUP2")
        };
        let zero_bytes = make_single(Some(0));
        let unset_bytes = make_single(None);
        assert!(
            zero_bytes.len() > unset_bytes.len(),
            "Some(0) must explicitly encode ssr_window_rows while None emits zero extra wire bytes"
        );

        #[cfg(feature = "serde")]
        {
            let json = protocol.to_json_pretty().expect("json encode failed");
            let decoded_json: WebUIProtocol =
                serde_json::from_str(&json).expect("json decode failed");
            assert_eq!(protocol, decoded_json);

            let unset_json = serde_json::to_string(&VirtualRepeatConfig {
                row_size: 40.0,
                ..Default::default()
            })
            .expect("json serialize unset");
            assert!(
                !unset_json.contains("ssr_window_rows"),
                "unset ssr_window_rows must be omitted from JSON: {unset_json}"
            );
        }
    }

    #[test]
    fn test_to_bytes_roundtrip() {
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

        let bytes_first = protocol.to_bytes().expect("deterministic encode failed");
        let bytes_second = protocol.to_bytes().expect("deterministic encode failed");
        assert_eq!(bytes_first, bytes_second);

        let decoded = WebUIProtocol::from_bytes(&bytes_first).expect("decode failed");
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

    #[test]
    fn test_wup2_32_nested_negations_and_40_operand_compound_roundtrip() {
        let mut neg = ConditionExpr::identifier("flag");
        for _ in 0..32 {
            neg = ConditionExpr::negated(neg);
        }
        let mut compound = ConditionExpr::identifier("a0");
        for i in 1..40 {
            compound = ConditionExpr::compound(
                ConditionExpr::identifier(format!("a{i}")),
                LogicalOperator::And,
                compound,
            );
        }
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::if_cond(neg, "body"),
                    WebUIFragment::if_cond(compound, "body"),
                ],
            },
        );
        fragments.insert(
            "body".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("ok")],
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let bytes = protocol.to_bytes().expect("encode deep conditions");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode deep conditions cleanly");
        assert_wup2_roundtrip(&protocol, &decoded);
        let entry = &decoded.fragments["index.html"].fragments;
        let orig = &protocol.fragments["index.html"].fragments;
        for (a, b) in orig.iter().zip(entry.iter()) {
            let (
                Some(web_ui_fragment::Fragment::IfCond(ia)),
                Some(web_ui_fragment::Fragment::IfCond(ib)),
            ) = (a.fragment.as_ref(), b.fragment.as_ref())
            else {
                panic!("expected IfCond");
            };
            assert_eq!(ia.condition, ib.condition);
        }
    }

    #[test]
    fn test_boxed_fragment_variants_wire_roundtrip_and_merge() {
        let mut fragments = HashMap::new();
        let pred = ConditionExpr::predicate("count", ComparisonOperator::GreaterThanOrEqual, "2");
        let compound = ConditionExpr::compound(
            pred.clone(),
            LogicalOperator::And,
            ConditionExpr::negated(ConditionExpr::identifier("hidden")),
        );
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/org/:id".to_string(),
                        fragment_id: "org-shell".to_string(),
                        exact: false,
                        children: vec![WebUiFragmentRoute {
                            path: "items".to_string(),
                            fragment_id: "item-page".to_string(),
                            exact: true,
                            ..Default::default()
                        }],
                        allowed_query: "tab".to_string(),
                        keep_alive: true,
                        cache_tags: vec!["org:{id}".to_string()],
                        invalidates: vec!["org-list".to_string()],
                        pending_component: "org-shell".to_string(),
                        error_component: "org-shell".to_string(),
                        content_fragment_id: "item-page".to_string(),
                        streaming_style_source: true,
                    }),
                    WebUIFragment::attribute_boolean("disabled", compound.clone()),
                    WebUIFragment::for_loop_with_virtual(
                        "row",
                        "rows",
                        "row-body",
                        Some(VirtualRepeatConfig {
                            row_size: 42.0,
                            sticky_condition: Some(pred.clone()),
                            ..Default::default()
                        }),
                    ),
                    WebUIFragment::lazy_if(compound, "lazy-body"),
                    WebUIFragment::boundary(1, "index.html", "hero", Some("heroKey".to_string())),
                    WebUIFragment::raw("hello"),
                    WebUIFragment::boundary_end(1),
                ],
                contains_boundary: true,
            },
        );
        for id in ["org-shell", "item-page", "row-body", "lazy-body"] {
            fragments.insert(
                id.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw(id)],
                    contains_boundary: false,
                },
            );
        }

        let protocol = WebUIProtocol::new(fragments);
        let compact = CompactProtocol::from_ir(&protocol).expect("lower to WUP2");
        let bytes = compact.to_bytes().expect("encode WUP2");
        assert!(bytes.starts_with(&PROTOCOL_V2_MAGIC));
        let decoded_compact = CompactProtocol::from_bytes(&bytes).expect("decode WUP2");
        assert_eq!(compact, decoded_compact);
        assert_eq!(std::mem::size_of::<CompactOp>(), 12);
    }

    #[test]
    fn test_wup2_rejects_legacy_v1_and_bad_headers() {
        // Legacy v1 Protobuf 3 bytes (field tag 1, len-delimited) must fail fast with rebuild hint.
        let legacy_v1: &[u8] = &[
            0x0a, 0x0d, 0x12, 0x08, 0x0a, 0x06, 0x0a, 0x04, 0x0a, 0x02, b'h', b'i', 0x0a, 0x01,
            b'k',
        ];
        let err = CompactProtocol::from_bytes(legacy_v1).unwrap_err();
        assert!(
            err.to_string().contains("webui build"),
            "expected actionable rebuild error, got: {err}"
        );

        // Shell/shard magic passed to monolithic loader must fail with specific message.
        let mut shell_hdr = Vec::from(PROTOCOL_SHELL_V2_MAGIC);
        shell_hdr.extend_from_slice(&PROTOCOL_SHELL_V2_VERSION.to_le_bytes());
        shell_hdr.extend_from_slice(&0u16.to_le_bytes());
        let shell_err = CompactProtocol::from_bytes(&shell_hdr).unwrap_err();
        assert!(
            shell_err.to_string().contains("shell or shard"),
            "expected shell/shard mismatch error, got: {shell_err}"
        );

        // Wrong version number must fail explicitly.
        let mut bad_ver = Vec::from(PROTOCOL_V2_MAGIC);
        bad_ver.extend_from_slice(&99u16.to_le_bytes());
        bad_ver.extend_from_slice(&0u16.to_le_bytes());
        assert!(CompactProtocol::from_bytes(&bad_ver).is_err());

        // Truncated or empty input must fail without panicking.
        assert!(CompactProtocol::from_bytes(&[]).is_err());
        assert!(CompactProtocol::from_bytes(&PROTOCOL_V2_MAGIC).is_err());
    }

    #[test]
    fn test_wup2_interning_prop_overrides_and_shard_roundtrip() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div class=\"card\">"),
                    WebUIFragment::raw("<div class=\"card\">"),
                    WebUIFragment::attribute(":selected-items", "items"),
                    WebUIFragment::attribute("tabindex", "idx"),
                    WebUIFragment::if_cond(
                        ConditionExpr::compound(
                            ConditionExpr::identifier("item"),
                            LogicalOperator::And,
                            ConditionExpr::predicate(
                                "item.count",
                                ComparisonOperator::GreaterThan,
                                "0",
                            ),
                        ),
                        "if-1",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::compound(
                            ConditionExpr::identifier("item"),
                            LogicalOperator::And,
                            ConditionExpr::predicate(
                                "item.count",
                                ComparisonOperator::GreaterThan,
                                "0",
                            ),
                        ),
                        "if-2",
                    ),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-1".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div class=\"card\">")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-2".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("</div>")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let compact = CompactProtocol::from_ir(&protocol).expect("lower");
        // Synthetic IDs "if-1" and "if-2" are omitted from named_roots!
        assert_eq!(compact.named_roots.len(), 1);
        assert!(compact.named_root("index.html").is_some());
        assert!(compact.named_root("if-1").is_none());
        // Identical compound conditions deduplicated into 1 CondId!
        assert_eq!(compact.body.cond_offsets.len(), 2);
        // Precomputed camelCase prop overrides work in O(1)!
        let entry_slot = compact.named_root("index.html").unwrap();
        let ops = compact.body.slot_ops(entry_slot.0 as usize);
        let prop_names: Vec<&str> = ops
            .iter()
            .filter_map(|op| match *op {
                CompactOp::Attribute { name, .. } => Some(compact.body.prop_name(name)),
                _ => None,
            })
            .collect();
        assert_eq!(prop_names, vec!["selectedItems", "tabIndex"]);

        // WUSHD02 shard roundtrip shares CompactBodyBlock cleanly.
        let shard = compact::shards::CompactShard {
            build_id: "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                .into(),
            shard_id: 1,
            name: "mail".into(),
            depends_on: Box::default(),
            global_slots: vec![0, 1, 2].into_boxed_slice(),
            body: compact.body.clone(),
        };
        let shard_bytes = shard.to_bytes().expect("encode shard");
        assert!(shard_bytes.starts_with(&PROTOCOL_SHARD_V2_MAGIC));
        let decoded_shard =
            compact::shards::CompactShard::from_bytes(&shard_bytes).expect("decode shard");
        assert_eq!(shard, decoded_shard);
    }

    #[test]
    fn test_wup2_rejects_route_dag_and_oob_style_chunk_and_bad_slot_flags() {
        // 1. Out-of-bounds style_closure_chunks must fail decode.
        let mut proto = WebUIProtocol::default();
        proto.fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("ok")],
                contains_boundary: false,
            },
        );
        proto.style_closures.insert(
            "index.html".to_string(),
            ComponentStyleClosure {
                component_tags: Vec::new(),
                style_chunks: vec![99],
            },
        );
        let compact = CompactProtocol::from_ir(&proto).expect("lower");
        let bytes = compact.to_bytes().expect("encode");
        assert!(
            CompactProtocol::from_bytes(&bytes).is_err(),
            "out-of-bounds style_closure chunk index must be rejected during decode"
        );

        // 2. Diamond route DAG (two parents referencing the same child route) must fail decode.
        let mut dag_proto = CompactProtocol::from_ir(&WebUIProtocol::new(HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/a".to_string(),
                        fragment_id: "p-a".to_string(),
                        children: vec![
                            WebUiFragmentRoute {
                                path: "b".to_string(),
                                fragment_id: "p-a".to_string(),
                                ..Default::default()
                            },
                            WebUiFragmentRoute {
                                path: "c".to_string(),
                                fragment_id: "p-a".to_string(),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    })],
                    contains_boundary: false,
                },
            ),
            (
                "p-a".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("a")],
                    contains_boundary: false,
                },
            ),
        ])))
        .expect("lower route tree");
        // Point both children of route 0 to the same route index 1 (diamond DAG).
        dag_proto.route_children = Box::from([1u32, 1u32]);
        let dag_bytes = dag_proto.to_bytes().expect("encode dag");
        assert!(
            CompactProtocol::from_bytes(&dag_bytes).is_err(),
            "diamond route DAG must be rejected to prevent O(2^N) traversal DoS"
        );

        // 3. Reserved slot_flags bit must fail decode.
        let mut bad_flags = CompactProtocol::from_ir(&WebUIProtocol::new(HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("ok")],
                contains_boundary: false,
            },
        )])))
        .expect("lower");
        bad_flags.body.slot_flags[0] |= 0x80;
        let bad_flag_bytes = bad_flags.to_bytes().expect("encode");
        assert!(
            CompactProtocol::from_bytes(&bad_flag_bytes).is_err(),
            "reserved slot_flags bits must be rejected"
        );
    }

    #[test]
    fn test_wup2_shard_patches_boundary_end_offset_and_rejects_dup_slots() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::boundary(0, "index.html", "hero", None),
                    WebUIFragment::raw("hello"),
                    WebUIFragment::boundary_end(0),
                ],
                contains_boundary: true,
            },
        );
        let compact = CompactProtocol::from_ir(&WebUIProtocol::new(fragments)).expect("lower");
        let shard = compact::shards::CompactShard {
            build_id: "sha256:test".into(),
            shard_id: 2,
            name: "hero".into(),
            depends_on: Box::default(),
            global_slots: Box::from([0u32]),
            body: compact.body,
        };
        let bytes = shard.to_bytes().expect("encode shard");
        let decoded = compact::shards::CompactShard::from_bytes(&bytes).expect("decode shard");
        assert_eq!(
            decoded, shard,
            "decoded shard must restore Boundary.end_offset"
        );
        assert!(matches!(
            decoded.body.ops[0],
            CompactOp::Boundary { end_offset: 2, .. }
        ));

        // Duplicate global_slots must be rejected.
        let mut dup = decoded.clone();
        dup.body.slot_offsets = Box::from([0u32, 3, 3]);
        dup.body.slot_flags = Box::from([0u8, 0]);
        dup.global_slots = Box::from([5u32, 5u32]);
        let dup_bytes = dup.to_bytes().expect("encode dup shard");
        assert!(compact::shards::CompactShard::from_bytes(&dup_bytes).is_err());
    }

    #[test]
    fn test_wup2_root_virtual_for_handles_closed_siblings_comments_and_nested_wrappers() {
        let vcfg = Some(VirtualRepeatConfig {
            row_size: 40.0,
            ..Default::default()
        });
        let mut fragments = HashMap::new();
        // Preceding closed sibling + HTML comment + void tag -> still root-level virtual <for>.
        fragments.insert(
            "root-vlist".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!-- rows --><h2>Title</h2><hr>"),
                    WebUIFragment::for_loop_with_virtual("row", "rows", "for-a", vcfg.clone()),
                ],
                contains_boundary: false,
            },
        );
        // Raw chunk starting with `</span><div>` opens a wrapper -> NOT root-level virtual <for>.
        fragments.insert(
            "nested-vlist".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>hdr</span><div>"),
                    WebUIFragment::for_loop_with_virtual("row", "rows", "for-b", vcfg),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert("for-a".to_string(), FragmentList::default());
        fragments.insert("for-b".to_string(), FragmentList::default());

        let compact = CompactProtocol::from_ir(&WebUIProtocol::new(fragments)).expect("lower");
        let root_slot = compact.named_root("root-vlist").expect("root-vlist");
        let nested_slot = compact.named_root("nested-vlist").expect("nested-vlist");
        assert_ne!(
            compact.body.slot_flags(root_slot.0 as usize) & compact::SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR,
            0,
            "preceding closed sibling, comment, and void tag must preserve SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR"
        );
        assert_eq!(
            compact.body.slot_flags(nested_slot.0 as usize)
                & compact::SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR,
            0,
            "virtual <for> inside an open <div> wrapper must not set SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR"
        );
    }

    #[test]
    fn test_wup2_root_virtual_for_carries_comment_state_across_split_raw_ops() {
        let vcfg = Some(VirtualRepeatConfig {
            row_size: 40.0,
            ..Default::default()
        });
        let make_proto = |raws: Vec<&str>| {
            let mut frags: Vec<WebUIFragment> = raws.into_iter().map(WebUIFragment::raw).collect();
            frags.push(WebUIFragment::for_loop_with_virtual(
                "row",
                "rows",
                "for-a",
                vcfg.clone(),
            ));
            let mut fragments = HashMap::new();
            fragments.insert(
                "vlist".to_string(),
                FragmentList {
                    fragments: frags,
                    contains_boundary: false,
                },
            );
            fragments.insert("for-a".to_string(), FragmentList::default());
            WebUIProtocol::new(fragments)
        };

        let combined = make_proto(vec!["<!--<div>-->"]);
        let split_comment = make_proto(vec!["<!--", "<div>-->"]);
        let split_delims = make_proto(vec!["<!-", "-<div>-", "->"]);
        let unclosed_comment = make_proto(vec!["<!--", "<div>"]);

        let has_flag = |ir: &WebUIProtocol| {
            let compact = CompactProtocol::from_ir(ir).expect("lower");
            let slot = compact.named_root("vlist").expect("vlist");
            (compact.body.slot_flags(slot.0 as usize) & compact::SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR)
                != 0
        };
        assert!(has_flag(&combined));
        assert!(
            has_flag(&split_comment),
            "split Raw(\"<!--\") + Raw(\"<div>-->\") must preserve SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR"
        );
        assert!(
            has_flag(&split_delims),
            "comment delimiters split across Raw ops must preserve SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR"
        );
        assert!(
            !has_flag(&unclosed_comment),
            "virtual <for> inside an unclosed comment must not set SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR"
        );
        #[cfg(feature = "content-identity")]
        {
            assert_eq!(
                combined.client_build_id().expect("combined client id"),
                split_comment.client_build_id().expect("split client id"),
                "render-equivalent split comment Raw ops must share the same client fingerprint"
            );
        }
    }

    #[test]
    fn predicate_operand_classify_preserves_u64_and_boundaries() {
        assert_eq!(
            PredicateOperand::classify("0"),
            PredicateOperand::Integer(0)
        );
        assert_eq!(
            PredicateOperand::classify("-0"),
            PredicateOperand::Integer(0)
        );
        assert_eq!(
            PredicateOperand::classify("9223372036854775807"),
            PredicateOperand::Integer(i64::MAX)
        );
        assert_eq!(
            PredicateOperand::classify("-9223372036854775808"),
            PredicateOperand::Integer(i64::MIN)
        );
        assert_eq!(
            PredicateOperand::classify("9223372036854775808"),
            PredicateOperand::Uint(9_223_372_036_854_775_808)
        );
        assert_eq!(
            PredicateOperand::classify("9223372036854775809"),
            PredicateOperand::Uint(9_223_372_036_854_775_809)
        );
        assert_eq!(
            PredicateOperand::classify("18446744073709551615"),
            PredicateOperand::Uint(u64::MAX)
        );
        assert_eq!(
            PredicateOperand::classify("00018446744073709551615"),
            PredicateOperand::Uint(u64::MAX)
        );
        assert_eq!(
            PredicateOperand::classify("18446744073709551616"),
            PredicateOperand::Float(18_446_744_073_709_551_616.0)
        );
        assert_eq!(
            PredicateOperand::classify("-9223372036854775809"),
            PredicateOperand::Float(-9_223_372_036_854_775_808.0)
        );
        assert_eq!(
            PredicateOperand::classify("1e20"),
            PredicateOperand::Float(1e20)
        );
        assert!(matches!(
            PredicateOperand::classify("1e309"),
            PredicateOperand::Float(v) if v.is_infinite() && v.is_sign_positive()
        ));
        let huge = "9".repeat(400);
        assert!(matches!(
            PredicateOperand::classify(&huge),
            PredicateOperand::Float(v) if v.is_infinite() && v.is_sign_positive()
        ));
        assert_eq!(
            PredicateOperand::classify("18446744073709551615abc"),
            PredicateOperand::Invalid
        );
        assert_eq!(
            PredicateOperand::classify("+18446744073709551615"),
            PredicateOperand::Path("+18446744073709551615")
        );
        assert!(
            std::mem::size_of::<PredicateOperand<'_>>() <= 24,
            "PredicateOperand size must stay compact (got {})",
            std::mem::size_of::<PredicateOperand<'_>>()
        );
    }
}
