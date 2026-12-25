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
mod expr;
mod graph;
mod parse_meta;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::{web_ui_fragment::Fragment, ComponentData, CssStrategy, WebUIProtocol};

use crate::js_str::push_js_string;
use crate::CodegenError;
use expr::RuntimeImports;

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
}

impl Default for JsClientOptions {
    fn default() -> Self {
        Self {
            entry: DEFAULT_CLIENT_ENTRY.to_owned(),
            runtime_specifier: DEFAULT_CLIENT_RUNTIME_SPECIFIER.to_owned(),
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

struct StyleUnitInfo {
    id: String,
    file_stem: String,
    js_literal: String,
}

struct ComponentStylePlan {
    unit_ids: Vec<String>,
}

fn validate_protocol_fragments(protocol: &WebUIProtocol) -> Result<(), CodegenError> {
    for (frag_name, list) in &protocol.fragments {
        if list.contains_boundary {
            return Err(parse_meta::unsupported_client_feature(
                "protocol uses progressive streaming `<boundary>` declarations, which are not yet supported by AOT client codegen".to_owned(),
            ));
        }
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::IfCond(cond)) if cond.lazy => {
                    return Err(parse_meta::unsupported_client_feature(format!(
                        "fragment `{frag_name}` uses lazy <if> region `{}`, which is not yet supported by AOT client codegen",
                        cond.fragment_id
                    )));
                }
                Some(Fragment::ForLoop(rep)) if rep.virtual_config.is_some() => {
                    return Err(parse_meta::unsupported_client_feature(format!(
                        "fragment `{frag_name}` uses virtualized <for> repeat `{}`, which is not yet supported by AOT client codegen",
                        rep.fragment_id
                    )));
                }
                _ => {}
            }
        }
    }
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

    let (style_units, comp_style_plans) = build_split_style_plans(protocol, &components);
    let component_stems = build_component_stems(&components);
    let mut files: Vec<JsClientFile> =
        Vec::with_capacity(2 + style_units.len() + components.len() * 2 + 4);

    emit_shared_and_style_files(protocol, &style_units, &mut files);
    let comp_ctx = ComponentEmitCtx {
        style_units: &style_units,
        comp_style_plans: &comp_style_plans,
        component_stems: &component_stems,
        runtime_spec,
    };
    emit_component_files(&components, &comp_ctx, &mut files)?;

    let known_set: BTreeSet<&str> = components.keys().copied().collect();
    let module_graph = graph::plan_client_module_graph(protocol, entry_name, &known_set)?;
    emit_entry_file(&module_graph.entry_components, &component_stems, &mut files);
    let routes_entry = emit_route_files(&module_graph, &component_stems, &mut files);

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
    runtime_spec: &'a str,
}

fn emit_shared_and_style_files(
    protocol: &WebUIProtocol,
    style_units: &BTreeMap<String, StyleUnitInfo>,
    files: &mut Vec<JsClientFile>,
) {
    let mut shared_js = String::with_capacity(128);
    shared_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
    shared_js.push_str("export const buildId=");
    push_js_string(&mut shared_js, &protocol.build_id);
    shared_js.push_str(";\n");
    if !style_units.is_empty() {
        shared_js.push_str("export const cssStrategy=");
        push_js_string(&mut shared_js, css_strategy_str(protocol.css_strategy()));
        shared_js.push_str(";\n");
    }
    files.push(JsClientFile {
        path: "aot/_shared.client.mjs".to_owned(),
        content: shared_js,
    });

    for unit in style_units.values() {
        let mut style_js = String::with_capacity(unit.js_literal.len() + 96);
        style_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
        style_js.push_str("export const id=");
        push_js_string(&mut style_js, &unit.id);
        style_js.push_str(";\nexport const resource=");
        style_js.push_str(&unit.js_literal);
        style_js.push_str(";\n");
        files.push(JsClientFile {
            path: format!("aot/styles/{}.client.mjs", unit.file_stem),
            content: style_js,
        });
    }
}

fn emit_component_files(
    components: &BTreeMap<&str, &ComponentData>,
    ctx: &ComponentEmitCtx<'_>,
    files: &mut Vec<JsClientFile>,
) -> Result<(), CodegenError> {
    let comp_decl = emit_component_declaration(ctx.runtime_spec);
    for (&tag, &data) in components {
        let meta = parse_meta::parse_component_meta(tag, &data.template_json)?;
        let mut imports = RuntimeImports::default();
        imports.need("_reg");
        let mut body = String::with_capacity(1024);
        emit_block::emit_component(&mut body, 0, &meta, data.ssr_only_html, &mut imports)?;

        let style_plan = ctx
            .comp_style_plans
            .get(tag)
            .filter(|p| !p.unit_ids.is_empty());
        let mut comp_js = String::with_capacity(body.len() + 384);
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

        append_component_styles_export(&mut comp_js, tag, style_plan);

        comp_js.push_str("let _done;\nexport function register(){if(_done)return;_done=1;_reg({");
        push_js_string(&mut comp_js, tag);
        comp_js.push_str(":_c0},componentStyles,buildId);}\n");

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

fn append_component_styles_export(out: &mut String, tag: &str, plan: Option<&ComponentStylePlan>) {
    let Some(plan) = plan else {
        out.push_str("export const componentStyles=void 0;\n");
        return;
    };
    out.push_str("export const componentStyles={version:1,strategy:cssStrategy,resources:{");
    for si in 0..plan.unit_ids.len() {
        if si > 0 {
            out.push(',');
        }
        let _ = write!(out, "[_si{si}]:_sr{si}");
    }
    out.push_str("},closures:{");
    push_js_string(out, tag);
    out.push_str(":[");
    for si in 0..plan.unit_ids.len() {
        if si > 0 {
            out.push(',');
        }
        let _ = write!(out, "_si{si}");
    }
    out.push_str("]}};\n");
}

fn emit_entry_file(
    entry_components: &[String],
    component_stems: &HashMap<&str, String>,
    files: &mut Vec<JsClientFile>,
) {
    let mut entry_js = String::with_capacity(256 + entry_components.len() * 64);
    entry_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    entry_js.push_str("// Imports and registers only startup/entry-reachable components.\n\n");
    entry_js.push_str("import {buildId} from \"./_shared.client.mjs\";\n");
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

fn emit_route_files(
    module_graph: &graph::ClientModuleGraph,
    component_stems: &HashMap<&str, String>,
    files: &mut Vec<JsClientFile>,
) -> Option<String> {
    let routes = &module_graph.routes;
    if routes.is_empty() {
        return None;
    }
    let route_decl = emit_route_declaration();
    let mut loader_js = String::with_capacity(768 + routes.len() * 128);
    loader_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    loader_js
        .push_str("// Bundler-splittable dynamic import() loaders for per-route AOT modules.\n\n");

    let mut table_entries = String::with_capacity(routes.len() * 72);
    let mut exported_paths: HashSet<&str> = HashSet::with_capacity(routes.len());
    loader_js.push_str("const _l=[\n");

    for (idx, route) in routes.iter().enumerate() {
        let mut route_js = String::with_capacity(192 + route.components.len() * 64);
        route_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
        for (i, tag) in route.components.iter().enumerate() {
            let stem = component_stems
                .get(tag.as_str())
                .map_or(tag.as_str(), String::as_str);
            let _ = writeln!(
                route_js,
                "import {{register as _r{i}}} from \"../components/{stem}.client.mjs\";"
            );
        }
        route_js.push_str("\nexport const routePath=");
        push_js_string(&mut route_js, &route.path);
        route_js.push_str(";\nexport function registerRoute(){");
        for i in 0..route.components.len() {
            let _ = write!(route_js, "_r{i}();");
        }
        route_js.push_str("}\n");

        files.push(JsClientFile {
            path: format!("aot/routes/{}.client.mjs", route.slug),
            content: route_js,
        });
        files.push(JsClientFile {
            path: format!("aot/routes/{}.client.d.mts", route.slug),
            content: route_decl.to_owned(),
        });

        let _ = writeln!(
            loader_js,
            "  ()=>import(\"./routes/{}.client.mjs\"),",
            route.slug
        );
        table_entries.push_str("  [");
        push_js_string(&mut table_entries, &route.raw_path);
        let _ = write!(table_entries, ",{},_l[{idx}],", u8::from(route.exact));
        push_route_groups_literal(&mut table_entries, &route.child_groups);
        table_entries.push_str("],\n");
    }

    loader_js.push_str("];\nexport const routeLoaders={\n");
    for (idx, route) in routes.iter().enumerate() {
        if exported_paths.insert(route.path.as_str()) {
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, &route.path);
            let _ = writeln!(loader_js, ":_l[{idx}],");
        }
    }
    loader_js.push_str("};\nconst _rootGroups=");
    push_route_groups_literal(&mut loader_js, &module_graph.root_groups);
    loader_js.push_str(";\nconst _routes=[\n");
    loader_js.push_str(&table_entries);
    loader_js.push_str(
        "];\n\
function _segs(p){const s=p.split(\"/\");const o=[];for(let i=0;i<s.length;i++)if(s[i])o.push(s[i]);return o;}\n\
function _validSeg(s){if(!s.includes(\"%\"))return s!==\"..\"&&!s.includes(\"\\0\");try{const d=decodeURIComponent(s);return d!==\"..\"&&!d.includes(\"\\0\");}catch{return false;}}\n\
function _matchOne(pat,ps,base,ex){const rel=!pat||!pat.startsWith(\"/\"),off=rel?base:0;if(off>ps.length)return null;const ks=_segs(pat.startsWith(\"./\")?pat.slice(2):pat);let spec=off,ri=off;for(let pi=0;pi<ks.length;pi++){const seg=ks[pi];if(seg[0]===\"*\"){for(;ri<ps.length;ri++)if(!_validSeg(ps[ri]))return null;}else if(seg[0]===\":\"&&seg.endsWith(\"?\")){if(ri<ps.length){if(!_validSeg(ps[ri]))return null;ri++;}}else if(seg[0]===\":\"){if(ri>=ps.length||!_validSeg(ps[ri]))return null;ri++;}else{if(ri>=ps.length||ps[ri]!==seg)return null;spec++;ri++;}}if(ex&&ri<ps.length)return null;return [spec,ri];}\n\
function _pick(grp,ps,base){let win=-1,wSpec=-1,wCons=base;for(let i=0;i<grp.length;i++){const idx=grp[i],e=_routes[idx],m=_matchOne(e[0],ps,base,e[1]);if(m&&m[0]>wSpec){win=idx;wSpec=m[0];wCons=m[1];}}return win<0?null:[win,wCons];}\n\
function _matchLoaders(p){const ps=_segs(p),out=[],stk=[];for(let g=_rootGroups.length-1;g>=0;g--){const hit=_pick(_rootGroups[g],ps,0);if(hit)stk.push(hit[0],hit[1]);}while(stk.length){const base=stk.pop(),idx=stk.pop(),c=_routes[idx],cgs=c[3];let pushed=false;for(let g=cgs.length-1;g>=0;g--){const hit=_pick(cgs[g],ps,base);if(hit){stk.push(hit[0],hit[1]);pushed=true;}}if(!pushed)out.push(c[2]);}return out;}\n\
export async function loadRouteAotClient(path){if(typeof path!==\"string\"||!path.startsWith(\"/\"))return false;let p=path,q=p.indexOf(\"?\");if(q>=0)p=p.slice(0,q);q=p.indexOf(\"#\");if(q>=0)p=p.slice(0,q);if(p.length>1&&p.endsWith(\"/\"))p=p.slice(0,-1);const ls=_matchLoaders(p);if(!ls.length)return false;const ms=await Promise.all(ls.map((l)=>l()));for(let i=0;i<ms.length;i++)ms[i].registerRoute();return true;}\n",
    );
    files.push(JsClientFile {
        path: AOT_ROUTES_MODULE_PATH.to_owned(),
        content: loader_js,
    });
    files.push(JsClientFile {
        path: "aot/routes.client.d.mts".to_owned(),
        content: emit_routes_index_declaration().to_owned(),
    });
    Some(AOT_ROUTES_MODULE_PATH.to_owned())
}

fn push_route_groups_literal(out: &mut String, groups: &[Vec<usize>]) {
    out.push('[');
    for (gi, grp) in groups.iter().enumerate() {
        if gi > 0 {
            out.push(',');
        }
        out.push('[');
        for (ri, idx) in grp.iter().enumerate() {
            if ri > 0 {
                out.push(',');
            }
            let _ = write!(out, "{idx}");
        }
        out.push(']');
    }
    out.push(']');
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

const fn emit_route_declaration() -> &'static str {
    "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Normalized route path served by this split AOT route module. */\nexport const routePath: string;\n\n/** Idempotently register the non-entry AOT components used by this route. */\nexport function registerRoute(): void;\n"
}

const fn emit_routes_index_declaration() -> &'static str {
    "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nexport interface AotRouteModule {\n  readonly routePath: string;\n  registerRoute(): void;\n}\n\n/** Dynamic import() map keyed by declared route pattern for per-route code splitting. */\nexport const routeLoaders: Readonly<Record<string, () => Promise<AotRouteModule>>>;\n\n/** Dynamically load and register the AOT client module matching `path` (concrete URL pathname or declared route pattern), returning whether a route matched. */\nexport function loadRouteAotClient(path: string): Promise<boolean>;\n"
}

fn css_strategy_str(strategy: CssStrategy) -> &'static str {
    match strategy {
        CssStrategy::Link => "link",
        CssStrategy::Style => "style",
        CssStrategy::Module => "module",
    }
}

/// Build per-resource style modules and per-component closure plans so each
/// component module imports ONLY the CSS resources in its own style closure.
fn build_split_style_plans(
    protocol: &WebUIProtocol,
    emitted_components: &BTreeMap<&str, &ComponentData>,
) -> (
    BTreeMap<String, StyleUnitInfo>,
    BTreeMap<String, ComponentStylePlan>,
) {
    let chunk_index = protocol.style_chunk_index();
    let mut units: BTreeMap<String, StyleUnitInfo> = BTreeMap::new();
    let mut used_stems: HashSet<String> = HashSet::new();
    let mut plans: BTreeMap<String, ComponentStylePlan> = BTreeMap::new();

    for (&owner, &comp) in emitted_components {
        let mut ids: Vec<String> = Vec::new();
        if let Some(closure) = protocol.style_closures.get(owner) {
            let unit_count = WebUIProtocol::style_closure_unit_count(closure);
            ids.reserve(unit_count);
            for position in 0..unit_count {
                let Some(unit) = protocol.style_closure_unit(closure, &chunk_index, position)
                else {
                    continue;
                };
                if ids.iter().any(|existing| existing == unit.name) {
                    continue;
                }
                if !units.contains_key(unit.name) {
                    let members = unit.chunk.and_then(|idx| protocol.style_chunk_members(idx));
                    if let Some(entry) = unit.resource.and_then(|res| {
                        format_style_resource(unit.name, unit.strategy, res, members)
                    }) {
                        let base = graph::sanitize_file_stem(unit.name, "style");
                        let file_stem = graph::unique_slug(&base, &mut used_stems);
                        units.insert(
                            unit.name.to_owned(),
                            StyleUnitInfo {
                                id: unit.name.to_owned(),
                                file_stem,
                                js_literal: entry,
                            },
                        );
                    }
                }
                if units.contains_key(unit.name) {
                    ids.push(unit.name.to_owned());
                }
            }
        } else if !chunk_index.contains_key(owner) {
            if let (Some(resource), strategy) = protocol.component_data_style_resource(comp) {
                if !units.contains_key(owner) {
                    if let Some(entry) = format_style_resource(owner, strategy, resource, None) {
                        let base = graph::sanitize_file_stem(owner, "style");
                        let file_stem = graph::unique_slug(&base, &mut used_stems);
                        units.insert(
                            owner.to_owned(),
                            StyleUnitInfo {
                                id: owner.to_owned(),
                                file_stem,
                                js_literal: entry,
                            },
                        );
                    }
                }
                if units.contains_key(owner) {
                    ids.push(owner.to_owned());
                }
            }
        }
        if !ids.is_empty() {
            plans.insert(owner.to_owned(), ComponentStylePlan { unit_ids: ids });
        }
    }

    (units, plans)
}

fn format_style_resource(
    id: &str,
    strategy: CssStrategy,
    resource: &str,
    members: Option<&[String]>,
) -> Option<String> {
    if resource.is_empty() {
        return None;
    }
    let mut out = String::new();
    match strategy {
        CssStrategy::Link => {
            out.push_str("{kind:\"link\",href:");
            push_js_string(&mut out, resource);
        }
        CssStrategy::Style => {
            out.push_str("{kind:\"style\",css:");
            push_js_string(&mut out, resource);
        }
        CssStrategy::Module => {
            out.push_str("{kind:\"module\",specifier:");
            push_js_string(&mut out, id);
            out.push_str(",css:");
            push_js_string(&mut out, resource);
        }
    }
    if let Some(m) = members {
        if m.len() >= 2 {
            out.push_str(",members:[");
            for (i, tag) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(&mut out, tag);
            }
            out.push(']');
        }
    }
    out.push('}');
    Some(out)
}
