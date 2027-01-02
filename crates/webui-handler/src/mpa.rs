// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-JS Multi-Page Application (MPA) navigation preset.
//!
//! Emits a CSP-nonced `<script type="speculationrules">` scoped to declared
//! safe GET `<route>` patterns (automatically excluding mutating/action routes)
//! plus optional cross-document `@view-transition { navigation: auto; }`.
//!
//! Strictly opt-in for MPA apps that do not load `WebUIRouter`. Iterative,
//! zero recursion, zero regular expressions.

use std::collections::HashSet;

#[cfg(feature = "compiler-ir")]
use webui_protocol::WebUIProtocol;
use webui_protocol::{CompactOp, CompactProtocol, FragId};

use crate::html_encode::encode_safe;
use crate::route_matcher::resolve_route_path_cow;
use crate::{ResponseWriter, Result};

/// Browser speculation action for MPA document navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeculationAction {
    /// Fetch the target HTML response into the browser's prefetch cache.
    Prefetch,
    /// Prerender the target document in an invisible background browsing context.
    #[default]
    Prerender,
}

impl SpeculationAction {
    /// Speculation Rules JSON top-level key (`"prefetch"` or `"prerender"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prefetch => "prefetch",
            Self::Prerender => "prerender",
        }
    }
}

/// Browser speculation trigger aggressiveness (`eagerness`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeculationEagerness {
    /// Trigger on pointer-down / touch-start.
    Conservative,
    /// Trigger after a short hover (~200ms) or pointer-down.
    #[default]
    Moderate,
    /// Trigger immediately for matching links in the document.
    Eager,
}

impl SpeculationEagerness {
    /// Speculation Rules JSON `eagerness` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Moderate => "moderate",
            Self::Eager => "eager",
        }
    }
}

/// Opt-in zero-JS MPA navigation configuration for `webui-handler` and `webui-press`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MpaNavigationConfig {
    /// Speculation action (`Prerender` by default, or `Prefetch`).
    pub action: SpeculationAction,
    /// Speculation eagerness (`Moderate` by default).
    pub eagerness: SpeculationEagerness,
    /// Emit `<style>@view-transition{navigation:auto}</style>` for native
    /// cross-document view transitions (default `true`).
    pub view_transitions: bool,
    /// Additional URL patterns to exclude from speculation (e.g. `"/logout"`).
    pub exclude_patterns: Vec<String>,
}

impl Default for MpaNavigationConfig {
    fn default() -> Self {
        Self {
            action: SpeculationAction::Prerender,
            eagerness: SpeculationEagerness::Moderate,
            view_transitions: true,
            exclude_patterns: Vec::new(),
        }
    }
}

/// Safe GET route patterns and auto-excluded mutating/action route patterns
/// collected from a compiled protocol's `<route>` tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MpaRoutePatterns {
    /// Allowed non-mutating GET URLPattern `href_matches` globs.
    pub allow: Vec<String>,
    /// Auto-excluded mutating/action URLPattern `href_matches` globs emitted as
    /// explicit negative conditions so broader parameterized/splat allow
    /// patterns (e.g. `/contacts/*`) never speculate mutating routes
    /// (e.g. `/contacts/add`, `/contacts/*/edit`).
    pub exclude: Vec<String>,
}

/// Collect sorted, deduplicated safe GET route patterns AND auto-excluded
/// mutating/action route patterns reachable from `entry_slot` in a compact protocol.
#[must_use]
pub(crate) fn collect_mpa_route_patterns_compact(
    protocol: &CompactProtocol,
    entry_slot: FragId,
) -> MpaRoutePatterns {
    let mut allow: Vec<String> = Vec::new();
    let mut exclude: Vec<String> = Vec::new();
    let mut visited_records: HashSet<FragId> = HashSet::new();
    let mut record_stack: Vec<FragId> = vec![entry_slot];

    while let Some(slot) = record_stack.pop() {
        if !visited_records.insert(slot) {
            continue;
        }
        for &op in protocol.body.slot_ops(slot.0 as usize) {
            match op {
                CompactOp::Route(route_idx) => {
                    collect_compact_route_patterns(protocol, route_idx, &mut allow, &mut exclude);
                }
                CompactOp::Component { target, .. } | CompactOp::IfCond { target, .. } => {
                    record_stack.push(target);
                }
                CompactOp::ForLoop(idx) => {
                    if let Some(fl) = protocol.body.for_loops.get(idx as usize) {
                        record_stack.push(fl.target);
                    }
                }
                _ => {}
            }
        }
    }

    crate::small_sort::sort(&mut allow);
    allow.dedup();
    crate::small_sort::sort(&mut exclude);
    exclude.dedup();
    MpaRoutePatterns { allow, exclude }
}

/// Collect sorted, deduplicated safe GET route patterns AND auto-excluded
/// mutating/action route patterns reachable from `entry_id`.
#[cfg(feature = "compiler-ir")]
#[must_use]
pub fn collect_mpa_route_patterns(protocol: &WebUIProtocol, entry_id: &str) -> MpaRoutePatterns {
    let Ok(compact) = CompactProtocol::from_ir(protocol) else {
        return MpaRoutePatterns::default();
    };
    let Some(entry_slot) = compact.named_root(entry_id) else {
        return MpaRoutePatterns::default();
    };
    collect_mpa_route_patterns_compact(&compact, entry_slot)
}

/// Collect MPA route patterns directly from a sharded protocol's shell directory
/// and global `CompactProtocol::routes` table.
#[cfg(feature = "shards")]
#[must_use]
pub(crate) fn collect_mpa_route_patterns_from_directory(
    directory: &crate::shards::planner::ShardDirectory,
    catalog: &CompactProtocol,
    entry_id: &str,
) -> MpaRoutePatterns {
    let mut allow: Vec<String> = Vec::new();
    let mut exclude: Vec<String> = Vec::new();
    let Some(entry_slot) = directory.slot(catalog, entry_id) else {
        return MpaRoutePatterns::default();
    };
    let mut visited = vec![false; directory.records.len()];
    let mut stack = vec![entry_slot];
    while let Some(slot) = stack.pop() {
        let idx = slot as usize;
        if visited.get(idx).copied().unwrap_or(true) {
            continue;
        }
        visited[idx] = true;
        for &[_, kind_u32, operand] in directory.edges(slot) {
            let kind =
                webui_protocol::ShardEdgeKind::try_from(i32::try_from(kind_u32).unwrap_or(0))
                    .unwrap_or(webui_protocol::ShardEdgeKind::Unspecified);
            match kind {
                webui_protocol::ShardEdgeKind::Route => {
                    if (operand as usize) < catalog.routes.len() {
                        collect_compact_route_patterns(catalog, operand, &mut allow, &mut exclude);
                    }
                }
                webui_protocol::ShardEdgeKind::Component
                | webui_protocol::ShardEdgeKind::If
                | webui_protocol::ShardEdgeKind::LazyIf
                | webui_protocol::ShardEdgeKind::For => {
                    stack.push(operand);
                }
                _ => {}
            }
        }
    }
    crate::small_sort::sort(&mut allow);
    allow.dedup();
    crate::small_sort::sort(&mut exclude);
    exclude.dedup();
    MpaRoutePatterns { allow, exclude }
}

/// Collect sorted, deduplicated URLPattern `href_matches` globs for all
/// declared non-mutating GET `<route>` definitions reachable from `entry_id`.
///
/// Routes with non-empty `invalidates` (mutation routes) or action-like path
/// segments (`action`, `logout`, `signout`, `delete`, `edit`, `add`, `new`)
/// are excluded automatically so speculation never triggers side-effecting URLs.
#[cfg(feature = "compiler-ir")]
#[must_use]
pub fn collect_get_route_patterns(protocol: &WebUIProtocol, entry_id: &str) -> Vec<String> {
    collect_mpa_route_patterns(protocol, entry_id).allow
}

fn collect_compact_route_patterns(
    protocol: &CompactProtocol,
    root_idx: u32,
    allow: &mut Vec<String>,
    exclude: &mut Vec<String>,
) {
    let mut stack: Vec<(String, bool, u32)> = vec![("/".to_string(), false, root_idx)];
    while let Some((prefix, parent_mutating, route_idx)) = stack.pop() {
        let Some(route) = protocol.routes.get(route_idx as usize) else {
            continue;
        };
        let joined = resolve_route_path_cow(protocol.str(route.path), &prefix).into_owned();
        let is_mutating =
            parent_mutating || route.invalidates_len > 0 || path_looks_mutating(&joined);
        if let Some(pattern) = route_path_to_url_pattern(&joined) {
            if is_mutating {
                exclude.push(pattern);
            } else if route.exact() || route.children_len == 0 {
                // Only add leaf routes or exact routes so a catch-all "/" shell
                // does not silently match excluded child mutation routes.
                allow.push(pattern);
            }
        }
        for &child_idx in protocol.route_child_indices(route) {
            stack.push((joined.clone(), is_mutating, child_idx));
        }
    }
}

fn path_looks_mutating(path: &str) -> bool {
    path.split('/').any(|seg| {
        let lower = seg.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "action"
                | "actions"
                | "logout"
                | "signout"
                | "delete"
                | "remove"
                | "edit"
                | "add"
                | "new"
        )
    })
}

fn route_path_to_url_pattern(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(path.len() + 2);
    for (idx, seg) in path.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        if seg.starts_with(':') || seg == "*" {
            out.push('*');
        } else {
            out.push_str(seg);
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Some(out)
}

/// Write CSP-nonced `<script type="speculationrules">` and optional
/// `<style>@view-transition{navigation:auto}</style>` directly to `writer`.
pub fn write_mpa_head_tags(
    writer: &mut dyn ResponseWriter,
    patterns: &[String],
    config: &MpaNavigationConfig,
    nonce: Option<&str>,
) -> Result<()> {
    write_mpa_head_tags_with_excludes(writer, patterns, &[], config, nonce)
}

/// Write CSP-nonced `<script type="speculationrules">` (combining explicit
/// auto-excluded mutating route patterns and `config.exclude_patterns`) plus
/// optional `<style>@view-transition{navigation:auto}</style>` directly to `writer`.
pub fn write_mpa_head_tags_with_excludes(
    writer: &mut dyn ResponseWriter,
    patterns: &[String],
    auto_excludes: &[String],
    config: &MpaNavigationConfig,
    nonce: Option<&str>,
) -> Result<()> {
    if !patterns.is_empty() {
        writer.write("<script type=\"speculationrules\"")?;
        write_nonce_attr(writer, nonce)?;
        writer.write(">{\"")?;
        writer.write(config.action.as_str())?;
        writer.write("\":[{\"where\":{\"and\":[{\"href_matches\":")?;
        write_json_string_array(writer, patterns)?;
        writer.write(
            "},{\"not\":{\"selector_matches\":\"[data-no-speculate], [rel~=nofollow], [download]\"}}",
        )?;
        if !auto_excludes.is_empty() || !config.exclude_patterns.is_empty() {
            let mut merged: Vec<&str> =
                Vec::with_capacity(auto_excludes.len() + config.exclude_patterns.len());
            for pat in auto_excludes {
                merged.push(pat.as_str());
            }
            for pat in &config.exclude_patterns {
                merged.push(pat.as_str());
            }
            crate::small_sort::sort(&mut merged);
            merged.dedup();
            writer.write(",{\"not\":{\"href_matches\":[")?;
            for (idx, item) in merged.into_iter().enumerate() {
                if idx > 0 {
                    writer.write(",")?;
                }
                write_script_safe_json_string(writer, item)?;
            }
            writer.write("]}}")?;
        }
        writer.write("]},\"eagerness\":\"")?;
        writer.write(config.eagerness.as_str())?;
        writer.write("\"}]}</script>")?;
    }

    if config.view_transitions {
        writer.write("<style")?;
        write_nonce_attr(writer, nonce)?;
        writer.write(">@view-transition{navigation:auto}</style>")?;
    }
    Ok(())
}

/// Render MPA head tags into an owned `String` (used by static generators such
/// as `webui-press` and host adapters).
#[must_use]
pub fn render_mpa_head_tags(
    patterns: &[String],
    config: &MpaNavigationConfig,
    nonce: Option<&str>,
) -> String {
    struct Buf(String);
    impl ResponseWriter for Buf {
        fn write(&mut self, content: &str) -> Result<()> {
            self.0.push_str(content);
            Ok(())
        }
        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }
    let mut buf = Buf(String::with_capacity(256));
    let _ = write_mpa_head_tags(&mut buf, patterns, config, nonce);
    buf.0
}

fn write_nonce_attr(writer: &mut dyn ResponseWriter, nonce: Option<&str>) -> Result<()> {
    if let Some(nonce) = nonce {
        writer.write(" nonce=\"")?;
        writer.write(&encode_safe(nonce))?;
        writer.write("\"")?;
    }
    Ok(())
}

fn write_json_string_array(writer: &mut dyn ResponseWriter, items: &[String]) -> Result<()> {
    writer.write("[")?;
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            writer.write(",")?;
        }
        write_script_safe_json_string(writer, item)?;
    }
    writer.write("]")
}

fn write_script_safe_json_string(writer: &mut dyn ResponseWriter, value: &str) -> Result<()> {
    writer.write("\"")?;
    let mut start = 0;
    for (idx, ch) in value.char_indices() {
        let escaped = match ch {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '<' => Some("\\u003c"),
            '>' => Some("\\u003e"),
            '&' => Some("\\u0026"),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            _ => None,
        };
        if let Some(rep) = escaped {
            if start < idx {
                writer.write(&value[start..idx])?;
            }
            writer.write(rep)?;
            start = idx + ch.len_utf8();
        }
    }
    if start < value.len() {
        writer.write(&value[start..])?;
    }
    writer.write("\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{FragmentList, WebUIFragment, WebUiFragmentRoute as WebUIFragmentRoute};

    fn route(
        path: &str,
        exact: bool,
        invalidates: Vec<&str>,
        children: Vec<WebUIFragmentRoute>,
    ) -> WebUIFragmentRoute {
        WebUIFragmentRoute {
            path: path.into(),
            fragment_id: "comp".into(),
            exact,
            children,
            invalidates: invalidates.into_iter().map(String::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn collects_only_safe_get_routes_and_excludes_mutating_or_action_routes() {
        let root_route = route(
            "/",
            false,
            vec![],
            vec![
                route("", true, vec![], vec![]),
                route("contacts", true, vec![], vec![]),
                route("contacts/:id", true, vec![], vec![]),
                route("contacts/add", true, vec![], vec![]),
                route("contacts/:id/edit", true, vec!["contacts"], vec![]),
                route("logout", true, vec![], vec![]),
                route("save", true, vec!["items"], vec![]),
                route(
                    "account",
                    false,
                    vec![],
                    vec![
                        route("./profile", true, vec![], vec![]),
                        route("/help", true, vec![], vec![]),
                    ],
                ),
            ],
        );
        let protocol = WebUIProtocol {
            fragments: HashMap::from([(
                "index.html".into(),
                FragmentList {
                    contains_boundary: false,
                    fragments: vec![WebUIFragment::route_from(root_route)],
                },
            )]),
            ..Default::default()
        };

        let collected = collect_mpa_route_patterns(&protocol, "index.html");
        assert_eq!(
            collected.allow,
            vec!["/", "/account/profile", "/contacts", "/contacts/*", "/help"]
        );
        assert_eq!(
            collected.exclude,
            vec!["/contacts/*/edit", "/contacts/add", "/logout", "/save"]
        );

        let mut buf = String::new();
        struct StrWriter<'a>(&'a mut String);
        impl ResponseWriter for StrWriter<'_> {
            fn write(&mut self, content: &str) -> Result<()> {
                self.0.push_str(content);
                Ok(())
            }
            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }
        write_mpa_head_tags_with_excludes(
            &mut StrWriter(&mut buf),
            &collected.allow,
            &collected.exclude,
            &MpaNavigationConfig::default(),
            None,
        )
        .unwrap();
        assert!(
            buf.contains(
                r#""not":{"href_matches":["/contacts/*/edit","/contacts/add","/logout","/save"]}"#
            ),
            "overlapping mutating routes must be emitted as negative href_matches: {buf}"
        );
    }

    #[test]
    fn renders_csp_nonced_speculation_rules_and_optional_view_transition() {
        let config = MpaNavigationConfig {
            action: SpeculationAction::Prerender,
            eagerness: SpeculationEagerness::Moderate,
            view_transitions: true,
            exclude_patterns: vec!["/api/*".into()],
        };
        let html =
            render_mpa_head_tags(&["/".into(), "/docs/*".into()], &config, Some("nonce-123"));
        assert!(html.contains(r#"<script type="speculationrules" nonce="nonce-123">"#));
        assert!(html.contains(r#""prerender""#));
        assert!(html.contains(r#""href_matches":["/","/docs/*"]"#));
        assert!(html.contains(r#""not":{"href_matches":["/api/*"]}"#));
        assert!(html.contains(r#""eagerness":"moderate""#));
        assert!(
            html.contains(r#"<style nonce="nonce-123">@view-transition{navigation:auto}</style>"#)
        );

        // Ensure JSON payload inside <script type="speculationrules"> parses cleanly.
        let (_, tail) = html.split_once(">").unwrap_or(("", ""));
        let (json_str, _) = tail.split_once("</script>").unwrap_or(("", ""));
        let parsed: serde_json::Value = serde_json::from_str(json_str).unwrap_or_default();
        assert_eq!(parsed["prerender"][0]["eagerness"], "moderate");
    }
}
