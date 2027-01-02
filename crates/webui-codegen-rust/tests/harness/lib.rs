// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compiled AOT fixture modules and shared benchmark state definitions.

#![deny(warnings)]

use serde::Serialize;
use serde_json::{json, Value};
use webui_state::WebUIState;

pub mod escaping {
    include!(concat!(env!("OUT_DIR"), "/escaping_aot.rs"));
}
pub mod escaping_plain {
    include!(concat!(env!("OUT_DIR"), "/escaping_plain_aot.rs"));
}
pub const ESCAPING_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/escaping.protocol.bin"));

pub mod control_flow {
    include!(concat!(env!("OUT_DIR"), "/control_flow_aot.rs"));
}
pub mod control_flow_plain {
    include!(concat!(env!("OUT_DIR"), "/control_flow_plain_aot.rs"));
}
pub const CONTROL_FLOW_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/control_flow.protocol.bin"));

pub mod dom_css_style {
    include!(concat!(env!("OUT_DIR"), "/dom_css_style_aot.rs"));
}
pub mod dom_css_style_plain {
    include!(concat!(env!("OUT_DIR"), "/dom_css_style_plain_aot.rs"));
}
pub const DOM_CSS_STYLE_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/dom_css_style.protocol.bin"));

pub mod dom_css_link {
    include!(concat!(env!("OUT_DIR"), "/dom_css_link_aot.rs"));
}
pub const DOM_CSS_LINK_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/dom_css_link.protocol.bin"));

pub mod dom_css_module {
    include!(concat!(env!("OUT_DIR"), "/dom_css_module_aot.rs"));
}
pub const DOM_CSS_MODULE_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/dom_css_module.protocol.bin"));

pub mod host_attrs {
    include!(concat!(env!("OUT_DIR"), "/host_attrs_aot.rs"));
}
pub const HOST_ATTRS_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/host_attrs.protocol.bin"));

pub mod routing {
    include!(concat!(env!("OUT_DIR"), "/routing_aot.rs"));
}
pub const ROUTING_PROTO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/routing.protocol.bin"));

pub mod lazy_if {
    include!(concat!(env!("OUT_DIR"), "/lazy_if_aot.rs"));
}
pub const LAZY_IF_PROTO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lazy_if.protocol.bin"));

pub mod streaming {
    include!(concat!(env!("OUT_DIR"), "/streaming_aot.rs"));
}
pub const STREAMING_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/streaming.protocol.bin"));

pub mod todo_100 {
    include!(concat!(env!("OUT_DIR"), "/todo_100_aot.rs"));
}
pub mod todo_100_plain {
    include!(concat!(env!("OUT_DIR"), "/todo_100_plain_aot.rs"));
}
pub const TODO_100_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/todo_100.protocol.bin"));

pub mod tri_check {
    include!(concat!(env!("OUT_DIR"), "/tri_check_aot.rs"));
}
pub const TRI_CHECK_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/tri_check.protocol.bin"));

pub mod tri_check_routed {
    include!(concat!(env!("OUT_DIR"), "/tri_check_routed_aot.rs"));
}
pub const TRI_CHECK_ROUTED_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/tri_check_routed.protocol.bin"));

pub mod route_boundary_content {
    include!(concat!(env!("OUT_DIR"), "/route_boundary_content_aot.rs"));
}
pub const ROUTE_BOUNDARY_CONTENT_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/route_boundary_content.protocol.bin"
));

pub mod shared_repeat_inner {
    include!(concat!(env!("OUT_DIR"), "/shared_repeat_inner_aot.rs"));
}
pub const SHARED_REPEAT_INNER_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/shared_repeat_inner.protocol.bin"
));

pub mod nested_lazy_reads {
    include!(concat!(env!("OUT_DIR"), "/nested_lazy_reads_aot.rs"));
}
pub const NESTED_LAZY_READS_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/nested_lazy_reads.protocol.bin"));

pub mod partial_lazy_pruning {
    include!(concat!(env!("OUT_DIR"), "/partial_lazy_pruning_aot.rs"));
}
pub const PARTIAL_LAZY_PRUNING_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/partial_lazy_pruning.protocol.bin"
));

pub mod shared_repeat_props {
    include!(concat!(env!("OUT_DIR"), "/shared_repeat_props_aot.rs"));
}
pub const SHARED_REPEAT_PROPS_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/shared_repeat_props.protocol.bin"
));

pub mod route_free_outlet {
    include!(concat!(env!("OUT_DIR"), "/route_free_outlet_aot.rs"));
}
pub const ROUTE_FREE_OUTLET_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/route_free_outlet.protocol.bin"));

pub mod lazy_link_shadow {
    include!(concat!(env!("OUT_DIR"), "/lazy_link_shadow_aot.rs"));
}
pub const LAZY_LINK_SHADOW_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/lazy_link_shadow.protocol.bin"));

pub mod routed_lazy_deps {
    include!(concat!(env!("OUT_DIR"), "/routed_lazy_deps_aot.rs"));
}
pub const ROUTED_LAZY_DEPS_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/routed_lazy_deps.protocol.bin"));

pub mod routed_bundled_chunks {
    include!(concat!(env!("OUT_DIR"), "/routed_bundled_chunks_aot.rs"));
}
pub const ROUTED_BUNDLED_CHUNKS_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/routed_bundled_chunks.protocol.bin"
));

pub mod plain_subfrags {
    include!(concat!(env!("OUT_DIR"), "/plain_subfrags_aot.rs"));
}
pub const PLAIN_SUBFRAGS_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/plain_subfrags.protocol.bin"));

pub mod headless_link_doctype {
    include!(concat!(env!("OUT_DIR"), "/headless_link_doctype_aot.rs"));
}
pub const HEADLESS_LINK_DOCTYPE_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/headless_link_doctype.protocol.bin"
));

pub mod headless_link_bare {
    include!(concat!(env!("OUT_DIR"), "/headless_link_bare_aot.rs"));
}
pub const HEADLESS_LINK_BARE_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/headless_link_bare.protocol.bin"));

pub mod component_route_boundary_scope {
    include!(concat!(
        env!("OUT_DIR"),
        "/component_route_boundary_scope_aot.rs"
    ));
}
pub const COMPONENT_ROUTE_BOUNDARY_SCOPE_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/component_route_boundary_scope.protocol.bin"
));

pub mod route_content_in_loop {
    include!(concat!(env!("OUT_DIR"), "/route_content_in_loop_aot.rs"));
}
pub const ROUTE_CONTENT_IN_LOOP_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/route_content_in_loop.protocol.bin"
));

pub mod mixed_css_strategies {
    include!(concat!(env!("OUT_DIR"), "/mixed_css_strategies_aot.rs"));
}
pub const MIXED_CSS_STRATEGIES_PROTO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/mixed_css_strategies.protocol.bin"
));

pub mod i18n_messages {
    include!(concat!(env!("OUT_DIR"), "/i18n_messages_aot.rs"));
}
pub mod i18n_messages_plain {
    include!(concat!(env!("OUT_DIR"), "/i18n_messages_plain_aot.rs"));
}
pub const I18N_MESSAGES_PROTO: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/i18n_messages.protocol.bin"));
pub const I18N_MESSAGES_SERVER_PACK_JSON: &str =
    include_str!(concat!(env!("OUT_DIR"), "/i18n_messages.server_pack.json"));

#[derive(Clone, Debug, Serialize, WebUIState)]
pub struct I18nAuthor {
    pub name: String,
}

#[derive(Clone, Debug, Serialize, WebUIState)]
pub struct I18nDownloadItem {
    pub name: String,
    pub author: I18nAuthor,
}

#[derive(Clone, Debug, Serialize, WebUIState)]
#[webui(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct I18nPageState {
    pub search_query: String,
    pub show_lazy: bool,
    pub total: usize,
    pub items: Vec<I18nDownloadItem>,
    #[webui(rename = "$webui")]
    #[serde(rename = "$webui")]
    pub webui: Value,
}

// ── Shared 100-item x 25-field native WebUIState domain model ───────────

#[derive(Clone, Debug, Serialize, WebUIState)]
#[webui(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct ActiveUser {
    pub name: String,
    pub role: String,
    pub team: String,
}

#[derive(Clone, Debug, Serialize, WebUIState)]
#[webui(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct TodoMeta {
    pub region: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, WebUIState)]
#[webui(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub id: u64,
    pub code: String,
    pub title: String,
    pub summary: String,
    pub assignee: String,
    pub assignee_email: String,
    pub assignee_avatar: String,
    pub status: String,
    pub priority: String,
    pub category: String,
    pub project: String,
    pub milestone: String,
    pub due_date: String,
    pub created_at: String,
    pub updated_at: String,
    pub estimate_hours: u32,
    pub logged_hours: u32,
    pub comments_count: u32,
    pub attachments_count: u32,
    pub subtasks_done: u32,
    pub subtasks_total: u32,
    pub completed: bool,
    pub starred: bool,
    pub tags: Vec<String>,
    pub meta: TodoMeta,
}

#[derive(Clone, Debug, WebUIState)]
struct PrivateControlFlowItem {
    label: String,
    priority: i64,
}

#[derive(Clone, Debug, WebUIState)]
struct PrivateControlFlowGroup {
    name: String,
    items: Vec<PrivateControlFlowItem>,
}

/// Typed state fixture exercising:
/// 1. `pub struct` with private field of private nested struct (`groups: Vec<PrivateControlFlowGroup>`),
/// 2. non-derived `OwnedJsonTape` fields (`item`, `title`), and
/// 3. `Self`-referencing fields (`next: Option<Box<Self>>`, `children: Vec<Self>`).
#[derive(Debug, WebUIState)]
#[webui(rename_all = "camelCase")]
pub struct ControlFlowTypedState {
    pub is_admin: bool,
    pub is_active: bool,
    pub is_guest: bool,
    pub is_viewer: bool,
    pub is_locked: bool,
    pub count: i64,
    pub status: String,
    pub score: f64,
    pub target_score: i64,
    pub max_u64: u64,
    pub above_i64: u64,
    pub pow63: u64,
    pub title: webui_handler::OwnedJsonTape,
    pub item: webui_handler::OwnedJsonTape,
    groups: Vec<PrivateControlFlowGroup>,
    #[allow(private_interfaces)]
    pub featured: Option<PrivateControlFlowItem>,
    pub next: Option<Box<Self>>,
    pub children: Vec<Self>,
}

impl ControlFlowTypedState {
    #[must_use]
    pub fn sample() -> Self {
        Self {
            is_admin: true,
            is_active: true,
            is_guest: false,
            is_viewer: true,
            is_locked: false,
            count: 10,
            status: "active".to_owned(),
            score: 10.0,
            target_score: 10,
            max_u64: u64::MAX,
            above_i64: 9_223_372_036_854_775_809,
            pow63: 9_223_372_036_854_775_808,
            title: webui_handler::OwnedJsonTape::parse_str("\"Hello\"").expect("title tape"),
            item: webui_handler::OwnedJsonTape::parse_str(r#"{"missingOnItem":"global-fallback"}"#)
                .expect("item tape"),
            groups: vec![
                PrivateControlFlowGroup {
                    name: "Alpha".to_owned(),
                    items: vec![
                        PrivateControlFlowItem {
                            label: "One".to_owned(),
                            priority: 3,
                        },
                        PrivateControlFlowItem {
                            label: "Two".to_owned(),
                            priority: 1,
                        },
                    ],
                },
                PrivateControlFlowGroup {
                    name: "Empty".to_owned(),
                    items: Vec::new(),
                },
            ],
            featured: None,
            next: None,
            children: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, WebUIState)]
pub struct SharedTreeNode {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<SharedTreeNode>>,
}

#[derive(Clone, Debug, Serialize, WebUIState)]
#[webui(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct SharedRepeatPageState {
    pub tree_data: Vec<SharedTreeNode>,
    pub host_label: String,
    pub alt_label: String,
    pub label: String,
    pub shadowed: String,
    pub show_extra: bool,
    pub lazy_note: String,
}

#[derive(Clone, Debug, Serialize, WebUIState)]
#[webui(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct TodoPageState {
    pub page_title: String,
    pub workspace_name: String,
    pub workspace_slug: String,
    pub active_user: ActiveUser,
    pub open_count: usize,
    pub done_count: usize,
    pub sprint_name: String,
    pub compact_mode: bool,
    pub items: Vec<TodoItem>,
}

const ASSIGNEES: &[(&str, &str, &str)] = &[
    ("Sarah Chen", "sarah@contoso.example", "SC"),
    ("Marcus O'Brien", "marcus@contoso.example", "MO"),
    ("Yuki Tanaka", "yuki@contoso.example", "YT"),
    ("Priya Sharma", "priya@contoso.example", "PS"),
    ("Luis Ramirez", "luis@contoso.example", "LR"),
    ("Amara Okafor", "amara@contoso.example", "AO"),
];

const STATUSES: &[&str] = &["open", "in-progress", "review", "done"];
const PRIORITIES: &[&str] = &["low", "medium", "high", "critical"];
const CATEGORIES: &[&str] = &["backend", "compiler", "docs", "infra", "runtime"];
const PROJECTS: &[&str] = &["Core Engine", "Edge Server", "Design System", "CLI Tools"];
const REGIONS: &[&str] = &["us-west", "us-east", "eu-central", "ap-east"];

/// Construct a deterministic `count`-item todo workload (`25` dynamic fields per item).
#[must_use]
pub fn build_todo_state(count: usize) -> TodoPageState {
    let mut items = Vec::with_capacity(count);
    let mut done_count = 0usize;

    for i in 0..count {
        let (assignee, email, avatar) = ASSIGNEES[i % ASSIGNEES.len()];
        let status = STATUSES[i % STATUSES.len()];
        let completed = status == "done";
        if completed {
            done_count += 1;
        }
        let priority = PRIORITIES[i % PRIORITIES.len()];
        let category = CATEGORIES[i % CATEGORIES.len()];
        let project = PROJECTS[i % PROJECTS.len()];
        let region = REGIONS[i % REGIONS.len()];
        let tags = if i % 5 == 0 {
            vec!["perf".to_owned(), "ssr".to_owned(), "q4/release".to_owned()]
        } else {
            vec![category.to_owned(), priority.to_owned()]
        };

        items.push(TodoItem {
            id: (i + 1) as u64,
            code: format!("WUI-{:04}", i + 1),
            title: format!("Optimize render pipeline stage #{i} <fast & safe>"),
            summary: format!(
                "Eliminate redundant allocations in module {project} for sprint batch {i} & verify byte-exact HTML output."
            ),
            assignee: assignee.to_owned(),
            assignee_email: email.to_owned(),
            assignee_avatar: avatar.to_owned(),
            status: status.to_owned(),
            priority: priority.to_owned(),
            category: category.to_owned(),
            project: project.to_owned(),
            milestone: format!("M{}", (i % 4) + 1),
            due_date: format!("2026-12-{:02}", (i % 28) + 1),
            created_at: format!("2026-11-{:02}", (i % 28) + 1),
            updated_at: format!("2026-12-{:02}", ((i + 3) % 28) + 1),
            estimate_hours: u32::try_from((i % 8) + 2).unwrap_or(2),
            logged_hours: u32::try_from(i % 6).unwrap_or(0),
            comments_count: u32::try_from(i % 14).unwrap_or(0),
            attachments_count: u32::try_from(i % 4).unwrap_or(0),
            subtasks_done: u32::try_from(i % 5).unwrap_or(0),
            subtasks_total: 5,
            completed,
            starred: i % 3 == 0,
            tags,
            meta: TodoMeta {
                region: region.to_owned(),
                source: if i % 2 == 0 { "github" } else { "internal" }.to_owned(),
            },
        });
    }

    TodoPageState {
        page_title: "WebUI Tasks — Sprint 42".to_owned(),
        workspace_name: "WebUI Engineering".to_owned(),
        workspace_slug: "webui-eng".to_owned(),
        active_user: ActiveUser {
            name: "Alex Rivera".to_owned(),
            role: "Staff Engineer".to_owned(),
            team: "Rendering".to_owned(),
        },
        open_count: count.saturating_sub(done_count),
        done_count,
        sprint_name: "Sprint 42".to_owned(),
        compact_mode: false,
        items,
    }
}

/// Convert [`TodoPageState`] into a `serde_json::Value` for differential comparison.
#[must_use]
pub fn build_todo_json_value(state: &TodoPageState) -> Value {
    serde_json::to_value(state).unwrap_or_else(|_| json!({}))
}
