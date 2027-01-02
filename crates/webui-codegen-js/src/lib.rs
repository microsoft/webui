// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Ahead-of-time (AOT) JavaScript ESM SSR backend compiled from `WebUIProtocol`.
//!
//! Generates self-contained, zero-`eval`, zero-native-addon ES modules
//! (`render`, `renderToBytes`, `streamResponse`, `renderPartial`, and `tokens`)
//! directly from the compiled WUP2 artifact (`protocol.bin`). Localized modules
//! additionally export `prepareLocalePack` to prepare the server's immutable
//! message programs once. Generated renderers maintain
//! byte-for-byte parity with `webui-handler` for buffered rendering and partials, and full wire/hydration
//! parity for progressive streaming (where `stateRef`/`stateDelta` compression
//! gating uses a bounded decoded-value walk rather than native `JsonTape` raw
//! byte lengths or continuation-plan dirty filtering).

mod analyze;
pub mod client;
mod emit_metadata;
mod emit_render;
mod emit_streaming;
mod expr;
mod i18n;
mod js_str;
mod runtime;

pub use client::{
    emit_client, JsClientFile, JsClientOptions, JsClientOutput, AOT_ENTRY_MODULE_PATH,
    AOT_ROUTES_MODULE_PATH, DEFAULT_CLIENT_ENTRY, DEFAULT_CLIENT_RUNTIME_SPECIFIER,
};

use thiserror::Error;
use webui_protocol::WebUIProtocol;

use analyze::AnalyzedProtocol;

/// Handler plugin semantics compiled into the generated ESM SSR module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsSsrPlugin {
    /// Plain SSR without hydration markers or `#webui-data` bootstrap blocks.
    None,
    /// Native WebUI hydration markers (`<!--wr-->`, `<!--wi-->`, `<!--wc-->`,
    /// `<!--wN-->`), `#webui-data` bootstrap metadata, and progressive streaming
    /// checkpoints matching `WebUIHydrationPlugin`.
    #[default]
    WebUI,
}

/// Options controlling AOT JavaScript ESM SSR code generation.
#[derive(Debug, Clone)]
pub struct JsSsrOptions {
    /// Default entry fragment ID used when callers omit `options.entry`.
    pub default_entry: String,
    /// Handler plugin semantics to compile into the generated module.
    pub plugin: JsSsrPlugin,
}

impl Default for JsSsrOptions {
    fn default() -> Self {
        Self {
            default_entry: "index.html".to_owned(),
            plugin: JsSsrPlugin::WebUI,
        }
    }
}

/// Errors returned during AOT JavaScript SSR code generation.
#[derive(Debug, Error)]
pub enum CodegenError {
    /// The input WUP2 bytes could not be decoded as a valid `WebUIProtocol`.
    #[error("protocol error: {0}")]
    Protocol(#[from] webui_protocol::ProtocolError),

    /// The compiled protocol failed invariant or style-metadata validation.
    #[error("invalid protocol metadata: {0}")]
    InvalidProtocol(String),

    /// The requested plugin is not supported by the AOT JS backend.
    #[error("unsupported JS codegen plugin: {0}")]
    UnsupportedPlugin(String),

    /// The protocol uses a compiled feature not yet supported by the AOT JS backend.
    #[error("unsupported protocol feature for JS codegen: {0}")]
    UnsupportedFeature(String),

    /// A protocol payload could not be serialized into generated JavaScript.
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// An ESM SSR renderer and the matching declaration for its server graph.
#[derive(Debug)]
pub struct JsSsrModule {
    /// Self-contained JavaScript source (`*.ssr.mjs`).
    pub code: String,
    /// TypeScript declarations (`*.ssr.d.mts`) for exactly the emitted exports.
    pub declaration: String,
}

impl JsSsrModule {
    /// Generate a renderer and its types from the same analyzed protocol.
    ///
    /// # Errors
    ///
    /// Returns [`CodegenError`] for invalid or unsupported protocol features.
    #[must_use = "the generated module and its declaration must be written or evaluated"]
    pub fn from_protocol(
        protocol: &WebUIProtocol,
        options: &JsSsrOptions,
    ) -> Result<Self, CodegenError> {
        let analyzed = AnalyzedProtocol::build(protocol, options)?;
        Ok(Self {
            code: emit_code(&analyzed)?,
            declaration: emit_declaration(analyzed.flags.has_messages),
        })
    }

    /// Decode `protocol.bin` once and generate the renderer and its types.
    ///
    /// # Errors
    ///
    /// Returns [`CodegenError`] if decoding, validation or generation fails.
    #[must_use = "the generated module and its declaration must be written or evaluated"]
    pub fn from_bytes(bytes: &[u8], options: &JsSsrOptions) -> Result<Self, CodegenError> {
        Self::from_protocol(&WebUIProtocol::from_bytes(bytes)?, options)
    }
}

/// Compile an already-decoded [`WebUIProtocol`] IR into a self-contained ESM
/// SSR module (`*.ssr.mjs`). Use [`JsSsrModule::from_protocol`] to also emit types.
///
/// The emitted module has zero external imports, uses no `eval` or
/// `new Function()`, and runs identically on Node.js, Bun, Deno, and
/// Cloudflare Workers.
///
/// # Errors
///
/// Returns [`CodegenError`] if protocol style/template metadata is invalid
/// or uses a feature not yet supported by the AOT JS SSR backend.
#[must_use = "the generated ESM source must be written or evaluated"]
pub fn emit(protocol: &WebUIProtocol, options: &JsSsrOptions) -> Result<String, CodegenError> {
    emit_code(&AnalyzedProtocol::build(protocol, options)?)
}

fn emit_code(analyzed: &AnalyzedProtocol<'_>) -> Result<String, CodegenError> {
    // Estimate output size from fragment count and static payload bytes.
    let estimated_cap = 8192 + analyzed.estimated_source_bytes();
    let mut out = String::with_capacity(estimated_cap);

    out.push_str("// Generated by WebUI AOT JS SSR backend. Do not edit.\n");
    out.push_str(
        "// Zero-eval, zero-dependency ESM compatible with Node, Bun, Deno, and Workers.\n\n",
    );

    runtime::emit_runtime(&mut out, analyzed);
    emit_metadata::emit_metadata(&mut out, analyzed)?;
    let mut keys = expr::KeyPool::default();
    let mut render_buf = String::with_capacity(estimated_cap);
    let mut emitted_frags = emit_render::emit_renderers(&mut render_buf, analyzed, &mut keys)?;
    let mut extra_needed = std::collections::BTreeSet::new();
    emit_streaming::emit_streaming(&mut render_buf, analyzed, &mut extra_needed, &mut keys)?;
    emit_render::emit_extra_standalone_fragments(
        &mut render_buf,
        analyzed,
        &mut emitted_frags,
        &mut extra_needed,
        &mut keys,
    )?;
    keys.emit_declarations(&mut out);
    out.push_str(&render_buf);
    emit_metadata::emit_exports(&mut out, analyzed);

    Ok(out)
}

/// Decode WUP2 bytes (`protocol.bin`) and compile them into an AOT JS SSR
/// ESM module. Use [`JsSsrModule::from_bytes`] to also emit types.
///
/// # Errors
///
/// Returns [`CodegenError`] if decoding or validation fails.
#[must_use = "the generated ESM source must be written or evaluated"]
pub fn emit_from_bytes(bytes: &[u8], options: &JsSsrOptions) -> Result<String, CodegenError> {
    let protocol = WebUIProtocol::from_bytes(bytes)?;
    emit(&protocol, options)
}

// An explicit export list keeps the ambient type brand private in a .d.mts.
const LOCALE_TYPES: &str = r#"export {};
declare const preparedLocalePackBrand: unique symbol;

/** An immutable handle owned by the module that prepared it. */
export interface PreparedLocalePack {
  readonly [preparedLocalePackBrand]: never;
}

/** The compiled server object from compileLocale(), not the source catalog. */
export interface ServerLocalePack {
  readonly id: string;
  readonly locale: string;
  readonly messages: readonly unknown[];
}

/** Validate and snapshot the compiled server pack once for use by this module. */
export function prepareLocalePack(server: ServerLocalePack | string): PreparedLocalePack;

export interface LocaleOptions {
  /** Required for localized builds, including partials. Pinned when opening a stream. */
  localePack: PreparedLocalePack;
}

"#;

fn emit_declaration(localized: bool) -> String {
    // In a localized partial the trailing options are required; explicit
    // `undefined` still selects the JS defaults for earlier positional inputs.
    let (locale, base, optional, partial) = if localized {
        (
            LOCALE_TYPES,
            " extends LocaleOptions",
            "",
            r#"  entryId: string | undefined,
  requestPath: string | undefined,
  inventoryHex: string | undefined,
  options: LocaleOptions,"#,
        )
    } else {
        (
            "",
            "",
            "?",
            r#"  entryId?: string,
  requestPath?: string,
  inventoryHex?: string,"#,
        )
    };
    format!(
        r#"// Generated by WebUI AOT JS SSR backend. Do not edit.

export type BoundaryMode = "final" | "updatable";

{locale}export interface RenderOptions{base} {{
  /** Fragment ID to start rendering from (defaults to the build entry). */
  entry?: string;
  /** URL path to match routes against (default: "/"). */
  requestPath?: string;
  /** CSP nonce applied to generated scripts, styles, and preload hints. */
  nonce?: string;
  /** Trusted HTML emitted immediately before `</head>`. */
  headInject?: string;
  /** Trusted HTML emitted immediately before `</body>`. */
  bodyInject?: string;
  /** Client template inventory (`"<buildId>:<hex>"` or raw `"<hex>"`) omitted from `#webui-data`. */
  inventory?: string;
  /** Client style-resource inventory (`"<buildId>:<hex>"` or raw `"<hex>"`). */
  styleInventory?: string;
}}

export interface StreamOptions{base} {{
  /** Fragment ID to start rendering from (defaults to the build entry). */
  entry?: string;
  /** URL path to match routes against (default: "/"). */
  requestPath?: string;
  /** CSP nonce applied to generated inline `<script>` and `<style>` tags. */
  nonce?: string;
  /** Trusted HTML emitted immediately before `</head>`. */
  headInject?: string;
  /** Trusted HTML emitted immediately before `</body>`. */
  bodyInject?: string;
  /** Client template inventory (`"<buildId>:<hex>"` or raw `"<hex>"`) omitted from checkpoints. */
  inventory?: string;
  /** Client style-resource inventory (`"<buildId>:<hex>"` or raw `"<hex>"`). */
  styleInventory?: string;
}}

export interface BoundaryDescriptor {{
  instanceId: number;
  declarationId: number;
  owner: string;
  name: string;
  key?: string | number;
  deferrable: boolean;
}}

export interface StreamStep {{
  bytes: Uint8Array;
  done: boolean;
  boundary?: BoundaryDescriptor;
}}

export interface StreamingSession {{
  start(state: object | string | Uint8Array): StreamStep;
  resume(
    instanceId: number,
    state: object | string | Uint8Array,
    mode?: BoundaryMode,
  ): StreamStep;
  resumeCurrent(instanceId: number, mode?: BoundaryMode): StreamStep;
  advance(): StreamStep;
  deferredCount(): number;
  update(instanceId: number, patch: object | string | Uint8Array): Uint8Array;
}}

/** Render a complete HTML response string directly from JS state. */
export function render(
  state: object | string | Uint8Array,
  options{optional}: RenderOptions,
): string;

/** Render a complete UTF-8 encoded HTML response (`Buffer` on Node/Bun, `Uint8Array` elsewhere). */
export function renderToBytes(
  state: object | string | Uint8Array,
  options{optional}: RenderOptions,
): Uint8Array;

/**
 * Render a progressive streaming HTML response in one synchronous call,
 * avoiding deep cloning for JSON string/byte inputs (and snapshotting JS
 * object inputs), committing every `<boundary>` inline as `"final"`, and
 * invoking `onChunk` with each UTF-8 chunk at committed boundary checkpoints
 * and the terminal record.
 */
export function renderStreaming(
  state: object | string | Uint8Array,
  onChunk: (chunk: Uint8Array) => void,
  options{optional}: StreamOptions,
): void;

/** Open a host-driven progressive streaming SSR session. */
export function streamResponse(options{optional}: StreamOptions): StreamingSession;

/** Produce a complete JSON partial-navigation response string. */
export function renderPartial(
  state: object | string | Uint8Array,
{partial}
): string;

/** Return CSS custom property token names in build order. */
export function tokens(): string[];
"#
    )
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use webui_protocol::{ComponentData, ConditionExpr, FragmentList, WebUIFragment};

    #[test]
    fn emit_produces_zero_eval_esm_with_all_exports() {
        let mut proto = WebUIProtocol::default();
        proto.tokens.push("brandColor".to_owned());
        proto.fragments.insert(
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

        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        assert!(js.contains("export function render("));
        assert!(js.contains("export function renderToBytes("));
        assert!(js.contains("export function renderStreaming("));
        assert!(js.contains("export function streamResponse("));
        assert!(js.contains("export function renderPartial("));
        assert!(!js.contains("export function renderComponentTemplates("));
        assert!(js.contains("export function tokens()"));
        assert!(!js.contains("new Function("));
        assert!(!js.contains("eval("));

        let bytes = proto.to_bytes().expect("to_bytes");
        let js_from_bytes = emit_from_bytes(&bytes, &JsSsrOptions::default()).expect("from_bytes");
        assert_eq!(js, js_from_bytes);
    }

    #[test]
    fn emit_from_bytes_rejects_corrupt_bytes() {
        let err = emit_from_bytes(&[0xff, 0xff, 0xff], &JsSsrOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::Protocol(_)));
    }

    #[test]
    fn emit_client_rejects_invalid_component_template_json() {
        let mut proto = WebUIProtocol::default();
        proto.components.insert(
            "bad-card".to_owned(),
            ComponentData {
                has_client_template: true,
                ..Default::default()
            },
        );
        let mut templates = std::collections::HashMap::new();
        templates.insert("bad-card".to_owned(), "{not-json".to_owned());
        let err = emit_client(&proto, &templates, &JsClientOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::InvalidProtocol(_)));
    }

    #[test]
    fn emit_declaration_covers_all_exports() {
        let mut proto = WebUIProtocol::default();
        proto.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("export function prepareLocalePack(")],
                ..Default::default()
            },
        );
        let module = JsSsrModule::from_protocol(&proto, &JsSsrOptions::default()).expect("emit");
        let dts = &module.declaration;
        assert!(!dts.contains("Locale"));
        assert!(dts.contains("options?: RenderOptions"));
        assert!(dts.contains("options?: StreamOptions"));
        assert!(dts.contains("export function render("));
        assert!(dts.contains("export function renderToBytes("));
        assert!(dts.contains("export function renderStreaming("));
        assert!(dts.contains("export function streamResponse("));
        assert!(dts.contains("export function renderPartial("));
        assert!(!dts.contains("export function renderComponentTemplates("));
        assert!(dts.contains("export function tokens(): string[];"));
    }

    #[test]
    fn js_string_escapes_script_breakout_and_line_separators() {
        let mut out = String::new();
        js_str::push_js_string(&mut out, "a</script>\u{2028}\u{2029}\x00\n\"\\");
        assert!(!out.contains("</script>"));
        assert!(out.contains("<\\/script>"));
        assert!(out.contains("\\u2028\\u2029\\u0000\\n\\\"\\\\"));
    }

    #[test]
    fn emit_rejects_lazy_if_protocol() {
        let mut proto = WebUIProtocol::default();
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::lazy_if(
                    webui_protocol::ConditionExpr::identifier("open"),
                    "lazy_0",
                )],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "lazy_0".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>lazy</p>")],
                contains_boundary: false,
            },
        );
        let err = emit(&proto, &JsSsrOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::UnsupportedFeature(_)));
    }

    #[test]
    fn emit_rejects_virtual_repeat_protocol() {
        let mut proto = WebUIProtocol::default();
        let mut repeat = webui_protocol::WebUIFragmentFor {
            item: "row".to_owned(),
            collection: "rows".to_owned(),
            fragment_id: "for_0".to_owned(),
            virtual_config: Some(Box::default()),
        };
        repeat.virtual_config.as_mut().unwrap().row_size = 40.0;
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::ForLoop(
                        Box::new(repeat),
                    )),
                }],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "for_0".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<li>item</li>")],
                contains_boundary: false,
            },
        );
        let err = emit(&proto, &JsSsrOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::UnsupportedFeature(_)));
    }

    #[test]
    fn emit_validates_protocol_invariants_directly() {
        let bad_css = WebUIProtocol {
            css_strategy: 99,
            ..Default::default()
        };
        let err = emit(&bad_css, &JsSsrOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::Protocol(_)));

        let mut bad_ref = WebUIProtocol::default();
        bad_ref.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::component("missing-comp")],
                contains_boundary: false,
            },
        );
        let err = emit(&bad_ref, &JsSsrOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::Protocol(_)));
    }

    #[test]
    fn emit_reports_exact_template_directive_and_condition_on_mixed_and_excessive_operators() {
        // 1. Mixed `&&` and `||` inside a nested `<if>` fragment owned by `<site-header>`
        let mut proto = WebUIProtocol::default();
        proto
            .components
            .insert("site-header".to_owned(), ComponentData::default());
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::component("site-header")],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "site-header".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("outerOpen"),
                    "if_0",
                )],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "if_0".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::compound(
                        ConditionExpr::identifier("isSignedIn"),
                        webui_protocol::LogicalOperator::And,
                        ConditionExpr::compound(
                            ConditionExpr::identifier("hasUnread"),
                            webui_protocol::LogicalOperator::Or,
                            ConditionExpr::identifier("forceBadge"),
                        ),
                    ),
                    "if_1",
                )],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "if_1".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>!</span>")],
                contains_boundary: false,
            },
        );

        let err = emit(&proto, &JsSsrOptions::default()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("component <site-header>"), "msg: {msg}");
        assert!(msg.contains("fragment `if_0`"), "msg: {msg}");
        assert!(
            msg.contains("<if condition=\"isSignedIn && hasUnread || forceBadge\">"),
            "msg: {msg}"
        );
        assert!(msg.contains("mixed AND (`&&`) and OR (`||`)"), "msg: {msg}");

        // 2. Boolean attribute `?disabled` with >5 logical operators in `article.html`
        let mut many = ConditionExpr::identifier("f0");
        for i in 1..=6 {
            many = ConditionExpr::compound(
                many,
                webui_protocol::LogicalOperator::And,
                ConditionExpr::identifier(format!("f{i}")),
            );
        }
        let mut proto2 = WebUIProtocol::default();
        proto2.fragments.insert(
            "article.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::attribute_boolean("disabled", many)],
                contains_boundary: false,
            },
        );
        let err2 = emit(
            &proto2,
            &JsSsrOptions {
                default_entry: "article.html".to_owned(),
                plugin: JsSsrPlugin::WebUI,
            },
        )
        .unwrap_err();
        let msg2 = err2.to_string();
        assert!(msg2.contains("template `article.html`"), "msg2: {msg2}");
        assert!(
            msg2.contains("boolean attribute `?disabled`"),
            "msg2: {msg2}"
        );
        assert!(
            msg2.contains("f0 && f1 && f2 && f3 && f4 && f5 && f6"),
            "msg2: {msg2}"
        );
        assert!(msg2.contains("found 6, maximum 5"), "msg2: {msg2}");
    }

    #[test]
    fn emit_specializes_component_local_lookups_without_throwaway_arrays() {
        let mut proto = WebUIProtocol::default();
        proto
            .components
            .insert("todo-row".to_owned(), ComponentData::default());
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::component("todo-row")],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "todo-row".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("todo.title", false),
                    WebUIFragment::signal("todo.description", false),
                    WebUIFragment::signal("single.label", false),
                    WebUIFragment::signal("deep.a.b", false),
                    WebUIFragment::signal("very.deep.a.b.c", false),
                    WebUIFragment::signal("very.deep.a.b.c", false),
                ],
                contains_boundary: false,
            },
        );

        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        // Repeated component root `todo` is hoisted once; zero inline array allocations in `_rlp`.
        assert!(js.contains("const _r0 = _lo ? loc.todo : undefined;"));
        assert!(js.contains("_rl2(loc,s,\"single\",\"label\")"));
        assert!(js.contains("_rl3(loc,s,\"deep\",\"a\",\"b\")"));
        assert!(
            !js.contains("_rlp(loc,s,\"todo\",["),
            "must not emit throwaway array literals for 1-hop lookups"
        );
        assert!(
            !js.contains("_rlp(loc,s,\"very\",["),
            "multi-segment paths must use hoisted _K constant pool"
        );
        assert!(js.contains("const _K0 = [\"deep\",\"a\",\"b\",\"c\"];"));
        assert!(js.contains("_rlp(loc,s,\"very\",_K0)"));
        assert!(js.contains("const _REACH_CACHE = new Map();"));
        assert!(js.contains("function _bwStr("));
    }

    #[test]
    fn emit_terminates_on_self_referencing_attribute_template() {
        let mut proto = WebUIProtocol::default();
        proto
            .components
            .insert("self-attr".to_owned(), ComponentData::default());
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::component("self-attr")],
                contains_boundary: false,
            },
        );
        let self_ref_attr = WebUIFragment {
            fragment: Some(webui_protocol::web_ui_fragment::Fragment::Attribute(
                Box::new(webui_protocol::WebUIFragmentAttribute {
                    name: "title".to_owned(),
                    template: "self-attr".to_owned(),
                    ..Default::default()
                }),
            )),
        };
        proto.fragments.insert(
            "self-attr".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div"),
                    self_ref_attr,
                    WebUIFragment::raw(">"),
                    WebUIFragment::signal("item.a", false),
                    WebUIFragment::signal("item.b", false),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );

        let js = emit(&proto, &JsSsrOptions::default()).expect("emit must terminate");
        assert!(js.contains("const _r0 = _lo ? loc.item : undefined;"));
    }

    #[test]
    fn emit_streaming_avoids_eager_json_roundtrip_on_start() {
        let mut proto = WebUIProtocol::default();
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    WebUIFragment::signal("}}}webui:head_start", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::Boundary(
                            Box::new(webui_protocol::WebUIFragmentBoundary {
                                declaration_id: 0,
                                owner_fragment_id: "index.html".to_owned(),
                                name: "main".to_owned(),
                                key: None,
                                may_repeat: false,
                                deferrable: false,
                                fallback_fragment_id: String::new(),
                            }),
                        )),
                    },
                    WebUIFragment::signal("title", false),
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::BoundaryEnd(0)),
                    },
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: true,
            },
        );

        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        assert!(js.contains("function _cloneUnwrapped("));
        assert!(js.contains("function _initStreamState("));
        assert!(js.contains("remove state.$webui.i18n"));
        assert!(!js.contains("_localePacks"));
        assert!(!js.contains("export function prepareLocalePack"));
        assert!(!js.contains("Intl.PluralRules"));
        assert!(!js.contains("_imd("));
        assert!(
            !js.contains("JSON.parse(JSON.stringify("),
            "streaming state init must not eagerly JSON-roundtrip objects"
        );
    }

    #[test]
    fn emit_streaming_coalesces_adjacent_raw_ops_without_crossing_structural_signals() {
        let svg = format!(
            r#"<svg viewBox="0 0 24 24"><path d="M0 0{}Z"></path></svg>"#,
            "L10 20".repeat(25)
        );
        let build_proto = |split_raw: bool| {
            let make_span = |prefix: &str, suffix: &str| {
                if split_raw {
                    vec![
                        WebUIFragment::raw(prefix),
                        WebUIFragment::raw(svg.clone()),
                        WebUIFragment::raw(suffix),
                    ]
                } else {
                    vec![WebUIFragment::raw(format!("{prefix}{svg}{suffix}"))]
                }
            };
            let mut proto = WebUIProtocol::default();
            let mut root_frags = vec![
                WebUIFragment::raw("<!doctype html><html><head>"),
                WebUIFragment::signal("}}}webui:head_end", true),
            ];
            root_frags.extend(make_span("</head><body><section>", "</section>"));
            root_frags.push(WebUIFragment::if_cond(
                webui_protocol::ConditionExpr::identifier("show"),
                "inline-if",
            ));
            root_frags.push(WebUIFragment {
                fragment: Some(webui_protocol::web_ui_fragment::Fragment::Boundary(
                    Box::new(webui_protocol::WebUIFragmentBoundary {
                        declaration_id: 0,
                        owner_fragment_id: "index.html".to_owned(),
                        name: "feed".to_owned(),
                        key: None,
                        may_repeat: false,
                        deferrable: true,
                        fallback_fragment_id: String::new(),
                    }),
                )),
            });
            root_frags.extend(make_span("<div class=\"feed\">", "</div>"));
            root_frags.push(WebUIFragment {
                fragment: Some(webui_protocol::web_ui_fragment::Fragment::BoundaryEnd(0)),
            });
            root_frags.push(WebUIFragment::signal("}}}webui:body_end", true));
            root_frags.push(WebUIFragment::raw("</body></html>"));
            proto.fragments.insert(
                "index.html".to_owned(),
                FragmentList {
                    fragments: root_frags,
                    contains_boundary: true,
                },
            );
            // Non-boundary `<if>` target exercises the inline `Step::Slice` emitter.
            proto.fragments.insert(
                "inline-if".to_owned(),
                FragmentList {
                    fragments: make_span("<aside>", "</aside>"),
                    contains_boundary: false,
                },
            );
            proto
        };

        let unsplit_js = emit(&build_proto(false), &JsSsrOptions::default()).expect("unsplit emit");
        let split_js = emit(&build_proto(true), &JsSsrOptions::default()).expect("split emit");
        assert_eq!(
            split_js, unsplit_js,
            "streaming JS SSR must coalesce adjacent Raw ops in both emit_streaming_slice and Step::Slice to match unsplit output byte-for-byte"
        );
        // Structural signal `head_end` remains cleanly separated between head and body Raw writes.
        assert!(
            split_js.contains("_strWrite(ctx, \"<!doctype html><html><head>\");"),
            "adjacent Raw writes must not cross structural signal head_end"
        );
    }

    #[test]
    fn u64_and_large_float_predicates_use_exact_js_equality_helper() {
        use webui_protocol::ComparisonOperator;
        let mut proto = WebUIProtocol::default();
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate(
                            "count",
                            ComparisonOperator::Equal,
                            "18446744073709551615",
                        ),
                        "b-u64",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate(
                            "pow63",
                            ComparisonOperator::Equal,
                            "9223372036854775808.0",
                        ),
                        "b-f64",
                    ),
                ],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "b-u64".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("u64")],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "b-f64".to_owned(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("f64")],
                contains_boundary: false,
            },
        );

        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        assert!(
            js.contains("_cmp(") && js.contains(",0,18446744073709551615n)"),
            "u64::MAX literal must lower to BigInt with _cmp helper, got:\n{js}"
        );
        assert!(
            js.contains(",0,9223372036854776000)"),
            "exact out-of-safe-range float literal must use _cmp instead of raw ===, got:\n{js}"
        );
    }
}
