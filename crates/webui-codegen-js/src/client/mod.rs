// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Ahead-of-time (AOT) JavaScript ESM client template code generator compiled
//! from `WebUIProtocol`.
//!
//! Compiles WebUI component templates, `<if>` conditionals, and `<for>` loops
//! into static, zero-`eval`, strict CSP & Trusted Types compliant ES modules
//! (`*.client.mjs` + `*.client.d.mts`) with monomorphic `item.prop` / `host.prop`
//! property access, unrolled DOM slot walks, and compact single-object leaf rows.

mod emit_block;
mod emit_leaf;
mod expr;
mod graph;
mod layout;
mod lazy;
mod parse_meta;
mod routes;
mod styles;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::{ComponentData, WebUIProtocol};

use crate::js_str::push_js_string;
use crate::CodegenError;
use expr::RuntimeImports;
use styles::{ComponentStylePlan, StyleUnitInfo};

/// Default ESM specifier for the thin shared AOT client runtime.
pub const DEFAULT_CLIENT_RUNTIME_SPECIFIER: &str = "@microsoft/webui-framework/aot-runtime.js";

/// Default entry HTML fragment name used to partition startup vs. per-route AOT modules.
pub const DEFAULT_CLIENT_ENTRY: &str = "index.html";

/// Relative path of the emitted startup entry AOT client module.
pub const AOT_ENTRY_MODULE_PATH: &str = "aot/entry.client.mjs";

/// Relative path of the emitted dynamic route-loader AOT client module (routed protocols only).
pub const AOT_ROUTES_MODULE_PATH: &str = "aot/routes.client.mjs";

/// Options controlling split AOT JavaScript ESM client template code generation.
#[derive(Debug, Clone)]
pub struct JsClientOptions {
    /// Entry HTML fragment name used to partition startup vs. per-route AOT modules
    /// (default: `"index.html"`).
    pub entry: String,
    /// ESM import specifier for the thin AOT client runtime
    /// (default: `"@microsoft/webui-framework/aot-runtime.js"`).
    pub runtime_specifier: String,
    /// Resolved dynamic-import script specifiers per `<if lazy>` region ID
    /// (`region_id -> [(tag, specifier)]`), relative to `aot/lazy.client.mjs`
    /// (or bare package specifiers). When non-empty, `aot/lazy.client.mjs`
    /// automatically wires `_rls(...)` alongside `_rll(...)`.
    pub lazy_scripts: BTreeMap<String, Vec<(String, String)>>,
}

impl Default for JsClientOptions {
    fn default() -> Self {
        Self {
            entry: DEFAULT_CLIENT_ENTRY.to_owned(),
            runtime_specifier: DEFAULT_CLIENT_RUNTIME_SPECIFIER.to_owned(),
            lazy_scripts: BTreeMap::new(),
        }
    }
}

/// One emitted file in a split AOT client ES module graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsClientFile {
    /// Portable relative path using `/` separators (e.g. `"aot/entry.client.mjs"`,
    /// `"aot/components/item-card.client.mjs"`, `"aot/routes/about.client.mjs"`).
    pub path: String,
    /// UTF-8 source text (`.mjs` ES module or `.d.mts` TypeScript declaration).
    pub content: String,
}

/// Complete split AOT client ES module graph emitted from a [`WebUIProtocol`].
///
/// Never emits a monolithic bundle containing every component: each component
/// lives in its own tree-shakeable `aot/components/<tag>.client.mjs` module,
/// each referenced CSS resource lives in `aot/styles/<id>.client.mjs`,
/// `aot/entry.client.mjs` imports only startup/entry-reachable components, and
/// multi-route protocols emit one `aot/routes/<slug>.client.mjs` per `<route>`
/// plus a bundler-splittable `aot/routes.client.mjs` dynamic loader map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsClientOutput {
    /// Relative path of the startup entry module (`"aot/entry.client.mjs"`).
    pub entry: String,
    /// Relative path of the dynamic route-loader module (`"aot/routes.client.mjs"`)
    /// when the protocol declares `<route>` targets.
    pub routes_entry: Option<String>,
    /// All emitted `.client.mjs` and `.client.d.mts` files in deterministic sorted order.
    pub files: Vec<JsClientFile>,
}

impl JsClientOutput {
    /// Look up one emitted file's contents by relative path.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&str> {
        self.files
            .binary_search_by(|f| f.path.as_str().cmp(path))
            .ok()
            .map(|idx| self.files[idx].content.as_str())
    }
}

fn validate_protocol_fragments(protocol: &WebUIProtocol) -> Result<(), CodegenError> {
    // Streaming `<boundary>`, `<if lazy>`, and virtualized `<for>` are all
    // compiled by the AOT client backend; nothing to reject in fragment scan.
    let _ = protocol;
    Ok(())
}

/// Compile an already-decoded [`WebUIProtocol`] IR into a split AOT JavaScript
/// ESM client module graph.
///
/// # Errors
///
/// Returns [`CodegenError`] if any component uses a non-WebUI plugin format,
/// carries malformed v8 template JSON, has an unsafe tag name, or uses a feature
/// not yet supported by the AOT client backend.
#[must_use = "the generated split ESM client modules must be written or bundled"]
pub fn emit_client(
    protocol: &WebUIProtocol,
    options: &JsClientOptions,
) -> Result<JsClientOutput, CodegenError> {
    validate_protocol_fragments(protocol)?;

    let components = collect_emittable_components(protocol)?;
    let runtime_spec = if options.runtime_specifier.is_empty() {
        DEFAULT_CLIENT_RUNTIME_SPECIFIER
    } else {
        options.runtime_specifier.as_str()
    };
    let entry_name = if options.entry.is_empty() {
        DEFAULT_CLIENT_ENTRY
    } else {
        options.entry.as_str()
    };

    let (style_units, comp_style_plans) = styles::build_split_style_plans(protocol, &components);
    let component_stems = build_component_stems(&components);
    let mut files: Vec<JsClientFile> =
        Vec::with_capacity(2 + style_units.len() + components.len() * 2 + 4);

    styles::emit_shared_and_style_files(protocol, &style_units, &mut files);
    let known_set: BTreeSet<&str> = components.keys().copied().collect();
    let module_graph = graph::plan_client_module_graph(protocol, entry_name, &known_set)?;
    let lazy_ctx = lazy::LazyEmitCtx {
        known_components: &known_set,
        component_stems: &component_stems,
        style_units: &style_units,
        comp_style_plans: &comp_style_plans,
        lazy_scripts: &options.lazy_scripts,
        runtime_spec,
    };
    let lazy_out = lazy::emit_lazy_files(protocol, &lazy_ctx, &mut files)?;

    let comp_ctx = ComponentEmitCtx {
        style_units: &style_units,
        comp_style_plans: &comp_style_plans,
        component_stems: &component_stems,
        owner_exported_blocks: &lazy_out.owner_exported_blocks,
        owner_lazy: &lazy_out.owner_lazy,
        runtime_spec,
    };
    emit_component_files(&components, &comp_ctx, &mut files)?;

    emit_entry_file(
        &module_graph.entry_components,
        &component_stems,
        lazy_out.has_orphan_lazy,
        &mut files,
    );
    emit_component_asset_styles_file(
        protocol,
        &style_units,
        &comp_style_plans,
        &module_graph.entry_components,
        &mut files,
    );
    let routes_entry = routes::emit_route_files(&module_graph, &component_stems, &mut files);

    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(JsClientOutput {
        entry: AOT_ENTRY_MODULE_PATH.to_owned(),
        routes_entry,
        files,
    })
}

/// Decode protobuf bytes (`protocol.bin`) and compile them into a split AOT JS
/// client ESM module graph.
///
/// # Errors
///
/// Returns [`CodegenError`] if decoding, validation, or emission fails.
#[must_use = "the generated split ESM client modules must be written or bundled"]
pub fn emit_client_from_protobuf(
    bytes: &[u8],
    options: &JsClientOptions,
) -> Result<JsClientOutput, CodegenError> {
    let protocol = WebUIProtocol::from_protobuf(bytes)?;
    emit_client(&protocol, options)
}

fn collect_emittable_components(
    protocol: &WebUIProtocol,
) -> Result<BTreeMap<&str, &ComponentData>, CodegenError> {
    let mut components: BTreeMap<&str, &ComponentData> = BTreeMap::new();
    for (tag, data) in &protocol.components {
        if data.inert_ssr_only {
            continue;
        }
        if data.template_json.is_empty() {
            if !data.template.is_empty() {
                return Err(CodegenError::UnsupportedPlugin(format!(
                    "component <{tag}> uses non-WebUI template metadata; AOT client codegen requires `--plugin webui`"
                )));
            }
            if data.has_client_template {
                return Err(CodegenError::InvalidProtocol(format!(
                    "component <{tag}> has build-time `template_json` stripped from `protocol.bin`; use `BuildResult.js_client_output` / `jsClientFiles` from `build()` or `prepareBuild()` directly"
                )));
            }
            continue;
        }
        components.insert(tag.as_str(), data);
    }
    Ok(components)
}

fn build_component_stems<'a>(
    components: &BTreeMap<&'a str, &ComponentData>,
) -> HashMap<&'a str, String> {
    let mut used: HashSet<String> = HashSet::with_capacity(components.len());
    let mut stems: HashMap<&'a str, String> = HashMap::with_capacity(components.len());
    for &tag in components.keys() {
        let base = graph::sanitize_file_stem(tag, "component");
        let stem = graph::unique_slug(&base, &mut used);
        stems.insert(tag, stem);
    }
    stems
}

struct ComponentEmitCtx<'a> {
    style_units: &'a BTreeMap<String, StyleUnitInfo>,
    comp_style_plans: &'a BTreeMap<String, ComponentStylePlan>,
    component_stems: &'a HashMap<&'a str, String>,
    owner_exported_blocks: &'a HashMap<String, BTreeSet<usize>>,
    owner_lazy: &'a HashMap<String, Vec<lazy::OwnerLazyEntry>>,
    runtime_spec: &'a str,
}

fn emit_component_files(
    components: &BTreeMap<&str, &ComponentData>,
    ctx: &ComponentEmitCtx<'_>,
    files: &mut Vec<JsClientFile>,
) -> Result<(), CodegenError> {
    let comp_decl = emit_component_declaration(ctx.runtime_spec);
    let empty_exports = BTreeSet::new();
    for (&tag, &data) in components {
        let meta = parse_meta::parse_component_meta(tag, &data.template_json)?;
        let exported = ctx.owner_exported_blocks.get(tag).unwrap_or(&empty_exports);
        for &bi in exported {
            if bi >= meta.blocks.len() {
                return Err(CodegenError::InvalidProtocol(format!(
                    "lazy fragment references owner block b[{bi}] out of bounds ({}) on <{tag}>",
                    meta.blocks.len()
                )));
            }
        }
        let mut imports = RuntimeImports::default();
        imports.need("_r1");
        let mut body = String::with_capacity(1024);
        emit_block::emit_component(&mut body, &meta, data.ssr_only_html, exported, &mut imports)?;

        let mut owner_lazy_js = String::new();
        if let Some(entries) = ctx.owner_lazy.get(tag) {
            lazy::emit_owner_lazy_statements(&mut owner_lazy_js, entries, &mut imports);
        }

        let style_plan = ctx
            .comp_style_plans
            .get(tag)
            .filter(|p| !p.unit_ids.is_empty());
        let mut comp_js = String::with_capacity(body.len() + owner_lazy_js.len() + 384);
        comp_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
        comp_js
            .push_str("// Zero-eval, strict CSP & Trusted Types compliant static ES module.\n\n");
        imports.emit_import(&mut comp_js, ctx.runtime_spec);
        if let Some(plan) = style_plan {
            comp_js.push_str("import {buildId,cssStrategy} from \"../_shared.client.mjs\";\n");
            for (si, unit_id) in plan.unit_ids.iter().enumerate() {
                if let Some(unit) = ctx.style_units.get(unit_id.as_str()) {
                    let _ = writeln!(
                        comp_js,
                        "import {{id as _si{si},resource as _sr{si}}} from \"../styles/{}.client.mjs\";",
                        unit.file_stem
                    );
                }
            }
        } else {
            comp_js.push_str("import {buildId} from \"../_shared.client.mjs\";\n");
        }
        comp_js.push_str(&body);
        comp_js.push_str("\nexport const tag=");
        push_js_string(&mut comp_js, tag);
        comp_js.push_str(";\nexport const template=_c0;\n");

        styles::append_component_styles_export(&mut comp_js, tag, style_plan);

        comp_js.push_str("let _done;\nexport function register(){if(_done)return;_done=1;");
        comp_js.push_str(&owner_lazy_js);
        comp_js.push_str("_r1(");
        push_js_string(&mut comp_js, tag);
        comp_js.push_str(",_c0,componentStyles,buildId);}\n");
        if !exported.is_empty() {
            comp_js.push_str("export const _ob={");
            for (ei, &bi) in exported.iter().enumerate() {
                if ei > 0 {
                    comp_js.push(',');
                }
                let _ = write!(comp_js, "{bi}:_b0_{bi}");
            }
            comp_js.push_str("};\n");
        }

        let stem = ctx.component_stems.get(tag).map_or(tag, String::as_str);
        files.push(JsClientFile {
            path: format!("aot/components/{stem}.client.mjs"),
            content: comp_js,
        });
        files.push(JsClientFile {
            path: format!("aot/components/{stem}.client.d.mts"),
            content: comp_decl.clone(),
        });
    }
    Ok(())
}

fn emit_entry_file(
    entry_components: &[String],
    component_stems: &HashMap<&str, String>,
    has_lazy: bool,
    files: &mut Vec<JsClientFile>,
) {
    let mut entry_js = String::with_capacity(256 + entry_components.len() * 64);
    entry_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    entry_js.push_str("// Imports and registers only startup/entry-reachable components.\n\n");
    entry_js.push_str("import {buildId} from \"./_shared.client.mjs\";\n");
    if has_lazy {
        entry_js.push_str("import {registerAotLazyLoaders as _rl} from \"./lazy.client.mjs\";\n");
    }
    for (i, tag) in entry_components.iter().enumerate() {
        let stem = component_stems
            .get(tag.as_str())
            .map_or(tag.as_str(), String::as_str);
        let _ = writeln!(
            entry_js,
            "import {{register as _r{i}}} from \"./components/{stem}.client.mjs\";"
        );
    }
    entry_js.push_str("\nexport {buildId};\nexport function registerAotClient(){");
    if has_lazy {
        entry_js.push_str("_rl();");
    }
    for i in 0..entry_components.len() {
        let _ = write!(entry_js, "_r{i}();");
    }
    entry_js.push_str("}\n");

    files.push(JsClientFile {
        path: AOT_ENTRY_MODULE_PATH.to_owned(),
        content: entry_js,
    });
    files.push(JsClientFile {
        path: "aot/entry.client.d.mts".to_owned(),
        content: emit_entry_declaration().to_owned(),
    });
}

fn emit_component_asset_styles_file(
    protocol: &WebUIProtocol,
    style_units: &BTreeMap<String, styles::StyleUnitInfo>,
    comp_style_plans: &BTreeMap<String, styles::ComponentStylePlan>,
    entry_components: &[String],
    files: &mut Vec<JsClientFile>,
) {
    let mut map: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for preload in &protocol.component_asset_style_preloads {
        if !preload.style_hrefs.is_empty() {
            map.insert(
                preload.root.as_str(),
                preload.style_hrefs.iter().map(String::as_str).collect(),
            );
        }
    }
    for (tag, plan) in comp_style_plans {
        if map.contains_key(tag.as_str()) || entry_components.iter().any(|e| e == tag) {
            continue;
        }
        let hrefs: Vec<&str> = plan
            .unit_ids
            .iter()
            .filter_map(|id| style_units.get(id)?.link_href.as_deref())
            .collect();
        if !hrefs.is_empty() {
            map.insert(tag.as_str(), hrefs);
        }
    }
    if map.is_empty() {
        return;
    }
    let mut out = String::with_capacity(256 + map.len() * 64);
    out.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    out.push_str(
        "// Stylesheet preload closures for programmatically imported AOT components.\n\n",
    );
    out.push_str("export const componentAssetStyles={");
    for (i, (root, hrefs)) in map.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(&mut out, root);
        out.push_str(":[");
        for (j, href) in hrefs.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(&mut out, href);
        }
        out.push(']');
    }
    out.push_str("};\nexport function preloadComponentAssetStyles(root,priority){const h=componentAssetStyles[root];return h&&typeof window<\"u\"?window.__webuiPreloadStyles?.(h,priority):void 0;}\n");
    files.push(JsClientFile {
        path: "aot/component-assets.client.mjs".to_owned(),
        content: out,
    });
    files.push(JsClientFile {
        path: "aot/component-assets.client.d.mts".to_owned(),
        content: "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Ordered stylesheet href closures keyed by component-asset root tag. */\nexport const componentAssetStyles: Readonly<Record<string, readonly string[]>>;\n\n/** Start stylesheet preloads for a component-asset root before dynamic `import()`. */\nexport function preloadComponentAssetStyles(root: string, priority?: RequestPriority): Promise<void> | undefined;\n".to_owned(),
    });
}

fn emit_component_declaration(runtime_spec: &str) -> String {
    let mut out = String::with_capacity(420);
    out.push_str(
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nimport type {\n  AotComponentSpec,\n  ComponentStyles,\n} from ",
    );
    push_js_string(&mut out, runtime_spec);
    out.push_str(
        ";\n\n/** Custom element tag name for this compiled component. */\nexport const tag: string;\n\n/** Compiled monomorphic AOT descriptor for this component. */\nexport const template: AotComponentSpec;\n\n/** Stylesheet catalog covering only this component's closure (or `undefined`). */\nexport const componentStyles: ComponentStyles | undefined;\n\n/** Idempotently register this component and its stylesheet closure with the AOT runtime. */\nexport function register(): void;\n",
    );
    out
}

const fn emit_entry_declaration() -> &'static str {
    "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Content-addressed build identity of the compiled protocol. */\nexport const buildId: string;\n\n/** Register only the startup/entry-reachable AOT components and their styles. */\nexport function registerAotClient(): void;\n"
}
