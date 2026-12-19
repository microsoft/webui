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
        let mut codegen = Self::from_protobuf_bytes(&bytes)?;
        codegen.source_path = Some(path.to_path_buf());
        Ok(codegen)
    }

    /// Decode a compiled `protocol.bin` byte slice.
    pub fn from_protobuf_bytes(bytes: &[u8]) -> Result<Self> {
        let protocol = WebUIProtocol::from_protobuf(bytes)?;
        Ok(Self {
            protocol,
            protocol_bytes: Some(bytes.to_vec()),
            source_path: None,
            plugin: CodegenPlugin::WebUI,
            runtime_crate: "::webui_handler".to_owned(),
            streaming: None,
            rerun_if_changed: true,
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

    /// Generate the complete Rust source module as a `String`.
    pub fn generate_string(&self) -> Result<String> {
        validate_runtime_crate(&self.runtime_crate)?;
        let analyzed = analyze::analyze_protocol(&self.protocol, self.plugin)?;
        let include_streaming = self.streaming.unwrap_or(analyzed.has_boundaries);
        let embedded_bytes = if include_streaming {
            match &self.protocol_bytes {
                Some(bytes) => Some(bytes.clone()),
                None => Some(self.protocol.to_protobuf_deterministic()?),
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
    fn generates_from_protocol_and_protobuf_bytes(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let proto = minimal_protocol();
        let bytes = proto.to_protobuf()?;

        let from_mem = Codegen::from_protocol(proto)
            .with_plugin(CodegenPlugin::None)
            .with_runtime_crate("::webui")
            .with_streaming(false)
            .generate_string()?;
        let from_bytes = Codegen::from_protobuf_bytes(&bytes)?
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
        let bytes = minimal_protocol().to_protobuf()?;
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
            Codegen::from_protobuf_bytes(&[0xff, 0xff, 0xff]),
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
        // Embedded protobuf blobs must use compact byte-string literals (`b"..."`),
        // not per-byte decimal array expressions (`&[...]`).
        assert!(first.contains("static STREAMING_PROTOCOL_BYTES: &[u8] = b\""));
        assert!(first.contains("static HYDRATION_READS_BYTES: &[u8] = b\""));
        // Interaction matcher tags must be emitted in sorted order.
        assert!(first.contains("\"x-alpha\" | \"x-mid\" | \"x-zeta\""));
        // `<for>` loops emit runtime capacity reservation based on `__arr.len()`.
        assert!(first.contains("out.reserve(__arr.len().saturating_mul("));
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
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::Attribute(
                            webui_protocol::WebUIFragmentAttribute {
                                name: "href".to_owned(),
                                template: "attr-1".to_owned(),
                                ..webui_protocol::WebUIFragmentAttribute::default()
                            },
                        )),
                    },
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
                            webui_protocol::WebUIFragmentAttribute {
                                name: "label".to_owned(),
                                value: "item.label".to_owned(),
                                attr_start: true,
                                ..webui_protocol::WebUIFragmentAttribute::default()
                            },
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
}
