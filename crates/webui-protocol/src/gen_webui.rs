// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Protocol types and Protobuf 3 wire codecs mirroring `proto/webui.proto`.
// When editing `proto/webui.proto`, update the matching struct/enum/codec
// entries below; `cargo test -p microsoft-webui-protocol` verifies every
// message, field tag, oneof tag, and enum value against `proto/webui.proto`.

/// Per-component metadata keyed by tag name.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ComponentData {
    /// Non-WebUI client-side template payload.
    /// FAST plugins store complete <f-template> HTML here.
    pub template: String,
    /// Compiled component CSS content for the Style and Module strategies.
    /// Empty for Link and for components without CSS.
    pub css: String,
    /// External stylesheet href for the Link CSS strategy.
    /// Set to e.g. "/my-card.css" when the component has a CSS file and the
    /// build used CssStrategy::Link. Empty for Style/Module strategies and
    /// for components without CSS.
    /// Ordered style closures decide which Document or ShadowRoot owns the link.
    pub css_href: String,
    /// Exact @observable + @attr property keys when hydration_mode is KEYS.
    /// Existing SSR host attributes take precedence; bootstrap state fills
    /// attribute-backed properties that were not materialized on the host.
    /// Template roots already exist in the trusted SSR DOM and do not enter
    /// initial state solely because a component has authored browser code.
    /// Sorted and deduplicated; empty for NONE and ALL.
    pub hydration_keys: Vec<String>,
    /// Exact partial-navigation keys when navigation_mode is KEYS. Authored
    /// components use @observable + @attr property keys plus template roots.
    /// Scriptless compiled templates include only their template roots.
    /// Sorted and deduplicated; empty for NONE and ALL.
    pub navigation_keys: Vec<String>,
    /// How initial hydration state is selected for this component.
    pub hydration_mode: i32,
    /// How partial-navigation state is selected for this component. Presence is
    /// significant: protocols produced before projection metadata leave this
    /// absent, so handlers preserve full state instead of treating it as NONE.
    pub navigation_mode: Option<i32>,
    /// Whether this component effectively uses Shadow DOM after build-time
    /// fallback and authored declarative Shadow DOM resolution.
    pub uses_shadow_dom: bool,
    /// Compiler-owned client work policy. Zero/eager is absent on the wire.
    pub work_policy: i32,
    /// True when build-time reachability proved this component is only rendered
    /// statically during SSR (never inside <for>, <if>, <route>, component assets,
    /// or lazy fragments, and owning no <if>/<for> structural blocks) and has no
    /// explicit client-instantiation opt-out. Build-time AOT client codegen elides
    /// the root `h` HTML string and emits `se: 1` for these components.
    pub ssr_only_html: bool,
    /// True when a scriptless Light DOM component is proven SSR-only, has no
    /// component CSS/closures, carries zero reactive bindings/blocks/roots, and
    /// belongs to a non-streaming protocol â€” allowing initial `#webui-data` to
    /// omit its template entry and skip dormant host registration entirely.
    pub inert_ssr_only: bool,
    /// Optional per-component CSS delivery strategy override.
    /// Absent when the component inherits WebUIProtocol.css_strategy.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub css_strategy: Option<i32>,
    /// True when this component is a scriptless static template host (`"th":1`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_template_host: bool,
    /// True when this component was compiled by the WebUI plugin.
    #[cfg_attr(feature = "serde", serde(default))]
    pub has_client_template: bool,
}
/// A graph over one lexical value at a time. Scope edges keep that value;
/// repeat edges descend to collection items. Only scope edges can be gated.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Eq)]
#[derive(Clone, PartialEq, Debug, Default)]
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
#[derive(Eq)]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct HydrationReadNode {
    pub values: Vec<HydrationReadPath>,
    pub repeats: Vec<HydrationReadRepeat>,
    pub scopes: Vec<HydrationReadScope>,
    pub reads_event: bool,
}
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Eq)]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct HydrationReadPath {
    /// Relative path. Empty selects the value itself.
    pub path: Vec<HydrationReadField>,
    /// An identifier condition needs only the input's truthiness, not its data.
    pub truthy: bool,
}
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Eq)]
#[derive(Clone, PartialEq, Debug, Default)]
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
    /// Absent/empty for ordinary structural edges.
    pub lazy_fragment: String,
}
/// Link stylesheet metadata for one static component asset root.
///
/// Shadow builds publish this finite manifest so the framework can begin CSS
/// beside the root module on interaction. Light builds emit the hrefs as
/// deduplicated document stylesheets because their CSS is globally scoped.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ComponentAssetStylePreload {
    /// Root component tag used by defineComponentAssets().
    pub root: String,
    /// Final Link-mode stylesheet hrefs required by this asset graph.
    pub style_hrefs: Vec<String>,
}
/// Root protocol containing all fragment records and build metadata.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiProtocol {
    pub fragments: ::std::collections::HashMap<
        String,
        FragmentList,
    >,
    /// Sorted, deduplicated CSS custom property names used across all components
    /// and entry page styles (e.g., "colorBrandBackground", "spacingMedium").
    /// Only usage via var(--name) is included; local definitions are excluded.
    pub tokens: Vec<String>,
    /// Per-component data keyed by tag name (f-template + CSS).
    pub components: ::std::collections::HashMap<
        String,
        ComponentData,
    >,
    /// Build-wide CSS delivery strategy. Determines how compiled component
    /// resources are installed in each CSS tree.
    pub css_strategy: i32,
    /// Whether initial SSR metadata contains full state or WebUI component
    /// projection. Partial-navigation state remains component-driven.
    pub initial_state_strategy: i32,
    /// Ready-to-write `<link rel="modulepreload">` hrefs for the shared chunks
    /// that the page's critical module entries statically import, in the exact
    /// order they must be emitted (largest chunk first).
    ///
    /// These chunks are named only inside the entry's own bytes, so the browser's
    /// preload scanner cannot discover them until it has downloaded and parsed
    /// the entry. Emitting them as hints removes that serialization.
    ///
    /// Order is load-bearing: preloads are issued in document order over one
    /// connection, so a small chunk ahead of a large one delays the long pole.
    /// The compiler resolves and sorts these at build time so the handler writes
    /// them verbatim with no per-request work.
    pub module_preloads: Vec<String>,
    /// Build-generated document-level rules for component rendering policies.
    /// Empty when no component opts into lazy rendering.
    pub component_render_css: String,
    /// Ordered, deduplicated component style resource tags for each Document or
    /// component-root CSS tree entry point.
    pub style_closures: ::std::collections::HashMap<
        String,
        ComponentStyleClosure,
    >,
    /// Bundled stylesheets in global cascade order. Empty unless the build
    /// enabled CSS bundling, in which case every component that owns a style
    /// resource belongs to exactly one chunk and handlers deliver chunks instead
    /// of individual component resources.
    pub style_chunks: Vec<StyleChunk>,
    /// Build-generated eager metadata for static component asset roots.
    ///
    /// Entries are sorted by root tag. Builds without component assets omit the
    /// field from the wire.
    pub component_asset_style_preloads: Vec<
        ComponentAssetStylePreload,
    >,
    /// Opaque content identity supplied by the compiler. Inventory positions may
    /// only be reused against this same compiled artifact.
    pub build_id: String,
    /// Client-only template sections extracted from lazy if bodies. Keys are
    /// resource identities, not custom-element names.
    pub client_fragments: ::std::collections::HashMap<
        String,
        ClientFragmentData,
    >,
    /// Build-default public URL or path for the build output directory, ending
    /// in "/". Empty when the build set none. Every asset path in this protocol
    /// (stylesheet hrefs, lazy pack paths) is relative to it. Handlers prefix
    /// compiler-emitted stylesheet links and style preload hints with it and pass
    /// it to the browser, unless the request state supplies its own
    /// `$webui.assetBase`. Module preload hints are never prefixed: they name the
    /// application's own scripts, which stay where the application put them.
    pub asset_base: String,
    /// Initial-state read plans by component tag, absent without projected events.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "::std::collections::HashMap::is_empty"))]
    pub hydration_reads: ::std::collections::HashMap<
        String,
        HydrationReadPlan,
    >,
}
/// Compile-time component style resources for one CSS tree.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ComponentStyleClosure {
    /// Component tags in cascade-sensitive first-discovery order.
    pub component_tags: Vec<String>,
    /// Indices into WebUIProtocol.style_chunks covering exactly the components in
    /// component_tags, in the same cascade order. Empty unless the build enabled
    /// CSS bundling. A chunk is listed only when the closure consumes every
    /// component the chunk carries, so delivering a chunk never over-delivers.
    pub style_chunks: Vec<u32>,
}
/// One bundled stylesheet carrying a contiguous run of component styles that
/// share the same set of consuming CSS trees.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct StyleChunk {
    /// Stable build-time chunk name. Surfaces as the data-webui-resource value so
    /// delivered stylesheets stay attributable without a source map.
    pub name: String,
    /// Concatenated compiled CSS for the Style and Module strategies.
    /// Empty for Link.
    pub css: String,
    /// External stylesheet href for the Link strategy.
    /// Empty for Style and Module.
    pub css_href: String,
    /// Component tags whose CSS this chunk concatenates, in cascade order.
    pub component_tags: Vec<String>,
    /// Optional CSS delivery strategy for this chunk when it differs from
    /// WebUIProtocol.css_strategy. Absent inherits WebUIProtocol.css_strategy.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub css_strategy: Option<i32>,
}
/// A list of fragments (needed because protobuf maps cannot have repeated values directly).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct FragmentList {
    pub fragments: Vec<WebUiFragment>,
    /// True when this record directly or transitively reaches a boundary
    /// declaration. Computed once at build time so handlers never graph-walk a
    /// request merely to decide whether rendering can suspend.
    pub contains_boundary: bool,
}
/// A single fragment â€” one of several types.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragment {
    pub fragment: Option<web_ui_fragment::Fragment>,
}
/// Nested message and enum types in `WebUIFragment`.
pub mod web_ui_fragment {
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, PartialEq, Debug)]
    pub enum Fragment {
        Raw(super::WebUiFragmentRaw),
        Component(super::WebUiFragmentComponent),
        ForLoop(Box<super::WebUiFragmentFor>),
        Signal(super::WebUiFragmentSignal),
        IfCond(Box<super::WebUiFragmentIf>),
        Attribute(Box<super::WebUiFragmentAttribute>),
        Plugin(super::WebUiFragmentPlugin),
        Route(Box<super::WebUiFragmentRoute>),
        Outlet(super::WebUiFragmentOutlet),
        Boundary(Box<super::WebUiFragmentBoundary>),
        /// Closes the inline boundary tape opened by the matching Boundary start in
        /// the same fragment list. Carries only the declaration_id without allocating
        /// a boxed WebUIFragmentBoundary struct.
        BoundaryEnd(u32),
    }
}
/// Compile-time streaming boundary declaration start marker, written as an
/// inline tape.
///
/// A declaration emits a Boundary start marker and a BoundaryEnd marker into
/// its owner's fragment record, with the body fragments in between. Ordinary
/// rendering therefore walks the body without any extra record lookup, and
/// streaming suspends and resumes inside the record it is already traversing.
///
/// A declaration can produce multiple response-local occurrences through
/// components, conditions, loops, and routes. Runtime occurrence IDs are
/// therefore assigned later by the handler and are not stored here.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentBoundary {
    /// Stable build-local declaration identity. Shared by the start/end pair.
    pub declaration_id: u32,
    /// Entry or reusable component template that authored this declaration.
    pub owner_fragment_id: String,
    /// Free-form authored name, unique only within owner_fragment_id.
    pub name: String,
    /// Optional normalized key expression (braces stripped at parse time) for
    /// handler evaluation.
    pub key: Option<String>,
    /// Conservative graph result: this declaration may produce multiple runtime
    /// occurrences through repeated component callsites. A `<for>` repeat can no
    /// longer contribute: the build rejects every boundary a repeat body reaches
    /// (`boundary-in-repeat`), because a repeat iteration cannot suspend.
    pub may_repeat: bool,
    /// Optional compiled fragment record for authored `<fallback>...</fallback>`
    /// markup, emitted inside `<?start name="wb{id}">...<?end>` only when this
    /// boundary is deferred out of order. Empty when no fallback was authored
    /// (deferring then emits `<?marker name="wb{id}">`).
    pub fallback_fragment_id: String,
    /// True when compile-time placement analysis proved this declaration sits in
    /// a Document TreeScope (Light DOM) HTML parent â€” entry document, Light-DOM
    /// component templates, or routed `<outlet />` descendants â€” outside any
    /// ShadowRoot, and may be deferred out of order via `<template for="wb{id}">`.
    /// False directly or transitively inside ShadowRoots.
    pub deferrable: bool,
}
/// Declarative route definition linking a URL path template to a component.
/// Nested routes are expressed via repeated children.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentRoute {
    pub path: String,
    pub fragment_id: String,
    pub exact: bool,
    /// Nested child routes rendered at the component's <outlet />.
    pub children: Vec<WebUiFragmentRoute>,
    /// Comma-separated allowlist of query parameters forwarded as attributes.
    /// Empty string means no query params are forwarded (deny-by-default).
    pub allowed_query: String,
    /// When true, the router preserves the mounted component instance across
    /// navigations instead of destroying and recreating it. Opt-in per route.
    pub keep_alive: bool,
    /// Cache tag templates for this route (e.g. "thread:{threadId}", "inbox").
    /// Placeholders like {param} are resolved at render time with actual param values.
    pub cache_tags: Vec<String>,
    /// Invalidation tag templates (e.g. "inbox", "thread:{threadId}").
    /// After a mutation action on this route, these tags are auto-invalidated.
    /// Supports {param} placeholders resolved at render time.
    pub invalidates: Vec<String>,
    /// Component tag name for the pending/loading UI (e.g. "mail-skeleton").
    /// Validated at build time â€” build fails if the component does not exist.
    pub pending_component: String,
    /// Component tag name for the error boundary UI (e.g. "error-page").
    /// Validated at build time â€” build fails if the component does not exist.
    pub error_component: String,
    /// Optional runtime content authored directly inside this route. The record
    /// contains typed boundary references and is rendered only for this route
    /// path; nested route declarations remain in children.
    pub content_fragment_id: String,
    /// The compiler placed this route in ordinary HTML where its matched host's
    /// inline stylesheet can be harvested from the live document during buffered
    /// rendering.
    pub streaming_style_source: bool,
}
/// Outlet placeholder â€” marks where matched child route content renders.
/// Components use this to indicate where nested route children are rendered.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentOutlet {
    /// The compiler placed this outlet in ordinary HTML where its matched child
    /// route's inline stylesheet can be harvested from the live document during
    /// buffered rendering.
    pub streaming_style_source: bool,
}
/// Opaque plugin-specific data passed from parser plugin to handler plugin.
/// WebUI framework does not interpret this data â€” it is a pass-through conduit.
/// Each parser/handler plugin pair defines its own binary contract for the data field.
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
    /// The compiler placed this host in ordinary HTML where its declarative
    /// ShadowRoot can be read by a streaming checkpoint, if its ancestors also
    /// have that guarantee.
    pub streaming_style_source: bool,
}
/// Compile-time configuration for a virtualized `<for>` directive.
/// Absent on ordinary `<for>` fragments (zero wire bytes).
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
    /// CSS length unit for row_size (empty string means "px", 0 wire bytes).
    pub row_unit: String,
    /// CSS length unit for column_size (empty string means "px", 0 wire bytes).
    pub column_unit: String,
    /// Optional explicit SSR row window cap (`virtual-ssr-count="<n>"`).
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub ssr_window_rows: Option<u32>,
}
/// Loop directive iterating over a collection.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentFor {
    pub item: String,
    pub collection: String,
    pub fragment_id: String,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub virtual_config: Option<
        Box<VirtualRepeatConfig>,
    >,
}
/// Dynamic data binding via signal.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct WebUiFragmentSignal {
    pub value: String,
    pub raw: bool,
    /// True inside an HTML raw-text context such as <style>. Raw-text signals do
    /// not own replaceable HTML sibling ranges because comments parse as text.
    pub raw_text_context: bool,
}
/// Conditional rendering fragment.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentIf {
    pub condition: Option<ConditionExpr>,
    pub fragment_id: String,
    /// Keep this ordinary template body out of eager client delivery when inactive.
    /// Scope, events, refs, DOM ownership, and SSR condition semantics are unchanged.
    pub lazy: bool,
}
/// Compiled client metadata for a template section, without a component host.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ClientFragmentData {
    pub owner: String,
    /// Ordinary template resources required by this section; nested lazy edges
    /// are separate roots and are not implicit preload dependencies.
    pub dependencies: Vec<String>,
    pub state_keys: Vec<String>,
    pub state_mode: Option<i32>,
    pub entry: bool,
}
/// Dynamic attribute binding.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct WebUiFragmentAttribute {
    pub name: String,
    /// For simple dynamic attrs, the signal name.
    pub value: String,
    /// For mixed (template) attrs, the sub-stream ID.
    pub template: String,
    /// True for :-prefixed complex attributes.
    pub complex: bool,
    /// True for the first dynamic attribute on a component element.
    pub attr_start: bool,
    /// True for skipped attributes (class, style, role, data-*, aria-*).
    pub attr_skip: bool,
    /// True for static attribute values on components.
    pub raw_value: bool,
    /// For ?-prefixed boolean attributes, the condition tree.
    pub condition_tree: Option<ConditionExpr>,
}
/// A condition expression tree.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ConditionExpr {
    pub expr: Option<condition_expr::Expr>,
}
/// Nested message and enum types in `ConditionExpr`.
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
/// Single identifier (variable name).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct IdentifierCondition {
    pub value: String,
}
/// Per-component client work scheduling policy.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum ComponentWorkPolicy {
    #[default]
    Eager = 0,
    LazyHydration = 1,
    LazyRender = 2,
    Interaction = 3,
    LazyRenderInteraction = 4,
}
impl ComponentWorkPolicy {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Eager => "COMPONENT_WORK_POLICY_EAGER",
            Self::LazyHydration => "COMPONENT_WORK_POLICY_LAZY_HYDRATION",
            Self::LazyRender => "COMPONENT_WORK_POLICY_LAZY_RENDER",
            Self::Interaction => "COMPONENT_WORK_POLICY_INTERACTION",
            Self::LazyRenderInteraction => {
                "COMPONENT_WORK_POLICY_LAZY_RENDER_INTERACTION"
            }
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "COMPONENT_WORK_POLICY_EAGER" => Some(Self::Eager),
            "COMPONENT_WORK_POLICY_LAZY_HYDRATION" => Some(Self::LazyHydration),
            "COMPONENT_WORK_POLICY_LAZY_RENDER" => Some(Self::LazyRender),
            "COMPONENT_WORK_POLICY_INTERACTION" => Some(Self::Interaction),
            "COMPONENT_WORK_POLICY_LAZY_RENDER_INTERACTION" => {
                Some(Self::LazyRenderInteraction)
            }
            _ => None,
        }
    }
}
/// Build-wide initial-state behavior.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum InitialStateStrategy {
    /// Emit the complete state object. Used by default and non-WebUI plugins.
    #[default]
    Full = 0,
    /// Select state from reachable WebUI component surfaces.
    Components = 1,
}
impl InitialStateStrategy {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Full => "INITIAL_STATE_STRATEGY_FULL",
            Self::Components => "INITIAL_STATE_STRATEGY_COMPONENTS",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "INITIAL_STATE_STRATEGY_FULL" => Some(Self::Full),
            "INITIAL_STATE_STRATEGY_COMPONENTS" => Some(Self::Components),
            _ => None,
        }
    }
}
/// Per-component state selection.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum StateProjectionMode {
    /// The component is known not to consume state through this channel.
    #[default]
    None = 0,
    /// Select the component's explicit sorted key list.
    Keys = 1,
    /// The complete surface is unknown, so preserve correctness with full state.
    All = 2,
}
impl StateProjectionMode {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::None => "STATE_PROJECTION_MODE_NONE",
            Self::Keys => "STATE_PROJECTION_MODE_KEYS",
            Self::All => "STATE_PROJECTION_MODE_ALL",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "STATE_PROJECTION_MODE_NONE" => Some(Self::None),
            "STATE_PROJECTION_MODE_KEYS" => Some(Self::Keys),
            "STATE_PROJECTION_MODE_ALL" => Some(Self::All),
            _ => None,
        }
    }
}
/// CSS delivery strategy chosen at build time.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum CssStrategy {
    #[default]
    Link = 0,
    Style = 1,
    Module = 2,
}
impl CssStrategy {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Link => "CSS_STRATEGY_LINK",
            Self::Style => "CSS_STRATEGY_STYLE",
            Self::Module => "CSS_STRATEGY_MODULE",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "CSS_STRATEGY_LINK" => Some(Self::Link),
            "CSS_STRATEGY_STYLE" => Some(Self::Style),
            "CSS_STRATEGY_MODULE" => Some(Self::Module),
            _ => None,
        }
    }
}
/// Virtualized `<for>` layout mode.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum VirtualMode {
    #[default]
    Fixed = 0,
    Measured = 1,
    Grid = 2,
}
impl VirtualMode {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Fixed => "VIRTUAL_MODE_FIXED",
            Self::Measured => "VIRTUAL_MODE_MEASURED",
            Self::Grid => "VIRTUAL_MODE_GRID",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "VIRTUAL_MODE_FIXED" => Some(Self::Fixed),
            "VIRTUAL_MODE_MEASURED" => Some(Self::Measured),
            "VIRTUAL_MODE_GRID" => Some(Self::Grid),
            _ => None,
        }
    }
}
/// Virtualized `<for>` scroll anchoring edge.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum VirtualAnchor {
    #[default]
    Start = 0,
    End = 1,
}
impl VirtualAnchor {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Start => "VIRTUAL_ANCHOR_START",
            Self::End => "VIRTUAL_ANCHOR_END",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "VIRTUAL_ANCHOR_START" => Some(Self::Start),
            "VIRTUAL_ANCHOR_END" => Some(Self::End),
            _ => None,
        }
    }
}
/// Host container classification proven at build time for inert spacer tags.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum VirtualContainerKind {
    #[default]
    VirtualContainerBlock = 0,
    VirtualContainerList = 1,
    VirtualContainerTableBody = 2,
    VirtualContainerGrid2d = 3,
}
impl VirtualContainerKind {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::VirtualContainerBlock => "VIRTUAL_CONTAINER_BLOCK",
            Self::VirtualContainerList => "VIRTUAL_CONTAINER_LIST",
            Self::VirtualContainerTableBody => "VIRTUAL_CONTAINER_TABLE_BODY",
            Self::VirtualContainerGrid2d => "VIRTUAL_CONTAINER_GRID_2D",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "VIRTUAL_CONTAINER_BLOCK" => Some(Self::VirtualContainerBlock),
            "VIRTUAL_CONTAINER_LIST" => Some(Self::VirtualContainerList),
            "VIRTUAL_CONTAINER_TABLE_BODY" => Some(Self::VirtualContainerTableBody),
            "VIRTUAL_CONTAINER_GRID_2D" => Some(Self::VirtualContainerGrid2d),
            _ => None,
        }
    }
}
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum LogicalOperator {
    #[default]
    Unspecified = 0,
    And = 1,
    Or = 2,
}
impl LogicalOperator {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Unspecified => "LOGICAL_OPERATOR_UNSPECIFIED",
            Self::And => "AND",
            Self::Or => "OR",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "LOGICAL_OPERATOR_UNSPECIFIED" => Some(Self::Unspecified),
            "AND" => Some(Self::And),
            "OR" => Some(Self::Or),
            _ => None,
        }
    }
}
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum ComparisonOperator {
    #[default]
    Unspecified = 0,
    GreaterThan = 1,
    LessThan = 2,
    Equal = 3,
    NotEqual = 4,
    GreaterThanOrEqual = 5,
    LessThanOrEqual = 6,
}
impl ComparisonOperator {
    /// String value of the enum field names used in the ProtoBuf definition.
    ///
    /// The values are not transformed in any way and thus are considered stable
    /// (if the ProtoBuf definition does not change) and safe for programmatic use.
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Unspecified => "COMPARISON_OPERATOR_UNSPECIFIED",
            Self::GreaterThan => "GREATER_THAN",
            Self::LessThan => "LESS_THAN",
            Self::Equal => "EQUAL",
            Self::NotEqual => "NOT_EQUAL",
            Self::GreaterThanOrEqual => "GREATER_THAN_OR_EQUAL",
            Self::LessThanOrEqual => "LESS_THAN_OR_EQUAL",
        }
    }
    /// Creates an enum from field names used in the ProtoBuf definition.
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "COMPARISON_OPERATOR_UNSPECIFIED" => Some(Self::Unspecified),
            "GREATER_THAN" => Some(Self::GreaterThan),
            "LESS_THAN" => Some(Self::LessThan),
            "EQUAL" => Some(Self::Equal),
            "NOT_EQUAL" => Some(Self::NotEqual),
            "GREATER_THAN_OR_EQUAL" => Some(Self::GreaterThanOrEqual),
            "LESS_THAN_OR_EQUAL" => Some(Self::LessThanOrEqual),
            _ => None,
        }
    }
}

// ── Protobuf 3 wire codecs & enum helpers ─────────────────────────

impl ComponentWorkPolicy { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for ComponentWorkPolicy { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Eager),
    1 => Ok(Self::LazyHydration),
    2 => Ok(Self::LazyRender),
    3 => Ok(Self::Interaction),
    4 => Ok(Self::LazyRenderInteraction),
    other => Err(other), } } }
impl From<ComponentWorkPolicy> for i32 { fn from(value: ComponentWorkPolicy) -> i32 { value as i32 } }
impl InitialStateStrategy { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for InitialStateStrategy { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Full),
    1 => Ok(Self::Components),
    other => Err(other), } } }
impl From<InitialStateStrategy> for i32 { fn from(value: InitialStateStrategy) -> i32 { value as i32 } }
impl StateProjectionMode { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for StateProjectionMode { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::None),
    1 => Ok(Self::Keys),
    2 => Ok(Self::All),
    other => Err(other), } } }
impl From<StateProjectionMode> for i32 { fn from(value: StateProjectionMode) -> i32 { value as i32 } }
impl CssStrategy { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for CssStrategy { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Link),
    1 => Ok(Self::Style),
    2 => Ok(Self::Module),
    other => Err(other), } } }
impl From<CssStrategy> for i32 { fn from(value: CssStrategy) -> i32 { value as i32 } }
impl VirtualMode { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for VirtualMode { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Fixed),
    1 => Ok(Self::Measured),
    2 => Ok(Self::Grid),
    other => Err(other), } } }
impl From<VirtualMode> for i32 { fn from(value: VirtualMode) -> i32 { value as i32 } }
impl VirtualAnchor { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for VirtualAnchor { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Start),
    1 => Ok(Self::End),
    other => Err(other), } } }
impl From<VirtualAnchor> for i32 { fn from(value: VirtualAnchor) -> i32 { value as i32 } }
impl VirtualContainerKind { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for VirtualContainerKind { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::VirtualContainerBlock),
    1 => Ok(Self::VirtualContainerList),
    2 => Ok(Self::VirtualContainerTableBody),
    3 => Ok(Self::VirtualContainerGrid2d),
    other => Err(other), } } }
impl From<VirtualContainerKind> for i32 { fn from(value: VirtualContainerKind) -> i32 { value as i32 } }
impl LogicalOperator { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for LogicalOperator { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Unspecified),
    1 => Ok(Self::And),
    2 => Ok(Self::Or),
    other => Err(other), } } }
impl From<LogicalOperator> for i32 { fn from(value: LogicalOperator) -> i32 { value as i32 } }
impl ComparisonOperator { #[must_use] pub fn is_valid(value: i32) -> bool { Self::try_from(value).is_ok() } }
impl TryFrom<i32> for ComparisonOperator { type Error = i32; fn try_from(value: i32) -> Result<Self, Self::Error> { match value {
    0 => Ok(Self::Unspecified),
    1 => Ok(Self::GreaterThan),
    2 => Ok(Self::LessThan),
    3 => Ok(Self::Equal),
    4 => Ok(Self::NotEqual),
    5 => Ok(Self::GreaterThanOrEqual),
    6 => Ok(Self::LessThanOrEqual),
    other => Err(other), } } }
impl From<ComparisonOperator> for i32 { fn from(value: ComparisonOperator) -> i32 { value as i32 } }
impl web_ui_fragment::Fragment {
    pub(crate) fn encode_wire(&self, buf: &mut Vec<u8>) { match self {
        Self::Raw(v) => crate::wire::encode_message(1, v, buf),
        Self::Component(v) => crate::wire::encode_message(2, v, buf),
        Self::ForLoop(v) => crate::wire::encode_message(3, v.as_ref(), buf),
        Self::Signal(v) => crate::wire::encode_message(4, v, buf),
        Self::IfCond(v) => crate::wire::encode_message(5, v.as_ref(), buf),
        Self::Attribute(v) => crate::wire::encode_message(6, v.as_ref(), buf),
        Self::Plugin(v) => crate::wire::encode_message(7, v, buf),
        Self::Route(v) => crate::wire::encode_message(8, v.as_ref(), buf),
        Self::Outlet(v) => crate::wire::encode_message(9, v, buf),
        Self::Boundary(v) => crate::wire::encode_message(10, v.as_ref(), buf),
        Self::BoundaryEnd(v) => { crate::wire::encode_key(11, crate::wire::WIRE_VARINT, buf); crate::wire::encode_varint(u64::from(*v), buf); }
    } }
    pub(crate) fn merge_field(slot: &mut Option<Self>, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Raw(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Raw(<WebUiFragmentRaw as WireMessage>::decode_wire(sub, depth + 1)?)); Ok(()) } }
        2 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Component(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Component(<WebUiFragmentComponent as WireMessage>::decode_wire(sub, depth + 1)?)); Ok(()) } }
        3 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::ForLoop(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::ForLoop(Box::new(<WebUiFragmentFor as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        4 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Signal(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Signal(<WebUiFragmentSignal as WireMessage>::decode_wire(sub, depth + 1)?)); Ok(()) } }
        5 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::IfCond(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::IfCond(Box::new(<WebUiFragmentIf as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        6 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Attribute(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Attribute(Box::new(<WebUiFragmentAttribute as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        7 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Plugin(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Plugin(<WebUiFragmentPlugin as WireMessage>::decode_wire(sub, depth + 1)?)); Ok(()) } }
        8 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Route(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Route(Box::new(<WebUiFragmentRoute as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        9 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Outlet(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Outlet(<WebUiFragmentOutlet as WireMessage>::decode_wire(sub, depth + 1)?)); Ok(()) } }
        10 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Boundary(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Boundary(Box::new(<WebUiFragmentBoundary as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        11 => { *slot = Some(Self::BoundaryEnd(crate::wire::read_u32(wire_type, input)?)); Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl condition_expr::Expr {
    pub(crate) fn encode_wire(&self, buf: &mut Vec<u8>) { match self {
        Self::Predicate(v) => crate::wire::encode_message(1, v.as_ref(), buf),
        Self::Not(v) => crate::wire::encode_message(2, v.as_ref(), buf),
        Self::Compound(v) => crate::wire::encode_message(3, v.as_ref(), buf),
        Self::Identifier(v) => crate::wire::encode_message(4, v, buf),
    } }
    pub(crate) fn merge_field(slot: &mut Option<Self>, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Predicate(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Predicate(Box::new(<Predicate as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        2 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Not(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Not(Box::new(<NotCondition as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        3 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Compound(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Compound(Box::new(<CompoundCondition as WireMessage>::decode_wire(sub, depth + 1)?))); Ok(()) } }
        4 => { let mut sub = crate::wire::read_len_slice(wire_type, input)?; if let Some(Self::Identifier(existing)) = slot { existing.merge_wire(&mut sub, depth + 1) } else { *slot = Some(Self::Identifier(<IdentifierCondition as WireMessage>::decode_wire(sub, depth + 1)?)); Ok(()) } }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl ComponentData {
    #[must_use] pub fn hydration_mode(&self) -> StateProjectionMode { StateProjectionMode::try_from(self.hydration_mode).unwrap_or_default() }
    pub fn set_hydration_mode(&mut self, value: StateProjectionMode) { self.hydration_mode = value as i32; }
    #[must_use] pub fn navigation_mode(&self) -> StateProjectionMode { self.navigation_mode.and_then(|v| StateProjectionMode::try_from(v).ok()).unwrap_or_default() }
    pub fn set_navigation_mode(&mut self, value: StateProjectionMode) { self.navigation_mode = Some(value as i32); }
    #[must_use] pub fn work_policy(&self) -> ComponentWorkPolicy { ComponentWorkPolicy::try_from(self.work_policy).unwrap_or_default() }
    pub fn set_work_policy(&mut self, value: ComponentWorkPolicy) { self.work_policy = value as i32; }
    #[must_use] pub fn css_strategy(&self) -> CssStrategy { self.css_strategy.and_then(|v| CssStrategy::try_from(v).ok()).unwrap_or_default() }
    pub fn set_css_strategy(&mut self, value: CssStrategy) { self.css_strategy = Some(value as i32); }
}
impl WireMessage for ComponentData {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.template, buf);
        crate::wire::encode_string(2, &self.css, buf);
        crate::wire::encode_string(3, &self.css_href, buf);
        crate::wire::encode_string_repeated(6, &self.hydration_keys, buf);
        crate::wire::encode_string_repeated(7, &self.navigation_keys, buf);
        crate::wire::encode_i32(8, self.hydration_mode, buf);
        crate::wire::encode_i32_opt(9, self.navigation_mode, buf);
        crate::wire::encode_bool(10, self.uses_shadow_dom, buf);
        crate::wire::encode_i32(11, self.work_policy, buf);
        crate::wire::encode_bool(12, self.ssr_only_html, buf);
        crate::wire::encode_bool(13, self.inert_ssr_only, buf);
        crate::wire::encode_i32_opt(14, self.css_strategy, buf);
        crate::wire::encode_bool(15, self.is_template_host, buf);
        crate::wire::encode_bool(16, self.has_client_template, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.template = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.css = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.css_href = crate::wire::read_string(wire_type, input)?; Ok(()) }
        6 => { self.hydration_keys.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        7 => { self.navigation_keys.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        8 => { self.hydration_mode = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        9 => { self.navigation_mode = Some(crate::wire::read_i32(wire_type, input)?); Ok(()) }
        10 => { self.uses_shadow_dom = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        11 => { self.work_policy = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        12 => { self.ssr_only_html = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        13 => { self.inert_ssr_only = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        14 => { self.css_strategy = Some(crate::wire::read_i32(wire_type, input)?); Ok(()) }
        15 => { self.is_template_host = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        16 => { self.has_client_template = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadPlan {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_repeated(1, &self.roots, buf);
        crate::wire::encode_message_repeated(2, &self.nodes, buf);
        crate::wire::encode_bool(3, self.has_lazy_edges, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_repeated(wire_type, input, &mut self.roots, depth),
        2 => crate::wire::merge_message_repeated(wire_type, input, &mut self.nodes, depth),
        3 => { self.has_lazy_edges = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadRoot {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.key, buf);
        crate::wire::encode_u32(2, self.node, buf);
        crate::wire::encode_bool(3, self.reaches_event, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.key = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.node = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        3 => { self.reaches_event = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadNode {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_repeated(1, &self.values, buf);
        crate::wire::encode_message_repeated(2, &self.repeats, buf);
        crate::wire::encode_message_repeated(3, &self.scopes, buf);
        crate::wire::encode_bool(4, self.reads_event, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_repeated(wire_type, input, &mut self.values, depth),
        2 => crate::wire::merge_message_repeated(wire_type, input, &mut self.repeats, depth),
        3 => crate::wire::merge_message_repeated(wire_type, input, &mut self.scopes, depth),
        4 => { self.reads_event = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadPath {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_repeated(1, &self.path, buf);
        crate::wire::encode_bool(2, self.truthy, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_repeated(wire_type, input, &mut self.path, depth),
        2 => { self.truthy = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadRepeat {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_repeated(1, &self.collection, buf);
        crate::wire::encode_u32(2, self.item, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_repeated(wire_type, input, &mut self.collection, depth),
        2 => { self.item = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadField {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.key, buf);
        crate::wire::encode_u32_opt(2, self.array_index, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.key = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.array_index = Some(crate::wire::read_u32(wire_type, input)?); Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for HydrationReadScope {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.node, buf);
        crate::wire::encode_string(2, &self.lazy_fragment, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.node = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => { self.lazy_fragment = crate::wire::read_string(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ComponentAssetStylePreload {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.root, buf);
        crate::wire::encode_string_repeated(2, &self.style_hrefs, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.root = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.style_hrefs.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WebUiProtocol {
    #[must_use] pub fn css_strategy(&self) -> CssStrategy { CssStrategy::try_from(self.css_strategy).unwrap_or_default() }
    pub fn set_css_strategy(&mut self, value: CssStrategy) { self.css_strategy = value as i32; }
    #[must_use] pub fn initial_state_strategy(&self) -> InitialStateStrategy { InitialStateStrategy::try_from(self.initial_state_strategy).unwrap_or_default() }
    pub fn set_initial_state_strategy(&mut self, value: InitialStateStrategy) { self.initial_state_strategy = value as i32; }
}
impl WireMessage for WebUiProtocol {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string_message_map(1, &self.fragments, buf);
        crate::wire::encode_string_repeated(2, &self.tokens, buf);
        crate::wire::encode_string_message_map(3, &self.components, buf);
        crate::wire::encode_i32(4, self.css_strategy, buf);
        crate::wire::encode_i32(6, self.initial_state_strategy, buf);
        crate::wire::encode_string_repeated(7, &self.module_preloads, buf);
        crate::wire::encode_string(9, &self.component_render_css, buf);
        crate::wire::encode_string_message_map(10, &self.style_closures, buf);
        crate::wire::encode_message_repeated(11, &self.style_chunks, buf);
        crate::wire::encode_message_repeated(12, &self.component_asset_style_preloads, buf);
        crate::wire::encode_string(13, &self.build_id, buf);
        crate::wire::encode_string_message_map(14, &self.client_fragments, buf);
        crate::wire::encode_string(15, &self.asset_base, buf);
        crate::wire::encode_string_message_map(16, &self.hydration_reads, buf);
    }
    fn merge_wire(&mut self, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> {
        if depth > crate::wire::MAX_RECURSION_DEPTH {
            return Err(crate::wire::WireError::RecursionLimit);
        }
        if !input.is_empty() {
            let counts = crate::wire::count_len_fields_array::<17>(input);
            if counts[1] > 0 { self.fragments.reserve(counts[1]); }
            if counts[2] > 0 { self.tokens.reserve_exact(counts[2]); }
            if counts[3] > 0 { self.components.reserve(counts[3]); }
            if counts[7] > 0 { self.module_preloads.reserve_exact(counts[7]); }
            if counts[10] > 0 { self.style_closures.reserve(counts[10]); }
            if counts[11] > 0 { self.style_chunks.reserve_exact(counts[11]); }
            if counts[12] > 0 { self.component_asset_style_preloads.reserve_exact(counts[12]); }
            if counts[14] > 0 { self.client_fragments.reserve(counts[14]); }
            if counts[16] > 0 { self.hydration_reads.reserve(counts[16]); }
        }
        while !input.is_empty() {
            let (tag, wire_type) = crate::wire::read_tag(input)?;
            self.merge_field(tag, wire_type, input, depth)?;
        }
        Ok(())
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_string_message_map(wire_type, input, &mut self.fragments, depth),
        2 => { self.tokens.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        3 => crate::wire::merge_string_message_map(wire_type, input, &mut self.components, depth),
        4 => { self.css_strategy = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        6 => { self.initial_state_strategy = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        7 => { self.module_preloads.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        9 => { self.component_render_css = crate::wire::read_string(wire_type, input)?; Ok(()) }
        10 => crate::wire::merge_string_message_map(wire_type, input, &mut self.style_closures, depth),
        11 => crate::wire::merge_message_repeated(wire_type, input, &mut self.style_chunks, depth),
        12 => crate::wire::merge_message_repeated(wire_type, input, &mut self.component_asset_style_preloads, depth),
        13 => { self.build_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        14 => crate::wire::merge_string_message_map(wire_type, input, &mut self.client_fragments, depth),
        15 => { self.asset_base = crate::wire::read_string(wire_type, input)?; Ok(()) }
        16 => crate::wire::merge_string_message_map(wire_type, input, &mut self.hydration_reads, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ComponentStyleClosure {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string_repeated(1, &self.component_tags, buf);
        crate::wire::encode_u32_packed(2, &self.style_chunks, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.component_tags.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        2 => crate::wire::merge_u32_repeated(wire_type, input, &mut self.style_chunks),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl StyleChunk {
    #[must_use] pub fn css_strategy(&self) -> CssStrategy { self.css_strategy.and_then(|v| CssStrategy::try_from(v).ok()).unwrap_or_default() }
    pub fn set_css_strategy(&mut self, value: CssStrategy) { self.css_strategy = Some(value as i32); }
}
impl WireMessage for StyleChunk {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.name, buf);
        crate::wire::encode_string(2, &self.css, buf);
        crate::wire::encode_string(3, &self.css_href, buf);
        crate::wire::encode_string_repeated(4, &self.component_tags, buf);
        crate::wire::encode_i32_opt(5, self.css_strategy, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.name = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.css = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.css_href = crate::wire::read_string(wire_type, input)?; Ok(()) }
        4 => { self.component_tags.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        5 => { self.css_strategy = Some(crate::wire::read_i32(wire_type, input)?); Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for FragmentList {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_repeated(1, &self.fragments, buf);
        crate::wire::encode_bool(2, self.contains_boundary, buf);
    }
    fn merge_wire(&mut self, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> {
        if depth > crate::wire::MAX_RECURSION_DEPTH {
            return Err(crate::wire::WireError::RecursionLimit);
        }
        if !input.is_empty() {
            let count = crate::wire::count_len_fields(input, 1);
            if count > 0 {
                self.fragments.reserve_exact(count);
            }
        }
        while !input.is_empty() {
            let (tag, wire_type) = crate::wire::read_tag(input)?;
            self.merge_field(tag, wire_type, input, depth)?;
        }
        Ok(())
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_repeated(wire_type, input, &mut self.fragments, depth),
        2 => { self.contains_boundary = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragment {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        if let Some(ref v) = self.fragment { v.encode_wire(buf); }
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1..=11 => web_ui_fragment::Fragment::merge_field(&mut self.fragment, tag, wire_type, input, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentBoundary {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.declaration_id, buf);
        crate::wire::encode_string(2, &self.owner_fragment_id, buf);
        crate::wire::encode_string(3, &self.name, buf);
        crate::wire::encode_string_opt(4, &self.key, buf);
        crate::wire::encode_bool(6, self.may_repeat, buf);
        crate::wire::encode_string(8, &self.fallback_fragment_id, buf);
        crate::wire::encode_bool(9, self.deferrable, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.declaration_id = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => { self.owner_fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.name = crate::wire::read_string(wire_type, input)?; Ok(()) }
        4 => { self.key = Some(crate::wire::read_string(wire_type, input)?); Ok(()) }
        6 => { self.may_repeat = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        8 => { self.fallback_fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        9 => { self.deferrable = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentRoute {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.path, buf);
        crate::wire::encode_string(2, &self.fragment_id, buf);
        crate::wire::encode_bool(3, self.exact, buf);
        crate::wire::encode_message_repeated(4, &self.children, buf);
        crate::wire::encode_string(5, &self.allowed_query, buf);
        crate::wire::encode_bool(6, self.keep_alive, buf);
        crate::wire::encode_string_repeated(7, &self.cache_tags, buf);
        crate::wire::encode_string_repeated(8, &self.invalidates, buf);
        crate::wire::encode_string(9, &self.pending_component, buf);
        crate::wire::encode_string(10, &self.error_component, buf);
        crate::wire::encode_string(11, &self.content_fragment_id, buf);
        crate::wire::encode_bool(12, self.streaming_style_source, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.path = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.exact = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        4 => crate::wire::merge_message_repeated(wire_type, input, &mut self.children, depth),
        5 => { self.allowed_query = crate::wire::read_string(wire_type, input)?; Ok(()) }
        6 => { self.keep_alive = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        7 => { self.cache_tags.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        8 => { self.invalidates.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        9 => { self.pending_component = crate::wire::read_string(wire_type, input)?; Ok(()) }
        10 => { self.error_component = crate::wire::read_string(wire_type, input)?; Ok(()) }
        11 => { self.content_fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        12 => { self.streaming_style_source = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentOutlet {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_bool(1, self.streaming_style_source, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.streaming_style_source = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentPlugin {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_bytes(1, &self.data, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.data = crate::wire::read_bytes(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentRaw {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.value, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.value = crate::wire::read_string(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentComponent {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.fragment_id, buf);
        crate::wire::encode_bool(2, self.streaming_style_source, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.streaming_style_source = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl VirtualRepeatConfig {
    #[must_use] pub fn mode(&self) -> VirtualMode { VirtualMode::try_from(self.mode).unwrap_or_default() }
    pub fn set_mode(&mut self, value: VirtualMode) { self.mode = value as i32; }
    #[must_use] pub fn anchor(&self) -> VirtualAnchor { VirtualAnchor::try_from(self.anchor).unwrap_or_default() }
    pub fn set_anchor(&mut self, value: VirtualAnchor) { self.anchor = value as i32; }
    #[must_use] pub fn container_kind(&self) -> VirtualContainerKind { VirtualContainerKind::try_from(self.container_kind).unwrap_or_default() }
    pub fn set_container_kind(&mut self, value: VirtualContainerKind) { self.container_kind = value as i32; }
}
impl WireMessage for VirtualRepeatConfig {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_i32(1, self.mode, buf);
        crate::wire::encode_f64(2, self.row_size, buf);
        crate::wire::encode_i32(3, self.anchor, buf);
        crate::wire::encode_i32(4, self.container_kind, buf);
        crate::wire::encode_u32(5, self.table_cols, buf);
        crate::wire::encode_f64(6, self.column_size, buf);
        crate::wire::encode_string(7, &self.columns_path, buf);
        crate::wire::encode_u32(8, self.columns_literal, buf);
        crate::wire::encode_string(9, &self.count_path, buf);
        crate::wire::encode_string(10, &self.start_path, buf);
        crate::wire::encode_message_opt(11, &self.sticky_condition, buf);
        crate::wire::encode_bool(12, self.is_aria_grid, buf);
        crate::wire::encode_string(13, &self.row_unit, buf);
        crate::wire::encode_string(14, &self.column_unit, buf);
        crate::wire::encode_u32_opt(15, self.ssr_window_rows, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.mode = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        2 => { self.row_size = crate::wire::read_f64(wire_type, input)?; Ok(()) }
        3 => { self.anchor = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        4 => { self.container_kind = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        5 => { self.table_cols = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        6 => { self.column_size = crate::wire::read_f64(wire_type, input)?; Ok(()) }
        7 => { self.columns_path = crate::wire::read_string(wire_type, input)?; Ok(()) }
        8 => { self.columns_literal = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        9 => { self.count_path = crate::wire::read_string(wire_type, input)?; Ok(()) }
        10 => { self.start_path = crate::wire::read_string(wire_type, input)?; Ok(()) }
        11 => crate::wire::merge_message_field(wire_type, input, &mut self.sticky_condition, depth),
        12 => { self.is_aria_grid = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        13 => { self.row_unit = crate::wire::read_string(wire_type, input)?; Ok(()) }
        14 => { self.column_unit = crate::wire::read_string(wire_type, input)?; Ok(()) }
        15 => { self.ssr_window_rows = Some(crate::wire::read_u32(wire_type, input)?); Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentFor {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.item, buf);
        crate::wire::encode_string(2, &self.collection, buf);
        crate::wire::encode_string(3, &self.fragment_id, buf);
        crate::wire::encode_message_boxed_opt(4, &self.virtual_config, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.item = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.collection = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        4 => crate::wire::merge_message_boxed_field(wire_type, input, &mut self.virtual_config, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentSignal {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.value, buf);
        crate::wire::encode_bool(2, self.raw, buf);
        crate::wire::encode_bool(3, self.raw_text_context, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.value = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.raw = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        3 => { self.raw_text_context = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentIf {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_opt(1, &self.condition, buf);
        crate::wire::encode_string(2, &self.fragment_id, buf);
        crate::wire::encode_bool(3, self.lazy, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_field(wire_type, input, &mut self.condition, depth),
        2 => { self.fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.lazy = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl ClientFragmentData {
    #[must_use] pub fn state_mode(&self) -> StateProjectionMode { self.state_mode.and_then(|v| StateProjectionMode::try_from(v).ok()).unwrap_or_default() }
    pub fn set_state_mode(&mut self, value: StateProjectionMode) { self.state_mode = Some(value as i32); }
}
impl WireMessage for ClientFragmentData {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.owner, buf);
        crate::wire::encode_string_repeated(5, &self.dependencies, buf);
        crate::wire::encode_string_repeated(6, &self.state_keys, buf);
        crate::wire::encode_i32_opt(7, self.state_mode, buf);
        crate::wire::encode_bool(8, self.entry, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.owner = crate::wire::read_string(wire_type, input)?; Ok(()) }
        5 => { self.dependencies.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        6 => { self.state_keys.push(crate::wire::read_string(wire_type, input)?); Ok(()) }
        7 => { self.state_mode = Some(crate::wire::read_i32(wire_type, input)?); Ok(()) }
        8 => { self.entry = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for WebUiFragmentAttribute {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.name, buf);
        crate::wire::encode_string(2, &self.value, buf);
        crate::wire::encode_string(3, &self.template, buf);
        crate::wire::encode_bool(4, self.complex, buf);
        crate::wire::encode_bool(5, self.attr_start, buf);
        crate::wire::encode_bool(6, self.attr_skip, buf);
        crate::wire::encode_bool(7, self.raw_value, buf);
        crate::wire::encode_message_opt(8, &self.condition_tree, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.name = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.value = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.template = crate::wire::read_string(wire_type, input)?; Ok(()) }
        4 => { self.complex = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        5 => { self.attr_start = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        6 => { self.attr_skip = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        7 => { self.raw_value = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        8 => crate::wire::merge_message_field(wire_type, input, &mut self.condition_tree, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ConditionExpr {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        if let Some(ref v) = self.expr { v.encode_wire(buf); }
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1..=4 => condition_expr::Expr::merge_field(&mut self.expr, tag, wire_type, input, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl Predicate {
    #[must_use] pub fn operator(&self) -> ComparisonOperator { ComparisonOperator::try_from(self.operator).unwrap_or_default() }
    pub fn set_operator(&mut self, value: ComparisonOperator) { self.operator = value as i32; }
}
impl WireMessage for Predicate {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.left, buf);
        crate::wire::encode_i32(2, self.operator, buf);
        crate::wire::encode_string(3, &self.right, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.left = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.operator = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        3 => { self.right = crate::wire::read_string(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for NotCondition {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_boxed_opt(1, &self.condition, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_boxed_field(wire_type, input, &mut self.condition, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl CompoundCondition {
    #[must_use] pub fn op(&self) -> LogicalOperator { LogicalOperator::try_from(self.op).unwrap_or_default() }
    pub fn set_op(&mut self, value: LogicalOperator) { self.op = value as i32; }
}
impl WireMessage for CompoundCondition {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_boxed_opt(1, &self.left, buf);
        crate::wire::encode_i32(2, self.op, buf);
        crate::wire::encode_message_boxed_opt(3, &self.right, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_boxed_field(wire_type, input, &mut self.left, depth),
        2 => { self.op = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        3 => crate::wire::merge_message_boxed_field(wire_type, input, &mut self.right, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for IdentifierCondition {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.value, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.value = crate::wire::read_string(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}

// ── Route-Split Protocol Sharding Envelopes (v1) ──────────────────

/// Global shell envelope retaining the authoritative logical graph directory,
/// global catalogs, route declarations, precomputed global facts, shard
/// descriptors, and shell-owned bodies (shard 0).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ProtocolShell {
    pub schema_version: u32,
    pub catalog: Option<WebUiProtocol>,
    pub entry_id: String,
    pub directory: Vec<ShardFragmentInfo>,
    pub shell_bodies: Vec<ShardFragmentBody>,
    pub shards: Vec<ProtocolShardDescriptor>,
    pub boundaries: Vec<ShardBoundaryInfo>,
    pub has_virtual_repeats: bool,
    pub misplaced_streaming_root_openings: bool,
    pub routes: Vec<ShardRouteRecord>,
}

/// Compact logical graph metadata for one global fragment slot.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ShardFragmentInfo {
    pub fragment_id: String,
    pub owner_shard: u32,
    pub local_slot: u32,
    pub edge_words: Vec<u32>,
    pub flags: u32,
    pub fragment_count: u32,
}

/// Separate route declaration record referenced by `SHARD_EDGE_ROUTE` operands.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ShardRouteRecord {
    pub route: Option<WebUiFragmentRoute>,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum ShardEdgeKind {
    #[default]
    Unspecified = 0,
    Component = 1,
    If = 2,
    LazyIf = 3,
    For = 4,
    Attribute = 5,
    Route = 6,
    Outlet = 7,
    BoundaryFallback = 8,
}
impl ShardEdgeKind {
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Unspecified => "SHARD_EDGE_UNSPECIFIED",
            Self::Component => "SHARD_EDGE_COMPONENT",
            Self::If => "SHARD_EDGE_IF",
            Self::LazyIf => "SHARD_EDGE_LAZY_IF",
            Self::For => "SHARD_EDGE_FOR",
            Self::Attribute => "SHARD_EDGE_ATTRIBUTE",
            Self::Route => "SHARD_EDGE_ROUTE",
            Self::Outlet => "SHARD_EDGE_OUTLET",
            Self::BoundaryFallback => "SHARD_EDGE_BOUNDARY_FALLBACK",
        }
    }
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "SHARD_EDGE_UNSPECIFIED" => Some(Self::Unspecified),
            "SHARD_EDGE_COMPONENT" => Some(Self::Component),
            "SHARD_EDGE_IF" => Some(Self::If),
            "SHARD_EDGE_LAZY_IF" => Some(Self::LazyIf),
            "SHARD_EDGE_FOR" => Some(Self::For),
            "SHARD_EDGE_ATTRIBUTE" => Some(Self::Attribute),
            "SHARD_EDGE_ROUTE" => Some(Self::Route),
            "SHARD_EDGE_OUTLET" => Some(Self::Outlet),
            "SHARD_EDGE_BOUNDARY_FALLBACK" => Some(Self::BoundaryFallback),
            _ => None,
        }
    }
    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}
impl TryFrom<i32> for ShardEdgeKind {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unspecified),
            1 => Ok(Self::Component),
            2 => Ok(Self::If),
            3 => Ok(Self::LazyIf),
            4 => Ok(Self::For),
            5 => Ok(Self::Attribute),
            6 => Ok(Self::Route),
            7 => Ok(Self::Outlet),
            8 => Ok(Self::BoundaryFallback),
            other => Err(other),
        }
    }
}
impl From<ShardEdgeKind> for i32 {
    fn from(value: ShardEdgeKind) -> i32 {
        value as i32
    }
}

/// Precomputed global streaming boundary summary.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ShardBoundaryInfo {
    pub declaration_id: u32,
    pub record_slot: u32,
    pub owner_slot: u32,
    pub name: String,
    pub may_emit_link: bool,
    pub hydration_class: i32,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum ShardBoundaryClass {
    #[default]
    Unspecified = 0,
    StaticScriptless = 1,
    StaticInteractive = 2,
    Conditional = 3,
}
impl ShardBoundaryClass {
    pub fn as_str_name(&self) -> &'static str {
        match self {
            Self::Unspecified => "SHARD_BOUNDARY_UNSPECIFIED",
            Self::StaticScriptless => "SHARD_BOUNDARY_STATIC_SCRIPTLESS",
            Self::StaticInteractive => "SHARD_BOUNDARY_STATIC_INTERACTIVE",
            Self::Conditional => "SHARD_BOUNDARY_CONDITIONAL",
        }
    }
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "SHARD_BOUNDARY_UNSPECIFIED" => Some(Self::Unspecified),
            "SHARD_BOUNDARY_STATIC_SCRIPTLESS" => Some(Self::StaticScriptless),
            "SHARD_BOUNDARY_STATIC_INTERACTIVE" => Some(Self::StaticInteractive),
            "SHARD_BOUNDARY_CONDITIONAL" => Some(Self::Conditional),
            _ => None,
        }
    }
    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}
impl TryFrom<i32> for ShardBoundaryClass {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unspecified),
            1 => Ok(Self::StaticScriptless),
            2 => Ok(Self::StaticInteractive),
            3 => Ok(Self::Conditional),
            other => Err(other),
        }
    }
}
impl From<ShardBoundaryClass> for i32 {
    fn from(value: ShardBoundaryClass) -> i32 {
        value as i32
    }
}

/// Metadata and integrity digest for one independently loadable shard binary.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ProtocolShardDescriptor {
    pub shard_id: u32,
    pub name: String,
    pub href: String,
    pub content_hash: String,
    pub byte_length: u32,
    pub depends_on: Vec<u32>,
    pub record_count: u32,
}

/// One fragment list body paired with its authoritative dense global slot.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ShardFragmentBody {
    pub global_slot: u32,
    pub body: Option<FragmentList>,
}

/// Standalone wire payload for `shard.<name>.<64-hex>.bin`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ProtocolShard {
    pub schema_version: u32,
    pub build_id: String,
    pub shard_id: u32,
    pub name: String,
    pub depends_on: Vec<u32>,
    pub bodies: Vec<ShardFragmentBody>,
}

impl WireMessage for ProtocolShell {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.schema_version, buf);
        crate::wire::encode_message_opt(2, &self.catalog, buf);
        crate::wire::encode_string(3, &self.entry_id, buf);
        crate::wire::encode_message_repeated(4, &self.directory, buf);
        crate::wire::encode_message_repeated(5, &self.shell_bodies, buf);
        crate::wire::encode_message_repeated(6, &self.shards, buf);
        crate::wire::encode_message_repeated(7, &self.boundaries, buf);
        crate::wire::encode_bool(8, self.has_virtual_repeats, buf);
        crate::wire::encode_bool(9, self.misplaced_streaming_root_openings, buf);
        crate::wire::encode_message_repeated(10, &self.routes, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.schema_version = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => crate::wire::merge_message_field(wire_type, input, &mut self.catalog, depth),
        3 => { self.entry_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        4 => crate::wire::merge_message_repeated(wire_type, input, &mut self.directory, depth),
        5 => crate::wire::merge_message_repeated(wire_type, input, &mut self.shell_bodies, depth),
        6 => crate::wire::merge_message_repeated(wire_type, input, &mut self.shards, depth),
        7 => crate::wire::merge_message_repeated(wire_type, input, &mut self.boundaries, depth),
        8 => { self.has_virtual_repeats = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        9 => { self.misplaced_streaming_root_openings = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        10 => crate::wire::merge_message_repeated(wire_type, input, &mut self.routes, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ShardFragmentInfo {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_string(1, &self.fragment_id, buf);
        crate::wire::encode_u32(2, self.owner_shard, buf);
        crate::wire::encode_u32(3, self.local_slot, buf);
        crate::wire::encode_u32_packed(4, &self.edge_words, buf);
        crate::wire::encode_u32(5, self.flags, buf);
        crate::wire::encode_u32(6, self.fragment_count, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.fragment_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        2 => { self.owner_shard = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        3 => { self.local_slot = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        4 => crate::wire::merge_u32_repeated(wire_type, input, &mut self.edge_words),
        5 => { self.flags = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        6 => { self.fragment_count = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ShardRouteRecord {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_message_opt(1, &self.route, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => crate::wire::merge_message_field(wire_type, input, &mut self.route, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl ShardBoundaryInfo {
    #[must_use] pub fn hydration_class(&self) -> ShardBoundaryClass { ShardBoundaryClass::try_from(self.hydration_class).unwrap_or_default() }
    pub fn set_hydration_class(&mut self, value: ShardBoundaryClass) { self.hydration_class = value as i32; }
}
impl WireMessage for ShardBoundaryInfo {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.declaration_id, buf);
        crate::wire::encode_u32(2, self.record_slot, buf);
        crate::wire::encode_u32(3, self.owner_slot, buf);
        crate::wire::encode_string(4, &self.name, buf);
        crate::wire::encode_bool(5, self.may_emit_link, buf);
        crate::wire::encode_i32(6, self.hydration_class, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.declaration_id = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => { self.record_slot = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        3 => { self.owner_slot = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        4 => { self.name = crate::wire::read_string(wire_type, input)?; Ok(()) }
        5 => { self.may_emit_link = crate::wire::read_bool(wire_type, input)?; Ok(()) }
        6 => { self.hydration_class = crate::wire::read_i32(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ProtocolShardDescriptor {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.shard_id, buf);
        crate::wire::encode_string(2, &self.name, buf);
        crate::wire::encode_string(3, &self.href, buf);
        crate::wire::encode_string(4, &self.content_hash, buf);
        crate::wire::encode_u32(5, self.byte_length, buf);
        crate::wire::encode_u32_packed(6, &self.depends_on, buf);
        crate::wire::encode_u32(7, self.record_count, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.shard_id = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => { self.name = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.href = crate::wire::read_string(wire_type, input)?; Ok(()) }
        4 => { self.content_hash = crate::wire::read_string(wire_type, input)?; Ok(()) }
        5 => { self.byte_length = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        6 => crate::wire::merge_u32_repeated(wire_type, input, &mut self.depends_on),
        7 => { self.record_count = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ShardFragmentBody {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.global_slot, buf);
        crate::wire::encode_message_opt(2, &self.body, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.global_slot = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => crate::wire::merge_message_field(wire_type, input, &mut self.body, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
impl WireMessage for ProtocolShard {
    fn encode_wire(&self, buf: &mut Vec<u8>) {
        crate::wire::encode_u32(1, self.schema_version, buf);
        crate::wire::encode_string(2, &self.build_id, buf);
        crate::wire::encode_u32(3, self.shard_id, buf);
        crate::wire::encode_string(4, &self.name, buf);
        crate::wire::encode_u32_packed(5, &self.depends_on, buf);
        crate::wire::encode_message_repeated(6, &self.bodies, buf);
    }
    fn merge_field(&mut self, tag: u32, wire_type: u8, input: &mut &[u8], depth: u8) -> Result<(), crate::wire::WireError> { match tag {
        1 => { self.schema_version = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        2 => { self.build_id = crate::wire::read_string(wire_type, input)?; Ok(()) }
        3 => { self.shard_id = crate::wire::read_u32(wire_type, input)?; Ok(()) }
        4 => { self.name = crate::wire::read_string(wire_type, input)?; Ok(()) }
        5 => crate::wire::merge_u32_repeated(wire_type, input, &mut self.depends_on),
        6 => crate::wire::merge_message_repeated(wire_type, input, &mut self.bodies, depth),
        _ => crate::wire::skip_field(tag, wire_type, input, depth),
    } }
}
