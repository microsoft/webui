// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Split dynamic-`import()` ES module emission for `<if lazy>` regions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::{ClientFragmentData, WebUIProtocol};

use crate::client::expr::RuntimeImports;
use crate::client::styles::{append_component_styles_export, ComponentStylePlan, StyleUnitInfo};
use crate::client::{emit_block, graph, parse_meta, JsClientFile};
use crate::js_str::push_js_string;
use crate::CodegenError;

/// Relative path of the emitted `<if lazy>` dynamic loader index (when lazy regions exist).
pub const AOT_LAZY_MODULE_PATH: &str = "aot/lazy.client.mjs";

pub(crate) struct LazyEmitCtx<'a> {
    pub(crate) known_components: &'a BTreeSet<&'a str>,
    pub(crate) component_stems: &'a HashMap<&'a str, String>,
    pub(crate) style_units: &'a BTreeMap<String, StyleUnitInfo>,
    pub(crate) comp_style_plans: &'a BTreeMap<String, ComponentStylePlan>,
    pub(crate) lazy_scripts: &'a BTreeMap<String, Vec<(String, String)>>,
    pub(crate) template_jsons: &'a HashMap<String, String>,
    pub(crate) runtime_spec: &'a str,
}

pub(crate) struct OwnerLazyEntry {
    pub(crate) region_id: String,
    pub(crate) slug: String,
    pub(crate) owner_tag: String,
    pub(crate) trigger: u8,
    pub(crate) paths: Vec<String>,
    pub(crate) hrefs: Vec<String>,
    pub(crate) scripts: Vec<(String, String)>,
}

pub(crate) struct LazyEmitOutput {
    pub(crate) has_orphan_lazy: bool,
    pub(crate) owner_exported_blocks: HashMap<String, BTreeSet<usize>>,
    pub(crate) owner_lazy: HashMap<String, Vec<OwnerLazyEntry>>,
}

/// Adjust a module specifier emitted relative to `aot/` so it resolves identically
/// from `aot/components/<stem>.client.mjs` (one directory deeper).
fn adjust_specifier_for_components_subdir(spec: &str) -> String {
    if let Some(rest) = spec.strip_prefix("./") {
        format!("../{rest}")
    } else if spec.starts_with("../") {
        format!("../{spec}")
    } else {
        spec.to_owned()
    }
}

/// Emit per-component `_rll(...)` (and optional `_rls(...)`) statements inside
/// `aot/components/<owner>.client.mjs` so startup/route chunks never eagerly load
/// unrelated routes' lazy manifests.
pub(crate) fn emit_owner_lazy_statements(
    out: &mut String,
    entries: &[OwnerLazyEntry],
    imports: &mut RuntimeImports,
) {
    if entries.is_empty() {
        return;
    }
    imports.need("_rll");
    out.push_str("_rll({");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, &e.region_id);
        let _ = write!(out, ":()=>import(\"../lazy/{}.client.mjs\")", e.slug);
    }
    out.push_str("},{");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, &e.region_id);
        let _ = write!(out, ":{{t:{},o:", e.trigger);
        push_js_string(out, &e.owner_tag);
        if !e.paths.is_empty() {
            out.push_str(",p:[");
            for (pi, p) in e.paths.iter().enumerate() {
                if pi > 0 {
                    out.push(',');
                }
                push_js_string(out, p);
            }
            out.push(']');
        }
        if !e.hrefs.is_empty() {
            out.push_str(",s:[");
            for (hi, h) in e.hrefs.iter().enumerate() {
                if hi > 0 {
                    out.push(',');
                }
                push_js_string(out, h);
            }
            out.push(']');
        }
        out.push('}');
    }
    out.push_str("});");

    let has_scripts = entries.iter().any(|e| !e.scripts.is_empty());
    if has_scripts {
        imports.need("_rls");
        let mut unique_scripts: BTreeMap<&str, String> = BTreeMap::new();
        for e in entries {
            for (tag, spec) in &e.scripts {
                unique_scripts
                    .entry(tag.as_str())
                    .or_insert_with(|| adjust_specifier_for_components_subdir(spec));
            }
        }
        out.push_str("const _ls={");
        for (i, (tag, spec)) in unique_scripts.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, tag);
            out.push_str(":()=>import(");
            push_js_string(out, spec);
            out.push(')');
        }
        out.push_str("};_rls({");
        let mut first = true;
        for e in entries {
            if e.scripts.is_empty() {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            push_js_string(out, &e.region_id);
            out.push_str(":[");
            for (si, (tag, _)) in e.scripts.iter().enumerate() {
                if si > 0 {
                    out.push(',');
                }
                out.push_str("_ls[");
                push_js_string(out, tag);
                out.push(']');
            }
            out.push(']');
        }
        out.push_str("});");
    }
}

struct LazyTriggerInfo {
    trigger: u8,
    paths: Vec<String>,
}

fn collect_cond_triggers(
    meta: &parse_meta::ComponentMeta,
    out: &mut HashMap<String, LazyTriggerInfo>,
) {
    for block in std::iter::once(&meta.root).chain(meta.blocks.iter()) {
        for c in &block.conds {
            let parse_meta::BlockRef::External(id) = &c.target else {
                continue;
            };
            let mut roots: Vec<String> = Vec::new();
            for &pi in &c.cond.paths {
                if let Some(ps) = meta.paths.get(pi) {
                    if let Some(&root) = ps.segments().first() {
                        if !root.is_empty() && !roots.iter().any(|r| r == root) {
                            roots.push(root.to_owned());
                        }
                    }
                }
            }
            out.entry(id.clone()).or_insert(LazyTriggerInfo {
                trigger: c.trigger,
                paths: roots,
            });
        }
    }
}

fn collect_region_link_hrefs(
    region_id: &str,
    comp_deps: &BTreeSet<String>,
    ctx: &LazyEmitCtx<'_>,
) -> Vec<String> {
    let mut hrefs: Vec<String> = Vec::new();
    let mut visit = |owner: &str| {
        if let Some(plan) = ctx.comp_style_plans.get(owner) {
            for uid in &plan.unit_ids {
                if let Some(href) = ctx
                    .style_units
                    .get(uid)
                    .and_then(|u| u.link_href.as_deref())
                {
                    if !hrefs.iter().any(|h| h == href) {
                        hrefs.push(href.to_owned());
                    }
                }
            }
        }
    };
    visit(region_id);
    for dep in comp_deps {
        visit(dep);
    }
    hrefs
}

fn emit_lazy_meta_entry(
    out: &mut String,
    region_id: &str,
    owner_tag: &str,
    info: Option<&LazyTriggerInfo>,
    hrefs: &[String],
) {
    let trigger = info.map_or(4, |t| t.trigger);
    let paths = info.map_or(&[][..], |t| t.paths.as_slice());
    out.push_str("  ");
    push_js_string(out, region_id);
    let _ = write!(out, ":{{t:{trigger},o:");
    push_js_string(out, owner_tag);
    if !paths.is_empty() {
        out.push_str(",p:[");
        for (i, p) in paths.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, p);
        }
        out.push(']');
    }
    if !hrefs.is_empty() {
        out.push_str(",s:[");
        for (i, h) in hrefs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, h);
        }
        out.push(']');
    }
    out.push_str("},\n");
}

pub(crate) fn emit_lazy_files(
    protocol: &WebUIProtocol,
    ctx: &LazyEmitCtx<'_>,
    files: &mut Vec<JsClientFile>,
) -> Result<LazyEmitOutput, CodegenError> {
    let mut owner_exported_blocks: HashMap<String, BTreeSet<usize>> = HashMap::new();
    let mut owner_lazy: HashMap<String, Vec<OwnerLazyEntry>> = HashMap::new();
    if protocol.client_fragments.is_empty() {
        return Ok(LazyEmitOutput {
            has_orphan_lazy: false,
            owner_exported_blocks,
            owner_lazy,
        });
    }

    let ordered: BTreeMap<&str, &ClientFragmentData> = protocol
        .client_fragments
        .iter()
        .filter(|(id, _)| ctx.template_jsons.get(*id).is_some_and(|j| !j.is_empty()))
        .map(|(id, frag)| (id.as_str(), frag))
        .collect();
    if ordered.is_empty() {
        return Ok(LazyEmitOutput {
            has_orphan_lazy: false,
            owner_exported_blocks,
            owner_lazy,
        });
    }

    let mut trigger_map: HashMap<String, LazyTriggerInfo> = HashMap::new();
    for tag in protocol.components.keys() {
        if let Some(json) = ctx.template_jsons.get(tag).filter(|j| !j.is_empty()) {
            if let Ok(meta) = parse_meta::parse_component_meta(tag, json) {
                collect_cond_triggers(&meta, &mut trigger_map);
            }
        }
    }

    let mut used_slugs: HashSet<String> = HashSet::with_capacity(ordered.len());
    let mut slug_by_id: HashMap<&str, String> = HashMap::with_capacity(ordered.len());
    for &region_id in ordered.keys() {
        let base = graph::sanitize_file_stem(region_id, "lazy");
        let slug = graph::unique_slug(&base, &mut used_slugs);
        slug_by_id.insert(region_id, slug);
    }

    let has_scripts = ctx.lazy_scripts.values().any(|entries| !entries.is_empty());
    let mut loader_js = String::with_capacity(384 + ordered.len() * 96);
    loader_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    loader_js
        .push_str("// Bundler-splittable dynamic import() loaders for <if lazy> AOT regions.\n\n");
    if has_scripts {
        loader_js.push_str("import {_rll,_rls} from ");
    } else {
        loader_js.push_str("import {_rll} from ");
    }
    push_js_string(&mut loader_js, ctx.runtime_spec);
    loader_js.push_str(";\n\nexport const lazyLoaders={\n");

    let mut meta_js = String::with_capacity(128 + ordered.len() * 96);
    meta_js.push_str("export const lazyMeta={\n");

    let region_decl = emit_lazy_region_declaration(ctx.runtime_spec);
    let mut entry_meta_records: Vec<(&str, String, Vec<String>)> = Vec::new();

    for (&region_id, &frag) in &ordered {
        let frag_json = ctx.template_jsons.get(region_id).map_or("", String::as_str);
        let meta = parse_meta::parse_component_meta(region_id, frag_json)?;
        collect_cond_triggers(&meta, &mut trigger_map);
        let (owner_refs, eager_ext_ids) = collect_fragment_block_refs(&meta, &ordered);
        let owner_tag = meta.owner.as_deref().unwrap_or(frag.owner.as_str());
        let needs_owner_blocks = !owner_refs.is_empty();
        if needs_owner_blocks {
            if !ctx.known_components.contains(owner_tag) {
                return Err(CodegenError::InvalidProtocol(format!(
                    "lazy fragment <{region_id}> references owner block(s) on unknown component <{owner_tag}>"
                )));
            }
            owner_exported_blocks
                .entry(owner_tag.to_owned())
                .or_default()
                .extend(owner_refs);
        }

        let mut external_blocks: HashMap<String, String> =
            HashMap::with_capacity(eager_ext_ids.len());
        for (ei, ext_id) in eager_ext_ids.iter().enumerate() {
            external_blocks.insert(ext_id.clone(), format!("_eb{ei}"));
        }

        let mut imports = RuntimeImports::default();
        imports.need("_rlz");
        let mut body = String::with_capacity(1024);
        emit_block::emit_lazy_fragment(&mut body, &meta, &external_blocks, &mut imports)?;

        let mut comp_deps: BTreeSet<String> = BTreeSet::new();
        let mut lazy_deps: BTreeSet<&str> = BTreeSet::new();
        for dep in &frag.dependencies {
            if ctx.known_components.contains(dep.as_str()) {
                comp_deps.insert(dep.clone());
            } else if dep != region_id
                && slug_by_id.contains_key(dep.as_str())
                && !external_blocks.contains_key(dep.as_str())
            {
                lazy_deps.insert(dep.as_str());
            }
        }
        let mut seeds: Vec<&str> = vec![region_id];
        for d in &comp_deps {
            seeds.push(d.as_str());
        }
        let mut closure: BTreeSet<String> = BTreeSet::new();
        graph::collect_component_closure(protocol, &seeds, ctx.known_components, &mut closure);
        comp_deps.extend(closure);

        let style_plan = ctx.comp_style_plans.get(region_id);

        let mut mod_js = String::with_capacity(
            body.len() + 384 + (comp_deps.len() + lazy_deps.len() + eager_ext_ids.len()) * 64,
        );
        mod_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
        mod_js.push_str(
            "// Zero-eval, strict CSP & Trusted Types compliant lazy <if> ES module.\n\n",
        );
        imports.emit_import(&mut mod_js, ctx.runtime_spec);
        if let Some(plan) = style_plan {
            mod_js.push_str("import {cssStrategy} from \"../_shared.client.mjs\";\n");
            for (si, uid) in plan.unit_ids.iter().enumerate() {
                if let Some(unit) = ctx.style_units.get(uid) {
                    let _ = writeln!(
                        mod_js,
                        "import {{id as _si{si},resource as _sr{si}}} from \"../styles/{}.client.mjs\";",
                        unit.file_stem
                    );
                }
            }
        }
        if needs_owner_blocks {
            let owner_stem = ctx
                .component_stems
                .get(owner_tag)
                .map_or(owner_tag, String::as_str);
            let _ = writeln!(
                mod_js,
                "import {{_ob as _ownerBlocks}} from \"../components/{owner_stem}.client.mjs\";"
            );
        }
        for (di, tag) in comp_deps.iter().enumerate() {
            let stem = ctx
                .component_stems
                .get(tag.as_str())
                .map_or(tag.as_str(), String::as_str);
            let _ = writeln!(
                mod_js,
                "import {{register as _d{di}}} from \"../components/{stem}.client.mjs\";"
            );
        }
        for (ei, ext_id) in eager_ext_ids.iter().enumerate() {
            if let Some(ext_slug) = slug_by_id.get(ext_id.as_str()) {
                let _ = writeln!(
                    mod_js,
                    "import {{block as _eb{ei},register as _er{ei}}} from \"./{ext_slug}.client.mjs\";"
                );
            }
        }
        for (li, &dep_id) in lazy_deps.iter().enumerate() {
            if let Some(dep_slug) = slug_by_id.get(dep_id) {
                let _ = writeln!(
                    mod_js,
                    "import {{register as _l{li}}} from \"./{dep_slug}.client.mjs\";"
                );
            }
        }
        mod_js.push_str(&body);
        append_component_styles_export(&mut mod_js, region_id, style_plan);
        mod_js.push_str("export const regionId=");
        push_js_string(&mut mod_js, region_id);
        mod_js.push_str(";\nexport const block=_b0_r;\nlet _done;\nexport function register(){if(_done)return;_done=1;");
        for di in 0..comp_deps.len() {
            let _ = write!(mod_js, "_d{di}();");
        }
        for ei in 0..eager_ext_ids.len() {
            let _ = write!(mod_js, "_er{ei}();");
        }
        for li in 0..lazy_deps.len() {
            let _ = write!(mod_js, "_l{li}();");
        }
        if style_plan.is_some() {
            mod_js.push_str("_rlz(regionId,_b0_r,_lbs,componentStyles);}\n");
        } else {
            mod_js.push_str("_rlz(regionId,_b0_r,_lbs);}\n");
        }

        let slug = &slug_by_id[region_id];
        files.push(JsClientFile {
            path: format!("aot/lazy/{slug}.client.mjs"),
            content: mod_js,
        });
        files.push(JsClientFile {
            path: format!("aot/lazy/{slug}.client.d.mts"),
            content: region_decl.clone(),
        });

        if frag.entry {
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, region_id);
            let _ = writeln!(loader_js, ":()=>import(\"./lazy/{slug}.client.mjs\"),");
            let hrefs = collect_region_link_hrefs(region_id, &comp_deps, ctx);
            entry_meta_records.push((region_id, owner_tag.to_owned(), hrefs));
        }
    }

    let mut has_orphan_lazy = false;
    for (region_id, owner_tag, hrefs) in &entry_meta_records {
        let info = trigger_map.get(*region_id);
        emit_lazy_meta_entry(&mut meta_js, region_id, owner_tag, info, hrefs);
        if ctx.known_components.contains(owner_tag.as_str()) {
            let scripts = ctx
                .lazy_scripts
                .get(*region_id)
                .cloned()
                .unwrap_or_default();
            owner_lazy
                .entry(owner_tag.clone())
                .or_default()
                .push(OwnerLazyEntry {
                    region_id: (*region_id).to_owned(),
                    slug: slug_by_id[region_id].clone(),
                    owner_tag: owner_tag.clone(),
                    trigger: info.map_or(4, |t| t.trigger),
                    paths: info.map_or_else(Vec::new, |t| t.paths.clone()),
                    hrefs: hrefs.clone(),
                    scripts,
                });
        } else {
            has_orphan_lazy = true;
        }
    }

    meta_js.push_str("};\n");
    loader_js.push_str("};\n");
    loader_js.push_str(&meta_js);
    if has_scripts {
        let mut unique_scripts: BTreeMap<&str, &str> = BTreeMap::new();
        for entries in ctx.lazy_scripts.values() {
            for (tag, spec) in entries {
                unique_scripts.entry(tag.as_str()).or_insert(spec.as_str());
            }
        }
        loader_js.push_str("const _ls={\n");
        for (tag, spec) in &unique_scripts {
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, tag);
            loader_js.push_str(":()=>import(");
            push_js_string(&mut loader_js, spec);
            loader_js.push_str("),\n");
        }
        loader_js.push_str("};\nexport const lazyRegionScripts={\n");
        for (region_id, entries) in ctx.lazy_scripts {
            if entries.is_empty() {
                continue;
            }
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, region_id);
            loader_js.push_str(":[");
            for (i, (tag, _)) in entries.iter().enumerate() {
                if i > 0 {
                    loader_js.push(',');
                }
                loader_js.push_str("_ls[");
                push_js_string(&mut loader_js, tag);
                loader_js.push(']');
            }
            loader_js.push_str("],\n");
        }
        loader_js.push_str("};\n");
        loader_js.push_str(
            "let _wired;\nexport function registerAotLazyLoaders(){if(_wired)return;_wired=1;_rll(lazyLoaders,lazyMeta);_rls(lazyRegionScripts);}\nexport async function loadLazyAotRegion(id){if(!Object.hasOwn(lazyLoaders,id))return false;const m=await lazyLoaders[id]();m.register();return true;}\n",
        );
    } else {
        loader_js.push_str(
            "let _wired;\nexport function registerAotLazyLoaders(){if(_wired)return;_wired=1;_rll(lazyLoaders,lazyMeta);}\nexport async function loadLazyAotRegion(id){if(!Object.hasOwn(lazyLoaders,id))return false;const m=await lazyLoaders[id]();m.register();return true;}\n",
        );
    }
    files.push(JsClientFile {
        path: AOT_LAZY_MODULE_PATH.to_owned(),
        content: loader_js,
    });
    files.push(JsClientFile {
        path: "aot/lazy.client.d.mts".to_owned(),
        content: emit_lazy_index_declaration(ctx.runtime_spec),
    });

    Ok(LazyEmitOutput {
        has_orphan_lazy,
        owner_exported_blocks,
        owner_lazy,
    })
}

fn collect_fragment_block_refs(
    meta: &parse_meta::ComponentMeta,
    ordered: &BTreeMap<&str, &ClientFragmentData>,
) -> (BTreeSet<usize>, Vec<String>) {
    let mut owner_refs: BTreeSet<usize> = BTreeSet::new();
    let mut eager_ext_set: BTreeSet<String> = BTreeSet::new();
    let mut inspect = |target: &parse_meta::BlockRef| match target {
        parse_meta::BlockRef::Owner(idx) => {
            owner_refs.insert(*idx);
        }
        parse_meta::BlockRef::External(id) => {
            if ordered.get(id.as_str()).is_some_and(|frag| !frag.entry) {
                eager_ext_set.insert(id.clone());
            }
        }
        parse_meta::BlockRef::Local(_) => {}
    };
    for block in std::iter::once(&meta.root).chain(meta.blocks.iter()) {
        for c in &block.conds {
            inspect(&c.target);
        }
        for r in &block.repeats {
            inspect(&r.target);
        }
    }
    (owner_refs, eager_ext_set.into_iter().collect())
}

fn emit_lazy_region_declaration(runtime_spec: &str) -> String {
    let mut out = String::with_capacity(320);
    out.push_str(
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nimport type { AotBlockSpec } from ",
    );
    push_js_string(&mut out, runtime_spec);
    out.push_str(
        ";\n\n/** Compiler-assigned lazy <if> region identity. */\nexport const regionId: string;\n\n/** Compiled monomorphic AOT block descriptor for this lazy region. */\nexport const block: AotBlockSpec;\n\n/** Idempotently register this lazy block and its dependent components. */\nexport function register(): void;\n",
    );
    out
}

fn emit_lazy_index_declaration(runtime_spec: &str) -> String {
    let mut out = String::with_capacity(420);
    out.push_str(
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nimport type { AotBlockSpec } from ",
    );
    push_js_string(&mut out, runtime_spec);
    out.push_str(
        ";\n\nexport interface AotLazyModule {\n  readonly regionId: string;\n  readonly block: AotBlockSpec;\n  register(): void;\n}\n\n/** Dynamic import() map keyed by lazy <if> region ID. */\nexport const lazyLoaders: Readonly<Record<string, () => Promise<AotLazyModule>>>;\n\n/** Register all dynamic <if lazy> loaders with the AOT runtime. */\nexport function registerAotLazyLoaders(): void;\n\n/** Preload and register a specific lazy <if> region module by ID. */\nexport function loadLazyAotRegion(id: string): Promise<boolean>;\n",
    );
    out
}
