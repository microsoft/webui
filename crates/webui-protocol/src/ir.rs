// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Mutable build-time compiler IR structs (no legacy wire codecs).
//!
//! Runtime-only hosts (`webui-wasm` handler, `webui-ffi`, `webui-node` runtime)
//! disable the `compiler-ir` feature so these heap-heavy graph structures are
//! compiled out completely; the sole wire format and runtime representation is
//! [`crate::compact::CompactProtocol`] (`WUP2`).

use std::collections::HashMap;

use crate::enums::{
    ComparisonOperator, ComponentWorkPolicy, CssStrategy, InitialStateStrategy, LogicalOperator,
    StateProjectionMode, VirtualAnchor, VirtualContainerKind, VirtualMode,
};

/// Per-component metadata keyed by tag name.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ComponentData {
    /// Non-WebUI client-side template payload (FAST `<f-template>` HTML).
    pub template: String,
    /// Compiled component CSS content for the Style and Module strategies.
    pub css: String,
    /// External stylesheet href for the Link CSS strategy.
    pub css_href: String,
    /// Exact `@observable` + `@attr` property keys when `hydration_mode` is `Keys`.
    pub hydration_keys: Vec<String>,
    /// Exact partial-navigation keys when `navigation_mode` is `Keys`.
    pub navigation_keys: Vec<String>,
    /// How initial hydration state is selected for this component.
    pub hydration_mode: i32,
    /// How partial-navigation state is selected for this component.
    pub navigation_mode: Option<i32>,
    /// Whether this component effectively uses Shadow DOM.
    pub uses_shadow_dom: bool,
    /// Compiler-owned client work policy.
    pub work_policy: i32,
    /// True when build-time reachability proved this component is SSR-only HTML.
    pub ssr_only_html: bool,
    /// True when a scriptless Light DOM component is proven inert SSR-only.
    pub inert_ssr_only: bool,
    /// Optional per-component CSS delivery strategy override.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub css_strategy: Option<i32>,
    /// True when this component is a scriptless static template host (`"th":1`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_template_host: bool,
    /// True when this component was compiled by the WebUI plugin.
    #[cfg_attr(feature = "serde", serde(default))]
    pub has_client_template: bool,
}

impl ComponentData {
    #[must_use]
    pub fn hydration_mode(&self) -> StateProjectionMode {
        StateProjectionMode::try_from(self.hydration_mode).unwrap_or_default()
    }
    pub fn set_hydration_mode(&mut self, value: StateProjectionMode) {
        self.hydration_mode = value as i32;
    }
    #[must_use]
    pub fn navigation_mode(&self) -> StateProjectionMode {
        self.navigation_mode
            .and_then(|v| StateProjectionMode::try_from(v).ok())
            .unwrap_or_default()
    }
    pub fn set_navigation_mode(&mut self, value: StateProjectionMode) {
        self.navigation_mode = Some(value as i32);
    }
    #[must_use]
    pub fn work_policy(&self) -> ComponentWorkPolicy {
        ComponentWorkPolicy::try_from(self.work_policy).unwrap_or_default()
    }
    pub fn set_work_policy(&mut self, value: ComponentWorkPolicy) {
        self.work_policy = value as i32;
    }
    #[must_use]
    pub fn css_strategy(&self) -> CssStrategy {
        self.css_strategy
            .and_then(|v| CssStrategy::try_from(v).ok())
            .unwrap_or_default()
    }
    pub fn set_css_strategy(&mut self, value: CssStrategy) {
        self.css_strategy = Some(value as i32);
    }
}

/// Lexical initial-state read plan for one component.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct HydrationReadPlan {
    pub roots: Vec<HydrationReadRoot>,
    pub nodes: Vec<HydrationReadNode>,
    pub has_lazy_edges: bool,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct HydrationReadRoot {
    pub key: String,
    pub node: u32,
    pub reaches_event: bool,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct HydrationReadNode {
    pub values: Vec<HydrationReadPath>,
    pub repeats: Vec<HydrationReadRepeat>,
    pub scopes: Vec<HydrationReadScope>,
    pub reads_event: bool,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct HydrationReadPath {
    pub path: Vec<HydrationReadField>,
    pub truthy: bool,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct HydrationReadRepeat {
    pub collection: Vec<HydrationReadField>,
    pub item: u32,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct HydrationReadField {
    pub key: String,
    pub array_index: Option<u32>,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct HydrationReadScope {
    pub node: u32,
    pub lazy_fragment: String,
}

/// Link stylesheet metadata for one static component asset root.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ComponentAssetStylePreload {
    pub root: String,
    pub style_hrefs: Vec<String>,
}

/// Root build-time protocol IR containing all fragment records and build metadata.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUIProtocol {
    pub fragments: HashMap<String, FragmentList>,
    pub tokens: Vec<String>,
    pub components: HashMap<String, ComponentData>,
    pub css_strategy: i32,
    pub initial_state_strategy: i32,
    pub module_preloads: Vec<String>,
    pub component_render_css: String,
    pub style_closures: HashMap<String, ComponentStyleClosure>,
    pub style_chunks: Vec<StyleChunk>,
    pub component_asset_style_preloads: Vec<ComponentAssetStylePreload>,
    pub build_id: String,
    pub client_fragments: HashMap<String, ClientFragmentData>,
    pub asset_base: String,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "HashMap::is_empty")
    )]
    pub hydration_reads: HashMap<String, HydrationReadPlan>,
}

impl WebUIProtocol {
    #[must_use]
    pub fn css_strategy(&self) -> CssStrategy {
        CssStrategy::try_from(self.css_strategy).unwrap_or_default()
    }
    pub fn set_css_strategy(&mut self, value: CssStrategy) {
        self.css_strategy = value as i32;
    }
    #[must_use]
    pub fn initial_state_strategy(&self) -> InitialStateStrategy {
        InitialStateStrategy::try_from(self.initial_state_strategy).unwrap_or_default()
    }
    pub fn set_initial_state_strategy(&mut self, value: InitialStateStrategy) {
        self.initial_state_strategy = value as i32;
    }
}

/// Compile-time component style resources for one CSS tree.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ComponentStyleClosure {
    pub component_tags: Vec<String>,
    pub style_chunks: Vec<u32>,
}

/// One bundled stylesheet carrying a contiguous run of component styles.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct StyleChunk {
    pub name: String,
    pub css: String,
    pub css_href: String,
    pub component_tags: Vec<String>,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub css_strategy: Option<i32>,
}

impl StyleChunk {
    #[must_use]
    pub fn css_strategy(&self) -> CssStrategy {
        self.css_strategy
            .and_then(|v| CssStrategy::try_from(v).ok())
            .unwrap_or_default()
    }
    pub fn set_css_strategy(&mut self, value: CssStrategy) {
        self.css_strategy = Some(value as i32);
    }
}

/// A list of fragments belonging to one compiled record.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct FragmentList {
    pub fragments: Vec<WebUiFragment>,
    pub contains_boundary: bool,
}

/// A single compiled fragment instruction.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragment {
    pub fragment: Option<web_ui_fragment::Fragment>,
}

/// Nested enum types in [`WebUiFragment`].
pub mod web_ui_fragment {
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, PartialEq, Debug)]
    pub enum Fragment {
        Raw(super::WebUiFragmentRaw),
        Component(super::WebUiFragmentComponent),
        ForLoop(Box<super::WebUiFragmentFor>),
        Signal(super::WebUiFragmentSignal),
        /// Compiler-owned message, never a reactive state root.
        Message(Box<crate::i18n::MessageUse>),
        IfCond(Box<super::WebUiFragmentIf>),
        Attribute(Box<super::WebUiFragmentAttribute>),
        Plugin(super::WebUiFragmentPlugin),
        Route(Box<super::WebUiFragmentRoute>),
        Outlet(super::WebUiFragmentOutlet),
        Boundary(Box<super::WebUiFragmentBoundary>),
        BoundaryEnd(u32),
    }
}

/// Compile-time streaming boundary declaration start marker.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentBoundary {
    pub declaration_id: u32,
    pub owner_fragment_id: String,
    pub name: String,
    pub key: Option<String>,
    pub may_repeat: bool,
    pub fallback_fragment_id: String,
    pub deferrable: bool,
}

/// Declarative route definition linking a URL path template to a component.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentRoute {
    pub path: String,
    pub fragment_id: String,
    pub exact: bool,
    pub children: Vec<WebUiFragmentRoute>,
    pub allowed_query: String,
    pub keep_alive: bool,
    pub cache_tags: Vec<String>,
    pub invalidates: Vec<String>,
    pub pending_component: String,
    pub error_component: String,
    pub content_fragment_id: String,
    pub streaming_style_source: bool,
}

/// Outlet placeholder marking where matched child route content renders.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentOutlet {
    pub streaming_style_source: bool,
}

/// Opaque plugin-specific data passed from parser plugin to handler plugin (FAST).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentPlugin {
    pub data: Vec<u8>,
}

/// Static text or HTML content.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentRaw {
    pub value: String,
}

/// Reference to a reusable component fragment.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentComponent {
    pub fragment_id: String,
    pub streaming_style_source: bool,
}

/// Compile-time configuration for a virtualized `<for>` directive.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct VirtualRepeatConfig {
    pub mode: i32,
    pub row_size: f64,
    pub anchor: i32,
    pub container_kind: i32,
    pub table_cols: u32,
    pub column_size: f64,
    pub columns_path: String,
    pub columns_literal: u32,
    pub count_path: String,
    pub start_path: String,
    pub sticky_condition: Option<ConditionExpr>,
    pub is_aria_grid: bool,
    pub row_unit: String,
    pub column_unit: String,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub ssr_window_rows: Option<u32>,
}

impl VirtualRepeatConfig {
    #[must_use]
    pub fn mode(&self) -> VirtualMode {
        VirtualMode::try_from(self.mode).unwrap_or_default()
    }
    pub fn set_mode(&mut self, value: VirtualMode) {
        self.mode = value as i32;
    }
    #[must_use]
    pub fn anchor(&self) -> VirtualAnchor {
        VirtualAnchor::try_from(self.anchor).unwrap_or_default()
    }
    pub fn set_anchor(&mut self, value: VirtualAnchor) {
        self.anchor = value as i32;
    }
    #[must_use]
    pub fn container_kind(&self) -> VirtualContainerKind {
        VirtualContainerKind::try_from(self.container_kind).unwrap_or_default()
    }
    pub fn set_container_kind(&mut self, value: VirtualContainerKind) {
        self.container_kind = value as i32;
    }
}

/// Loop directive iterating over a collection.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentFor {
    pub item: String,
    pub collection: String,
    pub fragment_id: String,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub virtual_config: Option<Box<VirtualRepeatConfig>>,
}

/// Dynamic data binding via signal.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentSignal {
    pub value: String,
    pub raw: bool,
    pub raw_text_context: bool,
}

/// Conditional rendering fragment.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentIf {
    pub condition: Option<ConditionExpr>,
    pub fragment_id: String,
    pub lazy: bool,
}

/// Compiled client metadata for a template section, without a component host.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ClientFragmentData {
    pub owner: String,
    pub dependencies: Vec<String>,
    pub state_keys: Vec<String>,
    pub state_mode: Option<i32>,
    pub entry: bool,
}

impl ClientFragmentData {
    #[must_use]
    pub fn state_mode(&self) -> StateProjectionMode {
        self.state_mode
            .and_then(|v| StateProjectionMode::try_from(v).ok())
            .unwrap_or_default()
    }
    pub fn set_state_mode(&mut self, value: StateProjectionMode) {
        self.state_mode = Some(value as i32);
    }
}

/// Dynamic attribute binding.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentAttribute {
    pub name: String,
    pub value: String,
    pub template: String,
    pub complex: bool,
    pub attr_start: bool,
    pub attr_skip: bool,
    pub raw_value: bool,
    pub condition_tree: Option<ConditionExpr>,
}

/// A condition expression tree.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ConditionExpr {
    pub expr: Option<condition_expr::Expr>,
}

/// Nested enum types in [`ConditionExpr`].
pub mod condition_expr {
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, PartialEq, Debug)]
    pub enum Expr {
        Predicate(Box<super::Predicate>),
        Not(Box<super::NotCondition>),
        Compound(Box<super::CompoundCondition>),
        Identifier(super::IdentifierCondition),
    }
}

/// Simple comparison predicate.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Predicate {
    pub left: String,
    pub operator: i32,
    pub right: String,
}

impl Predicate {
    #[must_use]
    pub fn operator(&self) -> ComparisonOperator {
        ComparisonOperator::try_from(self.operator).unwrap_or_default()
    }
    pub fn set_operator(&mut self, value: ComparisonOperator) {
        self.operator = value as i32;
    }
}

/// Negation wrapper.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct NotCondition {
    pub condition: Option<Box<ConditionExpr>>,
}

/// Two conditions joined by a logical operator.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct CompoundCondition {
    pub left: Option<Box<ConditionExpr>>,
    pub op: i32,
    pub right: Option<Box<ConditionExpr>>,
}

impl CompoundCondition {
    #[must_use]
    pub fn op(&self) -> LogicalOperator {
        LogicalOperator::try_from(self.op).unwrap_or_default()
    }
    pub fn set_op(&mut self, value: LogicalOperator) {
        self.op = value as i32;
    }
}

/// Single identifier (variable name).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct IdentifierCondition {
    pub value: String,
}
