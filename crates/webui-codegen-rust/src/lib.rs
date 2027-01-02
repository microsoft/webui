// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time AOT Rust SSR code generator for WebUI (`protocol.bin` → generated Rust).
//!
//! Invoke [`Codegen`] from a Rust host's `build.rs` to compile a `protocol.bin`
//! artifact into specialized, monomorphic Rust render functions written to
//! `OUT_DIR` and included via `include!(concat!(env!("OUT_DIR"), "/webui_aot.rs"))`.
//!
//! The generated module operates directly on any [`webui_handler::StateSource`]
//! (`#[derive(WebUIState)]`, `JsonTape`, or `serde_json::Value`), eliminates
//! runtime IR traversal and scope-map allocations, and preserves byte-for-byte
//! output parity with runtime `webui-handler`.

mod analyze;
mod emit;
mod emit_body;
mod emit_bootstrap;
mod emit_expr;
mod emit_lazy;
mod emit_typed;

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;
use webui_protocol::WebUIProtocol;

/// Hydration plugin baked into the generated Rust render functions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CodegenPlugin {
    /// Plain SSR HTML with no client hydration markers or `#webui-data` script.
    None,
    /// WebUI hydration markers (`<!--wr-->`, `<!--wi-->`, `<!--wc-->`, `<!--wN-->`)
    /// and pre-baked `#webui-data` bootstrap metadata.
    #[default]
    WebUI,
}

/// Errors produced during build-time AOT Rust code generation.
#[derive(Debug, Error)]
pub enum CodegenError {
    /// Failed to read a protocol file or write generated Rust source.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Failed to decode or validate the binary `WebUIProtocol`.
    #[error("protocol error: {0}")]
    Protocol(#[from] webui_protocol::ProtocolError),

    /// Protocol style closures or template metadata failed validation.
    #[error("handler validation error: {0}")]
    Handler(#[from] webui_handler::HandlerError),

    /// Caller supplied an invalid codegen option or missing `OUT_DIR`.
    #[error("invalid codegen configuration: {0}")]
    InvalidConfig(String),

    /// Protocol uses a directive feature not supported by AOT codegen.
    #[error("unsupported AOT codegen feature: {feature} in fragment `{fragment}` (help: {help})")]
    UnsupportedFeature {
        /// Human-readable feature name.
        feature: &'static str,
        /// Fragment ID where the feature was encountered.
        fragment: String,
        /// Actionable guidance for the caller.
        help: &'static str,
    },
}

/// Result alias for AOT Rust codegen operations.
pub type Result<T> = std::result::Result<T, CodegenError>;

/// Builder that compiles a [`WebUIProtocol`] into monomorphic Rust SSR code.
///
/// Typical usage in `build.rs`:
///
/// ```rust,no_run
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     webui_codegen_rust::Codegen::from_protocol_file("dist/protocol.bin")?
///         .with_runtime_crate("::webui")
///         .generate_to_out_dir("webui_aot.rs")?;
///     Ok(())
/// }
/// ```
pub struct Codegen {
    protocol: WebUIProtocol,
    protocol_bytes: Option<Vec<u8>>,
    source_path: Option<PathBuf>,
    plugin: CodegenPlugin,
    runtime_crate: String,
    streaming: Option<bool>,
    rerun_if_changed: bool,
    default_state_type: Option<String>,
    typed_entries: Vec<emit_typed::TypedEntrySpec>,
}

impl Codegen {
    /// Load and decode a compiled `protocol.bin` file from disk.
    ///
    /// Automatically records `path` so [`Self::generate_to_out_dir`] and
    /// [`Self::generate_to_file`] emit `cargo:rerun-if-changed=<path>` unless
    /// disabled via [`Self::emit_rerun_if_changed`].
    pub fn from_protocol_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bytes = fs::read(path)?;
        let mut codegen = Self::from_bytes(&bytes)?;
        codegen.source_path = Some(path.to_path_buf());
        Ok(codegen)
    }

    /// Decode a compiled `protocol.bin` byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let protocol = WebUIProtocol::from_bytes(bytes)?;
        Ok(Self {
            protocol,
            protocol_bytes: Some(bytes.to_vec()),
            source_path: None,
            plugin: CodegenPlugin::WebUI,
            runtime_crate: "::webui_handler".to_owned(),
            streaming: None,
            rerun_if_changed: true,
            default_state_type: None,
            typed_entries: Vec::new(),
        })
    }

    /// Create a code generator from an in-memory [`WebUIProtocol`].
    #[must_use]
    pub fn from_protocol(protocol: WebUIProtocol) -> Self {
        Self {
            protocol,
            protocol_bytes: None,
            source_path: None,
            plugin: CodegenPlugin::WebUI,
            runtime_crate: "::webui_handler".to_owned(),
            streaming: None,
            rerun_if_changed: true,
            default_state_type: None,
            typed_entries: Vec::new(),
        }
    }

    /// Select whether to bake WebUI hydration markers and `#webui-data` into
    /// the generated renderers (defaults to [`CodegenPlugin::WebUI`]).
    #[must_use]
    pub fn with_plugin(mut self, plugin: CodegenPlugin) -> Self {
        self.plugin = plugin;
        self
    }

    /// Set the Rust crate path exposing WebUI runtime helpers (default `"::webui_handler"`).
    ///
    /// Pass `"::webui"` when the consuming crate depends on `microsoft-webui`
    /// rather than `microsoft-webui-handler` directly.
    #[must_use]
    pub fn with_runtime_crate(mut self, crate_path: impl Into<String>) -> Self {
        self.runtime_crate = crate_path.into();
        self
    }

    /// Explicitly enable or disable generated `render_streaming` / `stream_response`
    /// entrypoints. When omitted, streaming entrypoints are emitted automatically
    /// whenever the protocol contains `<boundary>` declarations.
    #[must_use]
    pub fn with_streaming(mut self, enabled: bool) -> Self {
        self.streaming = Some(enabled);
        self
    }

    /// Control whether `cargo:rerun-if-changed=<protocol_path>` is printed when
    /// generating from a file path (defaults to `true`).
    #[must_use]
    pub fn emit_rerun_if_changed(mut self, enabled: bool) -> Self {
        self.rerun_if_changed = enabled;
        self
    }

    /// Bind all top-level document entry points in this protocol to a concrete
    /// `#[derive(WebUIState)]` Rust struct type so the default `render*()` API
    /// compiles directly against concrete struct fields with zero `StateRef` /
    /// vtable overhead (while continuing to accept `JsonTape` and `serde_json::Value`
    /// through the same `render*()` functions).
    #[must_use]
    pub fn with_state_type(mut self, rust_type: impl Into<String>) -> Self {
        self.default_state_type = Some(rust_type.into());
        self
    }

    /// Bind a specific `entry_id` to a concrete `#[derive(WebUIState)]` Rust
    /// struct type so the default `render*()` API dispatches directly to a
    /// zero-vtable monomorphic renderer for that entry (useful when different
    /// entries in a multi-page protocol use different state structs).
    #[must_use]
    pub fn with_typed_entry(
        mut self,
        entry_id: impl Into<String>,
        rust_type: impl Into<String>,
    ) -> Self {
        self.typed_entries.push(emit_typed::TypedEntrySpec {
            entry_id: entry_id.into(),
            rust_type: rust_type.into(),
        });
        self
    }

    /// Generate the complete Rust source module as a `String`.
    pub fn generate_string(&self) -> Result<String> {
        validate_runtime_crate(&self.runtime_crate)?;
        let analyzed = analyze::analyze_protocol(&self.protocol, self.plugin)?;
        let mut resolved_typed_entries: Vec<emit_typed::TypedEntrySpec> =
            Vec::with_capacity(self.typed_entries.len() + analyzed.root_entries.len());
        let mut seen_typed_entries =
            std::collections::HashSet::with_capacity(self.typed_entries.len());
        for spec in &self.typed_entries {
            validate_rust_type_path(&spec.rust_type)?;
            if !seen_typed_entries.insert(spec.entry_id.clone()) {
                return Err(CodegenError::InvalidConfig(format!(
                    "duplicate typed entry `{}`; each entry_id may be configured at most once",
                    spec.entry_id
                )));
            }
            if !analyzed.fragment_slots.contains_key(&spec.entry_id) {
                return Err(CodegenError::InvalidConfig(format!(
                    "unknown typed entry `{}`; entry_id is not a fragment in this protocol",
                    spec.entry_id
                )));
            }
            resolved_typed_entries.push(spec.clone());
        }
        if let Some(default_ty) = &self.default_state_type {
            validate_rust_type_path(default_ty)?;
            if analyzed.root_entries.is_empty() && resolved_typed_entries.is_empty() {
                return Err(CodegenError::InvalidConfig(
                    "protocol has no top-level document entry fragments for `with_state_type`; bind specific fragments with `with_typed_entry(entry_id, rust_type)`".to_owned(),
                ));
            }
            for entry_id in &analyzed.root_entries {
                if seen_typed_entries.insert(entry_id.clone()) {
                    resolved_typed_entries.push(emit_typed::TypedEntrySpec {
                        entry_id: entry_id.clone(),
                        rust_type: default_ty.clone(),
                    });
                }
            }
        }
        let include_streaming = self.streaming.unwrap_or(analyzed.has_boundaries);
        let embedded_bytes = if include_streaming {
            match &self.protocol_bytes {
                Some(bytes) => Some(bytes.clone()),
                None => Some(self.protocol.to_bytes()?),
            }
        } else {
            None
        };
        Ok(emit::emit_module(
            &self.protocol,
            &analyzed,
            &emit::EmitConfig {
                plugin: self.plugin,
                runtime_crate: &self.runtime_crate,
                streaming_protocol_bytes: embedded_bytes.as_deref(),
                typed_entries: &resolved_typed_entries,
            },
        ))
    }

    /// Generate Rust code and write it to `output_path`.
    ///
    /// Skips rewriting when the destination already contains identical bytes so
    /// Cargo's mtime-based incremental rebuild check avoids unnecessary recompiles.
    pub fn generate_to_file(&self, output_path: impl AsRef<Path>) -> Result<()> {
        let output_path = output_path.as_ref();
        let source = self.generate_string()?;
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let unchanged = fs::read_to_string(output_path)
            .ok()
            .is_some_and(|existing| existing == source);
        if !unchanged {
            fs::write(output_path, source)?;
        }
        if self.rerun_if_changed {
            if let Some(source_path) = &self.source_path {
                println!("cargo:rerun-if-changed={}", source_path.display());
            }
        }
        Ok(())
    }

    /// Generate Rust code and write it to `$OUT_DIR/<file_name>`.
    pub fn generate_to_out_dir(&self, file_name: &str) -> Result<PathBuf> {
        if file_name.is_empty() || file_name.contains(['/', '\\']) {
            return Err(CodegenError::InvalidConfig(format!(
                "output file name `{file_name}` must be a plain file name without path separators"
            )));
        }
        let out_dir = std::env::var_os("OUT_DIR").ok_or_else(|| {
            CodegenError::InvalidConfig(
                "OUT_DIR is not set; call `generate_to_out_dir` from build.rs or use `generate_to_file`"
                    .to_owned(),
            )
        })?;
        let output_path = PathBuf::from(out_dir).join(file_name);
        self.generate_to_file(&output_path)?;
        Ok(output_path)
    }
}

/// Convenience helper for `build.rs`: compile `protocol_path` with [`CodegenPlugin::WebUI`]
/// and write the generated Rust module to `$OUT_DIR/<out_file_name>`.
pub fn compile_protocol_file(
    protocol_path: impl AsRef<Path>,
    out_file_name: &str,
) -> Result<PathBuf> {
    Codegen::from_protocol_file(protocol_path)?.generate_to_out_dir(out_file_name)
}

fn validate_runtime_crate(path: &str) -> Result<()> {
    if path.is_empty()
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
    {
        return Err(CodegenError::InvalidConfig(format!(
            "invalid runtime crate path `{path}`; expected a Rust module path such as `::webui` or `::webui_handler`"
        )));
    }
    Ok(())
}

fn validate_rust_type_path(ty: &str) -> Result<()> {
    let trimmed = ty.strip_prefix("::").unwrap_or(ty);
    let valid = !trimmed.is_empty()
        && trimmed.split("::").all(|seg| {
            let mut bytes = seg.bytes();
            let Some(first) = bytes.next() else {
                return false;
            };
            (first.is_ascii_alphabetic() || first == b'_')
                && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    if !valid {
        return Err(CodegenError::InvalidConfig(format!(
            "invalid typed state Rust type `{ty}`; expected a concrete Rust type path without generic parameters such as `crate::PageState`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;
    use webui_protocol::{
        ComparisonOperator, ConditionExpr, FragmentList, LogicalOperator, WebUIFragment,
    };

    fn minimal_protocol() -> WebUIProtocol {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h1>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</h1>"),
                ],
                contains_boundary: false,
            },
        );
        WebUIProtocol::new(fragments)
    }

    #[test]
    fn generates_from_protocol_and_wup2_bytes(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let proto = minimal_protocol();
        let bytes = proto.to_bytes()?;

        let from_mem = Codegen::from_protocol(proto)
            .with_plugin(CodegenPlugin::None)
            .with_runtime_crate("::webui")
            .with_streaming(false)
            .generate_string()?;
        let from_bytes = Codegen::from_bytes(&bytes)?
            .with_plugin(CodegenPlugin::None)
            .with_runtime_crate("::webui")
            .with_streaming(false)
            .generate_string()?;

        assert_eq!(from_mem, from_bytes);
        assert!(from_mem.contains("use ::webui::aot_runtime as aot;"));
        assert!(from_mem.contains("pub fn render_to_bytes"));
        assert!(!from_mem.contains("STREAMING_PROTOCOL_BYTES"));
        Ok(())
    }

    #[test]
    fn writes_to_file_and_skips_unchanged_rewrite(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let proto_path = dir.path().join("protocol.bin");
        let out_path = dir.path().join("nested").join("webui_aot.rs");
        let bytes = minimal_protocol().to_bytes()?;
        fs::write(&proto_path, bytes)?;

        let codegen = Codegen::from_protocol_file(&proto_path)?.emit_rerun_if_changed(false);
        codegen.generate_to_file(&out_path)?;
        let first = fs::read_to_string(&out_path)?;
        assert!(first.contains("pub fn render_to_string"));

        codegen.generate_to_file(&out_path)?;
        let second = fs::read_to_string(&out_path)?;
        assert_eq!(first, second);
        Ok(())
    }

    #[test]
    fn rejects_invalid_config_inputs() {
        let proto = minimal_protocol();
        assert!(matches!(
            Codegen::from_protocol(proto.clone())
                .with_runtime_crate("bad crate; drop()")
                .generate_string(),
            Err(CodegenError::InvalidConfig(_))
        ));
        assert!(matches!(
            Codegen::from_protocol(proto.clone()).generate_to_out_dir("../escape.rs"),
            Err(CodegenError::InvalidConfig(_))
        ));
        assert!(matches!(
            Codegen::from_protocol(proto).generate_to_out_dir(""),
            Err(CodegenError::InvalidConfig(_))
        ));
        assert!(matches!(
            Codegen::from_bytes(&[0xff, 0xff, 0xff]),
            Err(CodegenError::Protocol(_))
        ));
    }

    #[test]
    fn compiles_expression_edge_cases_without_recursion(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut fragments = HashMap::new();
        let neg_pred = ConditionExpr::negated(ConditionExpr::predicate(
            "missing",
            ComparisonOperator::Equal,
            "1",
        ));
        let mixed = ConditionExpr::compound(
            ConditionExpr::compound(
                ConditionExpr::identifier("a"),
                LogicalOperator::And,
                ConditionExpr::identifier("b"),
            ),
            LogicalOperator::Or,
            ConditionExpr::identifier("c"),
        );
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(neg_pred, "b1"),
                    WebUIFragment::if_cond(mixed, "b2"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "b1".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("one")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "b2".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("two")],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments))
            .with_streaming(true)
            .generate_string()?;
        assert!(generated.contains("Mixed logical operators"));
        assert!(generated.contains("pub fn render_streaming"));
        Ok(())
    }

    #[test]
    fn rejects_virtualized_for_repeats_with_actionable_error() {
        let mut fragments = HashMap::new();
        let mut for_frag = WebUIFragment::for_loop("item", "items", "row");
        if let Some(webui_protocol::web_ui_fragment::Fragment::ForLoop(ref mut fl)) =
            for_frag.fragment
        {
            fl.virtual_config = Some(Box::new(webui_protocol::VirtualRepeatConfig {
                row_size: 40.0,
                ..webui_protocol::VirtualRepeatConfig::default()
            }));
        }
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![for_frag],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "row".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>row</div>")],
                contains_boundary: false,
            },
        );
        let err = Codegen::from_protocol(WebUIProtocol::new(fragments)).generate_string();
        assert!(
            matches!(
                err,
                Err(CodegenError::UnsupportedFeature {
                    feature: "virtualized <for> repeats",
                    ref fragment,
                    ..
                }) if fragment == "index.html"
            ),
            "expected UnsupportedFeature for virtualized <for>, got {err:?}"
        );
    }

    #[test]
    fn generates_deterministic_output_with_byte_string_literals() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::for_loop("a", "listA", "shared-a"),
                    WebUIFragment::for_loop("a", "listA2", "shared-a"),
                    WebUIFragment::for_loop("b", "listB", "shared-b"),
                    WebUIFragment::for_loop("b", "listB2", "shared-b"),
                    WebUIFragment::route("/x", "x-zeta"),
                    WebUIFragment::route("/y", "x-alpha"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "shared-a".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>a</span>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "shared-b".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>b</span>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-zeta".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>z</div>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-alpha".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>a</div>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        for tag in ["x-zeta", "x-alpha", "x-mid"] {
            protocol.components.insert(
                tag.to_owned(),
                webui_protocol::ComponentData {
                    work_policy: webui_protocol::ComponentWorkPolicy::Interaction as i32,
                    ..webui_protocol::ComponentData::default()
                },
            );
            protocol.hydration_reads.insert(
                tag.to_owned(),
                webui_protocol::HydrationReadPlan {
                    nodes: vec![webui_protocol::HydrationReadNode {
                        reads_event: true,
                        ..webui_protocol::HydrationReadNode::default()
                    }],
                    roots: vec![webui_protocol::HydrationReadRoot {
                        key: "k".to_owned(),
                        node: 0,
                        reaches_event: true,
                    }],
                    has_lazy_edges: false,
                },
            );
        }

        let first = Codegen::from_protocol(protocol.clone())
            .with_streaming(true)
            .generate_string()?;
        let second = Codegen::from_protocol(protocol)
            .with_streaming(true)
            .generate_string()?;

        assert_eq!(first, second);
        // Embedded protocol blobs must use compact byte-string literals (`b"..."`),
        // not per-byte decimal array expressions (`&[...]`).
        assert!(first.contains("static STREAMING_PROTOCOL_BYTES: &[u8] = b\""));
        assert!(first.contains("static HYDRATION_READS_BYTES: &[u8] = b\""));
        // Interaction matcher tags must be emitted in sorted order.
        assert!(first.contains("\"x-alpha\" | \"x-mid\" | \"x-zeta\""));
        // `<for>` loops emit runtime capacity reservation based on `__arr.len()`.
        assert!(first.contains("out.reserve(__arr.len().saturating_mul("));
        // Nested route metadata walkers preserve parent base on zero-consumption children (`/`).
        assert!(
            first.contains("if __cm.consumed_segments > 0 { __cbase = __cm.consumed_segments; }"),
            "generated Rust metadata walkers must preserve __cbase when consumed_segments == 0"
        );
        // Sibling route selection compares node index rather than component ID.
        assert!(
            first.contains("if __midx == 0 {"),
            "generated Rust route body must select sibling by index"
        );
        assert!(
            !first.contains("ROUTE_GROUP_0[__midx].component =="),
            "generated Rust route body must not compare component IDs"
        );
        Ok(())
    }

    #[test]
    fn streams_template_attributes_directly_without_attr_scratch() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<a"),
                    WebUIFragment::attribute_template("href", "attr-1"),
                    WebUIFragment::raw(">link</a>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-1".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("/tasks/"),
                    WebUIFragment::signal("id", false),
                ],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments))
            .with_plugin(CodegenPlugin::None)
            .generate_string()?;
        assert!(!generated.contains("attr_scratch"));
        assert!(generated.contains("href=\\\"&#x2F;tasks&#x2F;"));
        assert!(generated.contains("aot::write_signal_escaped(out, __v)"));
        Ok(())
    }

    #[test]
    fn inlines_single_callsite_component_and_hoists_loop_fallback() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "for-1")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "for-1".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<x-row"),
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::Attribute(
                            Box::new(webui_protocol::WebUIFragmentAttribute {
                                name: "label".to_owned(),
                                value: "item.label".to_owned(),
                                attr_start: true,
                                ..webui_protocol::WebUIFragmentAttribute::default()
                            }),
                        )),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("x-row"),
                    WebUIFragment::raw("</x-row>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-row".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("label", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments))
            .with_plugin(CodegenPlugin::None)
            .generate_string()?;
        // Single-callsite component is inlined directly in the entry loop without Props_N.
        assert!(generated.contains("let __root_fb_"));
        assert!(generated.contains("let mut __hints_"));
        assert!(generated.contains("aot::obj_field_hinted_with_fallback("));
        assert!(generated.contains("-> aot::AotResult<()>"));
        assert!(!generated.contains("let mut __props_"));
        Ok(())
    }

    #[test]
    fn prebakes_pure_literal_static_routes_without_second_walk() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::route("/", "x-home"),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-home".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<main>home</main>")],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments))
            .with_plugin(CodegenPlugin::WebUI)
            .generate_string()?;
        assert!(generated.contains("fn canonical_static_route_path"));
        assert!(generated.contains("ctx.cached_chain"));
        assert!(generated.contains("aot::routes::split_path_inline"));
        assert!(!generated.contains("HashSet<(&str, String)>"));
        Ok(())
    }

    #[test]
    fn emits_default_typed_render_state_and_rejects_invalid_config() -> Result<()> {
        let proto = minimal_protocol();
        let generated = Codegen::from_protocol(proto.clone())
            .with_plugin(CodegenPlugin::None)
            .with_state_type("crate::PageState")
            .generate_string()?;
        assert!(generated.contains("pub trait RenderState"));
        assert!(generated.contains("impl RenderState for crate::PageState"));
        assert!(generated.contains("impl RenderState for aot::JsonValue"));
        assert!(generated.contains("impl RenderState for aot::JsonTape<'_>"));
        assert!(generated.contains("pub fn render<S: RenderState + ?Sized,"));
        assert!(generated.contains("pub fn render_to_bytes<S: RenderState + ?Sized>"));
        assert!(!generated.contains("pub fn render_typed"));
        assert!(generated.contains("aot::typed::FieldProbe::<_, "));
        assert!(generated.contains("webui_typed_field(\"title\")"));

        // Domain struct named `crate::Value` must NOT suppress `impl RenderState for aot::JsonValue`.
        let custom_value = Codegen::from_protocol(proto.clone())
            .with_plugin(CodegenPlugin::None)
            .with_state_type("crate::Value")
            .generate_string()?;
        assert!(custom_value.contains("impl RenderState for crate::Value"));
        assert!(custom_value.contains("impl RenderState for aot::JsonValue"));

        // Non-finite equality and ordered literals (e.g. `count == 1e309`, `count > 1e309`)
        // must both emit presence-guarded fallible error diagnostics.
        let mut nf_frags = HashMap::new();
        nf_frags.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate("count", ComparisonOperator::Equal, "1e309"),
                        "branch-1",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate("count", ComparisonOperator::GreaterThan, "1e309"),
                        "branch-2",
                    ),
                ],
                contains_boundary: false,
            },
        );
        nf_frags.insert(
            "branch-1".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("ok")],
                contains_boundary: false,
            },
        );
        nf_frags.insert(
            "branch-2".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("gt")],
                contains_boundary: false,
            },
        );
        let nf_gen = Codegen::from_protocol(WebUIProtocol::new(nf_frags))
            .with_plugin(CodegenPlugin::None)
            .with_state_type("crate::CountState")
            .generate_string()?;
        let typed_fn_start = nf_gen
            .find("fn render_typed_entry_")
            .expect("missing render_typed_entry");
        let typed_fn = &nf_gen[typed_fn_start..];
        assert_eq!(
            typed_fn
                .matches("Type error: Cannot convert 1e309 to JSON number")
                .count(),
            2
        );
        assert_eq!(
            typed_fn
                .matches("aot::typed::TypedPresence::is_typed_present(&__tl)")
                .count(),
            2
        );

        // Multi-call large raw component and deep fan-out must respect per-function
        // inline byte/op budgets rather than expanding exponentially.
        let mut big_frags = HashMap::new();
        big_frags.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: (0..32)
                    .map(|_| WebUIFragment::component("x-leaf"))
                    .collect(),
                contains_boundary: false,
            },
        );
        big_frags.insert(
            "x-leaf".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(&"a".repeat(3500))],
                contains_boundary: false,
            },
        );
        let big_gen = Codegen::from_protocol(WebUIProtocol::new(big_frags))
            .with_plugin(CodegenPlugin::None)
            .generate_string()?;
        assert!(big_gen.contains("render_comp_"));
        assert!(big_gen.len() < 128 * 1024);

        // Reject invalid syntax / generic parameters / unknown entry / duplicate entry.
        assert!(matches!(
            Codegen::from_protocol(proto.clone())
                .with_state_type("crate::Bad; drop()")
                .generate_string(),
            Err(CodegenError::InvalidConfig(_))
        ));
        assert!(matches!(
            Codegen::from_protocol(proto.clone())
                .with_typed_entry("index.html", "crate::Generic<'a, T>")
                .generate_string(),
            Err(CodegenError::InvalidConfig(_))
        ));
        assert!(matches!(
            Codegen::from_protocol(proto.clone())
                .with_typed_entry("missing.html", "crate::PageState")
                .generate_string(),
            Err(CodegenError::InvalidConfig(_))
        ));
        assert!(matches!(
            Codegen::from_protocol(proto)
                .with_typed_entry("index.html", "crate::PageState")
                .with_typed_entry("index.html", "crate::OtherState")
                .generate_string(),
            Err(CodegenError::InvalidConfig(_))
        ));
        Ok(())
    }

    #[test]
    fn excludes_mutually_recursive_components_from_inlining() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::component("x-a")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-a".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<a>"), WebUIFragment::component("x-b")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-b".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<b>"), WebUIFragment::component("x-a")],
                contains_boundary: false,
            },
        );
        let proto = WebUIProtocol::new(fragments);
        let analyzed = analyze::analyze_protocol(&proto, CodegenPlugin::WebUI)?;
        assert!(!analyzed.inline_component_costs.contains_key("x-a"));
        assert!(!analyzed.inline_component_costs.contains_key("x-b"));
        Ok(())
    }

    #[test]
    fn emits_3_segment_loop_fallback_with_or_else() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "loop-1")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "loop-1".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("item.user.last", false)],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments))
            .with_plugin(CodegenPlugin::None)
            .generate_string()?;
        // 3-segment dotted path must chain `.or_else(|| ...)` on root fallback,
        // NOT stop fallback at the 2nd segment (`obj_field_with_fallback`).
        assert!(generated.contains(".or_else(|| "));
        assert!(generated.contains("aot::field("));
        Ok(())
    }

    #[test]
    fn typed_entry_handles_routes_lazy_and_recursive_named_fragments_without_oom() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::route("/", "x-home"),
                    WebUIFragment::lazy_if(ConditionExpr::identifier("showLazy"), "lazy-1"),
                    WebUIFragment::for_loop("node", "nodes", "rec-loop"),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-home".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<main>home</main>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "lazy-1".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<section>lazy</section>")],
                contains_boundary: false,
            },
        );
        // Self-recursive named `<for>` fragment must delegate to `render_frag_*`
        // rather than infinitely expanding during typed codegen.
        fragments.insert(
            "rec-loop".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("node.name", false),
                    WebUIFragment::for_loop("node", "node.children", "rec-loop"),
                ],
                contains_boundary: false,
            },
        );

        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments))
            .with_plugin(CodegenPlugin::WebUI)
            .with_typed_entry("index.html", "crate::TreePageState")
            .generate_string()?;
        assert!(generated.contains("ctx.active_lazy_bits["));
        assert!(generated.contains("ROUTE_GROUP_0"));
        assert!(generated.contains("render_sub_"));
        assert!(!generated.contains("render_frag_"));
        Ok(())
    }

    #[test]
    fn lazy_outlet_codegen_preserves_base_on_zero_consumption() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(
                    webui_protocol::WebUiFragmentRoute {
                        path: "/p".to_owned(),
                        fragment_id: "parent-shell".to_owned(),
                        children: vec![webui_protocol::WebUiFragmentRoute {
                            path: "/".to_owned(),
                            fragment_id: "root-shell".to_owned(),
                            children: vec![webui_protocol::WebUiFragmentRoute {
                                path: "leaf".to_owned(),
                                fragment_id: "leaf-page".to_owned(),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-shell".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::Outlet(
                        webui_protocol::WebUiFragmentOutlet::default(),
                    )),
                }],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "root-shell".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::Outlet(
                        webui_protocol::WebUiFragmentOutlet::default(),
                    )),
                }],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "leaf-page".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::lazy_if(
                    ConditionExpr::identifier("showLazy"),
                    "leaf-page::lazy:@0",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "leaf-page::lazy:@0".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>lazy</p>")],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments)).generate_string()?;
        assert!(
            generated.contains(
                "if __rm.consumed_segments > 0 { ctx.route_base_segs = __rm.consumed_segments; }"
            ),
            "select_lazy_outlet must preserve route_base_segs on zero-consumption children"
        );
        assert!(
            generated.contains("ctx.route_base_segs = __saved_base;"),
            "select_lazy_outlet must restore route_base_segs"
        );
        Ok(())
    }

    #[test]
    fn no_i18n_emits_zero_message_helpers() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h1>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</h1>"),
                ],
                contains_boundary: false,
            },
        );
        let generated = Codegen::from_protocol(WebUIProtocol::new(fragments)).generate_string()?;
        assert!(!generated.contains("PreparedLocalePack"));
        assert!(!generated.contains("locale_pack"));
        Ok(())
    }

    #[test]
    fn i18n_messages_emit_static_cache_scoped_paths_attrs_typed_lazy_and_streaming() -> Result<()> {
        use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue};
        use webui_protocol::web_ui_fragment::Fragment;

        let msg_frag = |key: &str, slot: u32, args: Vec<MessageArg>| WebUIFragment {
            fragment: Some(Fragment::Message(Box::new(MessageUse {
                key: key.to_owned(),
                args,
                slot,
            }))),
        };

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<main"),
                    WebUIFragment::attribute_template("title", "attr-title"),
                    WebUIFragment::raw("><h1>"),
                    msg_frag("app.title", 0, vec![]),
                    WebUIFragment::raw("</h1><p>"),
                    msg_frag(
                        "app.literal",
                        1,
                        vec![MessageArg {
                            name: String::new(),
                            value: MessageValue::Text("v1".to_owned()),
                        }],
                    ),
                    WebUIFragment::raw("</p>"),
                    WebUIFragment::for_loop("item", "items", "for-rows"),
                    WebUIFragment::raw("<x-lazy-host"),
                    WebUIFragment {
                        fragment: Some(Fragment::Attribute(Box::new(
                            webui_protocol::WebUIFragmentAttribute {
                                name: "label".to_owned(),
                                template: "attr-lazy-label".to_owned(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("x-lazy-host"),
                    WebUIFragment::raw("</x-lazy-host>"),
                    WebUIFragment {
                        fragment: Some(Fragment::Boundary(Box::new(
                            webui_protocol::WebUIFragmentBoundary {
                                declaration_id: 1,
                                owner_fragment_id: "index.html".to_owned(),
                                name: "b1".to_owned(),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::component("x-stream-card"),
                    WebUIFragment {
                        fragment: Some(Fragment::BoundaryEnd(1)),
                    },
                    WebUIFragment::raw("</main>"),
                ],
                contains_boundary: true,
            },
        );
        fragments.insert(
            "attr-title".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Page: "),
                    msg_frag("app.title", 0, vec![]),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "for-rows".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<button"),
                    WebUIFragment::attribute_template("aria-label", "attr-row-aria"),
                    WebUIFragment::raw(">"),
                    msg_frag("actions.remove", 2, vec![]),
                    WebUIFragment::raw("</button><span>"),
                    msg_frag(
                        "results.summary",
                        3,
                        vec![
                            MessageArg {
                                name: "count".to_owned(),
                                value: MessageValue::Path("item.count".to_owned()),
                            },
                            MessageArg {
                                name: "kind".to_owned(),
                                value: MessageValue::Text("files".to_owned()),
                            },
                            MessageArg {
                                name: "name".to_owned(),
                                value: MessageValue::Path("item.name".to_owned()),
                            },
                        ],
                    ),
                    WebUIFragment::raw("</span><x-author"),
                    WebUIFragment {
                        fragment: Some(Fragment::Attribute(Box::new(
                            webui_protocol::WebUIFragmentAttribute {
                                name: "author".to_owned(),
                                value: "item.author".to_owned(),
                                complex: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("x-author"),
                    WebUIFragment::raw("</x-author>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-row-aria".to_owned(),
            FragmentList {
                fragments: vec![msg_frag(
                    "downloads.remove",
                    4,
                    vec![MessageArg {
                        name: String::new(),
                        value: MessageValue::Path("item.name".to_owned()),
                    }],
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-author".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<em>"),
                    msg_frag(
                        "author.by",
                        5,
                        vec![MessageArg {
                            name: "who".to_owned(),
                            value: MessageValue::Path("author.name".to_owned()),
                        }],
                    ),
                    WebUIFragment::raw("</em>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-lazy-label".to_owned(),
            FragmentList {
                fragments: vec![msg_frag(
                    "lazy.label",
                    6,
                    vec![MessageArg {
                        name: String::new(),
                        value: MessageValue::Path("hostName".to_owned()),
                    }],
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-lazy-host".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::lazy_if(
                    ConditionExpr::identifier("label"),
                    "x-lazy-host::lazy:@0",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-lazy-host::lazy:@0".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    msg_frag("lazy.body", 7, vec![]),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "x-stream-card".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    msg_frag("stream.label", 8, vec![]),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.build_id = "test-i18n-build-id".to_owned();
        let bytes = protocol.to_bytes()?;
        let generated = Codegen::from_bytes(&bytes)?
            .with_runtime_crate("::webui")
            .with_state_type("crate::MyI18nState")
            .generate_string()?;

        assert!(generated.contains("use ::webui::aot_runtime as aot;"));
        assert!(generated.contains("locale_pack: &'state aot::PreparedLocalePack,"));
        assert!(generated.contains("pub fn prepare_locale_pack(json: &str)"));
        assert!(generated.contains("ctx.locale_pack.write_escaped(0u32, &[], out)?;"));
        assert!(generated.contains("ctx.locale_pack.write_escaped(3u32, &["));
        assert!(
            generated.contains(", None, "),
            "constant arg slots must pass None to preserve original sorted arg indices"
        );
        assert!(
            generated.contains("p_author: aot::PropValue<'props>"),
            "component prop read exclusively via Fragment::Message must be retained"
        );
        assert!(
            generated.contains("aot::typed::ValueProbe(")
                && generated.contains(".webui_with_state_ref(|__ma_"),
            "typed entry renderer must lower Fragment::Message path operands via webui_with_state_ref"
        );
        assert!(
            generated.contains("select_lazy_entry_")
                && generated.contains("ctx.locale_pack.append_raw(6u32, &["),
            "lazy selection must format Fragment::Message inside component template attributes"
        );
        assert!(
            generated.contains("fn aot_streaming_comp_hook(")
                && generated.contains("aot::require_locale(call.locale_pack, BUILD_ID)"),
            "the AOT streaming hook must borrow the session's prepared locale"
        );
        assert!(
            !generated.contains("format_message") && !generated.contains("static_messages"),
            "must not emit old allocating format_message or static_messages Vec cache"
        );
        Ok(())
    }

    #[test]
    fn u64_predicate_literals_emit_exact_u64_equality_for_untyped_and_typed_renderers() -> Result<()>
    {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate(
                            "count",
                            ComparisonOperator::Equal,
                            "18446744073709551615",
                        ),
                        "body-eq",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate(
                            "count",
                            ComparisonOperator::LessThanOrEqual,
                            "18446744073709551615",
                        ),
                        "body-le",
                    ),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "body-eq".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("eq")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "body-le".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("le")],
                contains_boundary: false,
            },
        );

        let proto = WebUIProtocol::new(fragments);
        let untyped = Codegen::from_protocol(proto.clone()).generate_string()?;
        assert!(untyped.contains("aot::eq_u64(__l, 18446744073709551615_u64)"));
        assert!(untyped.contains("aot::cmp_ordered_f64(__l,"));

        let typed = Codegen::from_protocol(proto)
            .with_state_type("crate::CountState")
            .generate_string()?;
        assert!(typed.contains(".webui_eq_u64(18446744073709551615_u64)"));
        assert!(typed.contains(".webui_cmp_ordered_f64("));
        Ok(())
    }
}
